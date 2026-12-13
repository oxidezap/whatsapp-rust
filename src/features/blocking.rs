//! Blocking feature for managing blocked contacts.
//!
//! This module provides high-level APIs for blocking and unblocking contacts.
//! Protocol-level types are defined in `wacore::iq::blocklist`.

use crate::client::Client;
use crate::request::IqError;
use log::debug;
use std::sync::Arc;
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
    entries: Arc<Vec<BlocklistEntry>>,
    /// Checked retained-size estimate, computed once at store time and
    /// reused by the memory report instead of walking every contact.
    estimated_bytes: u64,
}

struct BlocklistCacheState {
    /// Bumped by every block/unblock invalidation. A fetch captures the
    /// epoch it sent under and refuses to store, clear or serve when the
    /// epoch has moved, so an older response cannot repopulate the cache
    /// after a mutation landed.
    epoch: u64,
    entry: Option<BlocklistCacheEntry>,
}

/// Lazily built cell behind the client's `OnceLock`. A client that never
/// caches a hash (or whose startup fetch comes back without one) never
/// allocates this.
pub(crate) struct BlocklistCacheCell {
    state: std::sync::Mutex<BlocklistCacheState>,
}

impl BlocklistCacheCell {
    fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(BlocklistCacheState {
                epoch: 0,
                entry: None,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BlocklistCacheState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

/// Whether a mismatch may enter the cache. Two fetches can share an
/// epoch (only block/unblock bumps it), so admission also needs the
/// captured-pair lineage check in `admit_blocklist_mismatch`.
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
    entries: Arc<Vec<BlocklistEntry>>,
}

/// Identity, generation, shutdown, epoch and captured pair when a fetch
/// goes out. The outcome is accepted only if every part still matches when
/// the answer arrives.
struct BlocklistFetchContext<'a> {
    owner: (Option<Jid>, Option<Jid>),
    epoch: u64,
    captured: Option<BlocklistCapturedPair>,
    /// Connection bound before the pair was read. Its generation,
    /// shutdown and socket are the connection half of every admission
    /// check, so the context carries no separate copies of them.
    scope: crate::client::BoundConnection<'a>,
}

/// Retention bound for the cached list copy. Past this estimate the fetch
/// still returns every entry, it just does not keep a second copy around.
const MAX_CACHED_BLOCKLIST_BYTES: u64 = 1 << 20;

/// Checked retained size of the allocations one cached entry owns: the
/// `Arc` header and `Vec` struct, its capacity (not just its length), the
/// hash bytes, each JID’s heap beyond inline storage, and the owner
/// JIDs’ heap strings. The entry struct itself is not counted here. It
/// lives inline in the cell allocation, which the report charges
/// separately exactly once, so counting it in both places would charge
/// the same bytes twice. Computed once when a mismatch arrives.
fn blocklist_cache_estimate(
    entries: &[BlocklistEntry],
    capacity: usize,
    dhash: &str,
    owner: &(Option<Jid>, Option<Jid>),
) -> u64 {
    use wacore::stats::HeapSize;

    fn widen(value: usize) -> u64 {
        u64::try_from(value).unwrap_or(u64::MAX)
    }

    // Strong and weak counters at the head of the `Arc` allocation.
    let mut total = widen(2 * size_of::<usize>())
        .saturating_add(widen(size_of::<Vec<BlocklistEntry>>()))
        .saturating_add(widen(dhash.len()));
    for owner_jid in [&owner.0, &owner.1].into_iter().flatten() {
        total = total.saturating_add(widen(owner_jid.heap_bytes()));
    }
    total =
        total.saturating_add(widen(capacity).saturating_mul(widen(size_of::<BlocklistEntry>())));
    for entry in entries {
        total = total.saturating_add(widen(entry.jid.heap_bytes()));
    }
    total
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

    /// Send one block or unblock update. The cached pair is invalidated
    /// on every exit from this helper, including cancellation after the
    /// stanza went out. A timed-out or cancelled update may still have
    /// applied server-side, so an invalidation that only ran after
    /// `execute` returned would let a parked fetch serve the old list.
    /// Callers resolve first, so a failed preflight never reaches here
    /// and never invalidates.
    async fn execute_blocklist_update(
        &self,
        spec: UpdateBlocklistSpec,
    ) -> Result<(), BlockingError> {
        let _invalidate_on_exit = scopeguard::guard(self.client, |client| {
            client.invalidate_blocklist_cache();
        });
        self.client.execute(spec).await?;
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
        let entries = self.get_blocklist_shared().await?;
        debug!(target: "Blocking", "Fetched {} blocked contacts", entries.len());
        // Unwrap without cloning when this fetch produced the only
        // reference (an uncached mismatch). The shared cached form still
        // owes the caller its own Vec.
        Ok(Arc::unwrap_or_clone(entries))
    }

    /// The blocklist as a shared immutable list, for internal callers.
    ///
    /// `is_blocked` and the startup fetch read membership or discard the
    /// result, so they must not pay for a `Vec` clone per call.
    pub(crate) async fn get_blocklist_shared(
        &self,
    ) -> Result<Arc<Vec<BlocklistEntry>>, BlockingError> {
        let ctx = self.client.blocklist_fetch_context()?;
        self.execute_blocklist_fetch(ctx).await
    }

    /// Send and admit one fetch under a context captured earlier. Split
    /// from capture so a caller can hold the exact state a fetch was
    /// issued under, which the socket-replacement regression test does.
    async fn execute_blocklist_fetch(
        &self,
        mut ctx: BlocklistFetchContext<'_>,
    ) -> Result<Arc<Vec<BlocklistEntry>>, BlockingError> {
        // Admission check immediately before the conditional send. Anything
        // captured has already moved on, so this fetch must not put the
        // captured hash on the wire for the new state.
        if self.client.blocklist_superseded(&ctx) {
            return Err(BlockingError::Stale);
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
                let entries = Arc::new(mismatch.entries);
                let to_store = mismatch.dhash.and_then(|dhash| {
                    let estimated_bytes =
                        blocklist_cache_estimate(&entries, entries.capacity(), &dhash, &ctx.owner);
                    (estimated_bytes <= MAX_CACHED_BLOCKLIST_BYTES).then_some((
                        dhash,
                        Arc::clone(&entries),
                        estimated_bytes,
                    ))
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
                    | BlocklistStoreOutcome::NotCacheable => Ok(entries),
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
        Ok(blocklist.iter().any(|entry| {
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
        let (epoch, captured) = match self.blocklist_cache_cell() {
            Some(cell) => {
                let state = cell.lock();
                (
                    state.epoch,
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
            None => (0, None),
        };
        Ok(BlocklistFetchContext {
            owner,
            epoch,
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
    /// by account, generation, shutdown, socket or epoch fails the caller
    /// whichever path the size estimate took. A cacheable pair may
    /// replace the exact pair this fetch captured, or an empty slot, or a
    /// foreign account’s pair. It may not overwrite a same-account pair a
    /// concurrent fetch stored after this one went out, however the
    /// answers were ordered. Pointer identity also means a same-hash
    /// replacement stored in the meantime counts as newer, never as this
    /// fetch’s own pair. An uncacheable mismatch clears the captured
    /// pair under the same lock. With no cell yet and nothing to store,
    /// this allocates nothing.
    fn admit_blocklist_mismatch(
        &self,
        ctx: &BlocklistFetchContext<'_>,
        captured_entries: Option<&Arc<Vec<BlocklistEntry>>>,
        to_store: Option<(Box<str>, Arc<Vec<BlocklistEntry>>, u64)>,
    ) -> BlocklistStoreOutcome {
        // Pick the cell first. Only a cacheable offer may build it, and
        // first initialization then joins the same locked decision below
        // instead of skipping the lineage check a competing caller could
        // race between the first read and the lock.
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
            Some((dhash, entries, estimated_bytes)) => {
                if let Some(existing) = &state.entry
                    && existing.owner == ctx.owner
                    && !captured_entries
                        .is_some_and(|captured| Arc::ptr_eq(&existing.entries, captured))
                {
                    return BlocklistStoreOutcome::AlreadyNewer;
                }
                state.entry = Some(BlocklistCacheEntry {
                    owner: ctx.owner.clone(),
                    dhash,
                    entries,
                    estimated_bytes,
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
        captured_entries: Option<&Arc<Vec<BlocklistEntry>>>,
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

    /// Invalidate after a block/unblock attempt. Bumping the epoch is what
    /// stops an older in-flight fetch from repopulating the cache.
    fn invalidate_blocklist_cache(&self) {
        let mut state = self.blocklist_cache_cell_or_init().lock();
        state.epoch = state.epoch.wrapping_add(1);
        state.entry = None;
    }

    /// Retained size for `memory_report`, and the one home that charges
    /// the shared lazy wrapper. An emptied cell still reports wrapper
    /// plus cell with zero entries. An untouched client reports zero
    /// without building anything.
    pub(crate) fn blocklist_cache_stats(&self) -> wacore::stats::CollectionStats {
        let Some(caches) = self.lazy_caches.get() else {
            return wacore::stats::CollectionStats::default();
        };
        let wrapper_bytes = size_of::<crate::client::LazyClientCaches>() as u64;
        let Some(cell) = caches.blocklist_cache.get().map(|cell| &**cell) else {
            return wacore::stats::CollectionStats::new(0, wrapper_bytes);
        };
        let cell_bytes = wrapper_bytes.saturating_add(size_of::<BlocklistCacheCell>() as u64);
        let state = cell.lock();
        match &state.entry {
            None => wacore::stats::CollectionStats::new(0, cell_bytes),
            Some(entry) => wacore::stats::CollectionStats::new(
                u64::try_from(entry.entries.len()).unwrap_or(u64::MAX),
                cell_bytes.saturating_add(entry.estimated_bytes),
            ),
        }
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
        let mut list = NodeBuilder::new("list").attr("dhash", dhash);
        for entry in blocked {
            list = list.children([NodeBuilder::new("item").attr("jid", entry).build()]);
        }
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
            let items: Vec<wacore_binary::Node> = many
                .iter()
                .map(|jid| NodeBuilder::new("item").attr("jid", jid).build())
                .collect();
            NodeBuilder::new("iq")
                .attr("id", id)
                .attr("type", "result")
                .children([NodeBuilder::new("list")
                    .attr("dhash", "2:hash1")
                    .children(items)
                    .build()])
                .build()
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
    fn cache_estimate_counts_hash_capacity_and_heap_strings() {
        let entry = BlocklistEntry {
            jid: Jid::pn("15555550100"),
            timestamp: None,
        };
        let entries = [entry];
        let no_owner = (None, None);
        let small = blocklist_cache_estimate(&entries, entries.len(), "2:hash", &no_owner);
        assert!(small <= MAX_CACHED_BLOCKLIST_BYTES);
        assert!(small > entries.len() as u64 * size_of::<BlocklistEntry>() as u64);

        // Capacity counts, not just length. One retained entry whose Vec
        // was grown far past its length must estimate over the bound.
        let grown_capacity =
            (MAX_CACHED_BLOCKLIST_BYTES as usize / size_of::<BlocklistEntry>()) + 1;
        let grown = blocklist_cache_estimate(&entries, grown_capacity, "2:hash", &no_owner);
        assert!(grown > MAX_CACHED_BLOCKLIST_BYTES);

        // The hash counts on its own, so an empty list with an over-limit
        // hash retains nothing reusable.
        let long_hash = "x".repeat((MAX_CACHED_BLOCKLIST_BYTES as usize) + 1);
        let hash_only = blocklist_cache_estimate(&[], 0, &long_hash, &no_owner);
        assert!(hash_only > MAX_CACHED_BLOCKLIST_BYTES);

        // A heap-backed user string costs its heap bytes on top of the
        // inline struct. A phone-length user sits inline and costs none.
        // The owner’s heap strings count the same way.
        let long_user = BlocklistEntry {
            jid: Jid::pn("1".repeat(100)),
            timestamp: None,
        };
        let with_long =
            blocklist_cache_estimate(std::slice::from_ref(&long_user), 1, "2:hash", &no_owner);
        assert!(with_long > small);
        let long_owner = (Some(Jid::pn("1".repeat(100))), None);
        let with_owner = blocklist_cache_estimate(&entries, entries.len(), "2:hash", &long_owner);
        assert!(with_owner > small);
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
                + size_of::<BlocklistCacheCell>() as u64,
            "the still-live wrapper and cell are reported even with no entry"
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

        let stored_estimate = {
            let cell = client.blocklist_cache_cell().expect("cell initialized");
            cell.lock()
                .entry
                .as_ref()
                .expect("entry stored")
                .estimated_bytes
        };
        let report = client.memory_report().await;
        assert_eq!(report.blocklist_cache.entries, 1);
        assert_eq!(
            report.blocklist_cache.bytes,
            stored_estimate
                + size_of::<crate::client::LazyClientCaches>() as u64
                + size_of::<BlocklistCacheCell>() as u64,
            "stored estimate plus wrapper and cell, each backing counted once"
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
        client.invalidate_blocklist_cache();
        assert_eq!(
            client.admit_blocklist_mismatch(
                &ctx,
                ctx.captured.as_ref().map(|pair| &pair.entries),
                None,
            ),
            BlocklistStoreOutcome::Superseded,
            "an oversize or hashless mismatch after an update must not be admitted"
        );
        let entries = Arc::new(vec![BlocklistEntry {
            jid: blocked.clone(),
            timestamp: None,
        }]);
        assert_eq!(
            client.admit_blocklist_mismatch(
                &ctx,
                ctx.captured.as_ref().map(|pair| &pair.entries),
                Some((Box::from("2:hash2"), entries, 1)),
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

        // The replacement socket restarts its send counter, so the shared
        // decode helper (counter equals frame index) cannot read its
        // first frame. Decrypt that one frame with counter zero here.
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.blocking().get_blocklist().await })
        };
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(frame) = transport.sent().get(1) {
                    return frame.clone();
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the follow-up frame should reach the transport");
        let cipher = wacore::handshake::NoiseCipher::new(&[0u8; 32]).expect("cipher should build");
        let mut buf = frame[3..].to_vec();
        cipher
            .decrypt_in_place_with_counter(0, &mut buf)
            .expect("replacement socket frame should decrypt at counter zero");
        let node_bytes =
            wacore_binary::util::unpack(&buf).expect("replacement socket frame should unpack");
        let request = Arc::new(
            wacore_binary::OwnedNodeRef::new(node_bytes.into_owned())
                .expect("replacement socket frame should decode"),
        );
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
