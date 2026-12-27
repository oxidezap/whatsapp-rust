// SPDX-License-Identifier: MIT
use super::error::Result;
use super::*;
use async_trait::async_trait;
use portable_atomic::AtomicBool;
use std::{
    collections::HashMap,
    num::NonZeroUsize,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionCheckoutKey {
    generation: u64,
    token: std::num::NonZeroU64,
}
impl SessionCheckoutKey {
    pub fn new(generation: u64, token: std::num::NonZeroU64) -> Self {
        Self { generation, token }
    }
    pub const fn generation(&self) -> u64 {
        self.generation
    }
    pub const fn token(&self) -> std::num::NonZeroU64 {
        self.token
    }
}

/// Identity changes whose session checkout did not finish. Share this with
/// every identity adapter for the same store so a retry can report the change.
pub struct PqIdentityChanges {
    max_entries: NonZeroUsize,
    state: Mutex<PqIdentityChangeState>,
    /// Serializes Kyber prekey consumption device-wide; different sender
    /// session locks cannot. Lives here so a classic-only cache, which
    /// never initializes this tracker, never allocates it.
    kyber_receive_lock: Arc<async_lock::Mutex<()>>,
    /// Serializes durable anchor writes across their prelude and backend
    /// acknowledgement. The guard transfers into the detached write task,
    /// which is why this lock is Arc-shared; living here keeps its
    /// allocation off the classic-only cache.
    detached_gate: Arc<async_lock::Mutex<()>>,
}

#[derive(Default)]
struct PqIdentityChangeState {
    generation: u64,
    reserved: usize,
    pending: HashMap<ProtocolAddress, PendingPqIdentityChange>,
    /// PQ sessions whose stale retirement failed its inspection and must
    /// be retried before the scope is selected again, keyed by the PQ
    /// session address with the identity it must no longer belong to.
    pending_retirements: HashMap<ProtocolAddress, IdentityKey>,
}

struct PendingPqIdentityChange {
    identity: IdentityKey,
    change: IdentityChange,
}

impl PqIdentityChanges {
    pub fn new(max_entries: NonZeroUsize) -> Self {
        Self {
            max_entries,
            state: Mutex::new(PqIdentityChangeState::default()),
            kyber_receive_lock: Arc::new(async_lock::Mutex::new(())),
            detached_gate: Arc::new(async_lock::Mutex::new(())),
        }
    }

    pub fn detached_gate(&self) -> Arc<async_lock::Mutex<()>> {
        Arc::clone(&self.detached_gate)
    }

    pub fn kyber_receive_lock(&self) -> Arc<async_lock::Mutex<()>> {
        Arc::clone(&self.kyber_receive_lock)
    }

    pub fn record_pending_retirement(&self, address: &ProtocolAddress, current: IdentityKey) {
        self.lock()
            .pending_retirements
            .insert(address.clone(), current);
    }

    pub fn pending_retirement(&self, address: &ProtocolAddress) -> Option<IdentityKey> {
        self.lock().pending_retirements.get(address).copied()
    }

    pub fn clear_pending_retirement(&self, address: &ProtocolAddress) {
        self.lock().pending_retirements.remove(address);
    }

    /// Invalidate incomplete publications when the host discards its store cache.
    /// Pending retirements survive: the discard is cache-only, the stored
    /// PQ session remains selectable from storage, and losing the intent
    /// would let it be chosen again unchecked.
    pub fn clear(&self) {
        let mut state = self.lock();
        let pending_retirements = std::mem::take(&mut state.pending_retirements);
        *state = PqIdentityChangeState {
            generation: state.generation.wrapping_add(1),
            pending_retirements,
            ..PqIdentityChangeState::default()
        };
    }

    /// Drop the pending change when the host deletes a state under its session lock.
    pub fn discard(&self, address: &ProtocolAddress) {
        self.lock().pending.remove(address);
    }

    fn lock(&self) -> MutexGuard<'_, PqIdentityChangeState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn generation(&self) -> u64 {
        self.lock().generation
    }

    /// Take the retained change for `identity` at `address`, when it is still
    /// the change this generation recorded.
    pub fn take_pending(
        &self,
        generation: u64,
        address: &ProtocolAddress,
        identity: &IdentityKey,
    ) -> Option<IdentityChange> {
        let mut state = self.lock();
        if state.generation != generation {
            return None;
        }
        match state.pending.get(address) {
            Some(retained) if retained.identity == *identity => state
                .pending
                .remove(address)
                .map(|retained| retained.change),
            _ => None,
        }
    }

    /// Drop the retained change at `address` for this generation.
    /// Retain a completed change whose caller was cancelled before it could
    /// record the publication itself, so the next successful install for
    /// this address still reports the replacement.
    pub fn retain_change(
        &self,
        generation: u64,
        address: &ProtocolAddress,
        identity: IdentityKey,
        change: IdentityChange,
    ) {
        if !change.is_changed() {
            return;
        }
        let mut state = self.lock();
        if state.generation != generation {
            return;
        }
        state.pending.insert(
            address.clone(),
            PendingPqIdentityChange { identity, change },
        );
    }

    pub(super) fn discard_pending(&self, generation: u64, address: &ProtocolAddress) {
        let mut state = self.lock();
        if state.generation == generation {
            state.pending.remove(address);
        }
    }

    pub(super) fn reserve<'a>(
        self: Arc<Self>,
        generation: u64,
        address: &'a ProtocolAddress,
        identity: IdentityKey,
    ) -> Result<PqIdentityPublication<'a>> {
        let reserved = {
            let mut state = self.lock();
            if state.generation != generation {
                return Err(SignalProtocolError::InvalidState(
                    "PQ identity publication",
                    "identity cache was discarded".into(),
                ));
            }
            // Reserve before saving an identity so a failed checkout can
            // retain its change. The cap bounds reservations, not admission:
            // a full tracker still admits the save (possibly unreserved), so
            // an abandoned entry for one peer cannot block unrelated peers
            // after storage recovers. A dropped reserved publication trades
            // its reservation for the pending entry; an unreserved one may
            // exceed the cap by its retained entry.
            let reserved = !state.pending.contains_key(address)
                && state.reserved + state.pending.len() < self.max_entries.get();
            if reserved {
                state.reserved += 1;
            }
            reserved
        };
        Ok(PqIdentityPublication {
            pending: self,
            generation,
            address,
            identity,
            reserved,
            change: Some(IdentityChange::NewOrUnchanged),
        })
    }
}

pub(super) struct PqIdentityPublication<'a> {
    pending: Arc<PqIdentityChanges>,
    generation: u64,
    address: &'a ProtocolAddress,
    identity: IdentityKey,
    reserved: bool,
    change: Option<IdentityChange>,
}

impl PqIdentityPublication<'_> {
    pub(super) fn record_change(&mut self, change: IdentityChange) {
        self.change = Some(change);
    }

    fn release(&self, state: &mut PqIdentityChangeState) -> bool {
        if state.generation != self.generation {
            return false;
        }
        if self.reserved {
            state.reserved -= 1;
        }
        true
    }

    pub(super) fn committed(mut self) -> IdentityChange {
        let change = self.change.take().unwrap_or_default();
        let mut state = self.pending.lock();
        if !self.release(&mut state) {
            return IdentityChange::NewOrUnchanged;
        }
        match state.pending.remove(self.address) {
            Some(prior) if prior.identity == self.identity && !change.is_changed() => prior.change,
            _ => change,
        }
    }
}

impl Drop for PqIdentityPublication<'_> {
    fn drop(&mut self) {
        let Some(change) = self.change.take() else {
            return;
        };
        let mut state = self.pending.lock();
        if self.release(&mut state) && change.is_changed() {
            state.pending.insert(
                self.address.clone(),
                PendingPqIdentityChange {
                    identity: self.identity,
                    change,
                },
            );
        }
    }
}

// An unhandled handoff returns ownership without allocating a box per checkout.
#[allow(clippy::large_enum_variant)]
pub enum SessionCheckoutStoreResult {
    Stored,
    Pending(Arc<AtomicBool>),
    Rejected,
    Unhandled(SessionRecord),
}

/// Host hook: persist authenticated-plaintext effects before the ratchet
/// advances. Deliberately a trait object at this boundary: an associated
/// type on [`SessionStore`] would force every erased store
/// (`dyn CloneableSessionStore` in the send fan-out) to name the commit type,
/// monomorphizing the encrypt tree per host commit for a hook only the
/// receive path calls. Hosts hold their concrete commit and erase it here.
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
pub trait ReceivePlaintextCommit: Send + Sync {
    async fn commit_plaintext(&self, plaintext: &[u8]) -> Result<()>;
}

#[cfg_attr(target_arch="wasm32",async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
pub trait SessionStore: ThreadSafe {
    async fn load_session(&self, address: &ProtocolAddress) -> Result<Option<SessionRecord>>;
    async fn store_session(
        &mut self,
        address: &ProtocolAddress,
        record: SessionRecord,
    ) -> Result<()>;
    async fn prefetch_sessions(&self, _addresses: &[ProtocolAddress]) -> Result<()> {
        Ok(())
    }
    /// A host can persist authenticated plaintext effects before the ratchet
    /// advances. A failed commit leaves the checked-out session retryable.
    fn receive_plaintext_commit(&self) -> Option<&dyn ReceivePlaintextCommit> {
        None
    }
    async fn load_session_for_update(
        &self,
        address: &ProtocolAddress,
    ) -> Result<(Option<SessionRecord>, Option<SessionCheckoutKey>)> {
        Ok((self.load_session(address).await?, None))
    }
    fn try_load_session_for_update(
        &self,
        _address: &ProtocolAddress,
    ) -> Option<Result<(Option<SessionRecord>, Option<SessionCheckoutKey>)>> {
        None
    }
    fn try_store_session_from_checkout(
        &mut self,
        _address: &ProtocolAddress,
        record: SessionRecord,
        _checkout: Option<SessionCheckoutKey>,
        _had_session: bool,
    ) -> SessionCheckoutStoreResult {
        SessionCheckoutStoreResult::Unhandled(record)
    }
    /// Couple consumed-prekey bookkeeping to the received session's ownership
    /// transfer. Hosts with deferred deletion override this to preserve the id
    /// even if completion is cancelled. The default preserves the existing
    /// store hook; those hosts still receive the id in `DecryptionResult`.
    fn try_store_received_session_from_checkout(
        &mut self,
        address: &ProtocolAddress,
        record: SessionRecord,
        checkout: Option<SessionCheckoutKey>,
        had_session: bool,
        _consumed_prekey: Option<PreKeyId>,
    ) -> SessionCheckoutStoreResult {
        self.try_store_session_from_checkout(address, record, checkout, had_session)
    }
    /// Whether this store can commit a received session and retire its
    /// one-time Kyber prekey as a single transition.
    fn supports_atomic_kyber_retirement(&self) -> bool {
        false
    }

    /// Atomically publish a received PQ session and its deferred prekey
    /// deletions. Implementations opting in must retain deferred deletions
    /// through checkout completion and any subsequent persistence retry.
    fn try_store_received_pq_session_from_checkout(
        &mut self,
        _address: &ProtocolAddress,
        record: SessionRecord,
        _checkout: Option<SessionCheckoutKey>,
        _had_session: bool,
        _consumed_prekey: Option<PreKeyId>,
        _consumed_kyber: KyberPreKeyId,
    ) -> SessionCheckoutStoreResult {
        SessionCheckoutStoreResult::Unhandled(record)
    }

    fn cancel_session_checkout(
        &mut self,
        _address: &ProtocolAddress,
        _checkout: Option<SessionCheckoutKey>,
    ) {
    }
    async fn complete_session_checkout(&mut self) {}
    fn try_has_session(&self, _address: &ProtocolAddress) -> Option<Result<bool>> {
        None
    }
    async fn has_session(&self, address: &ProtocolAddress) -> Result<bool> {
        Ok(self
            .load_session(address)
            .await?
            .is_some_and(|record| record.session_state().is_some()))
    }
}
#[cfg_attr(target_arch="wasm32",async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
pub trait IdentityKeyStore: ThreadSafe {
    async fn get_identity_key_pair(&self) -> Result<IdentityKeyPair>;
    async fn get_local_registration_id(&self) -> Result<u32>;
    async fn save_identity(
        &mut self,
        address: &ProtocolAddress,
        identity: &IdentityKey,
    ) -> Result<IdentityChange>;
    /// Publish the authenticated identity before committing a new PQ session.
    /// `pq_generation` is the [`PqIdentityChanges`] generation captured for
    /// this attempt; durable implementations re-check it under their flush
    /// lock so a cache clear cannot leave a stale anchor behind.
    async fn save_identity_for_new_pq_session(
        &mut self,
        address: &ProtocolAddress,
        identity: &IdentityKey,
        pq_generation: u64,
    ) -> Result<IdentityChange> {
        let _ = pq_generation;
        self.save_identity(address, identity).await
    }
    /// Shared recovery state for new PQ sessions. The host serializes
    /// operations for the same session address through checkout completion.
    fn pq_identity_changes(&self) -> Option<Arc<PqIdentityChanges>> {
        None
    }
    /// The tracker only if one already exists. Read-only surfacing paths
    /// use this so ordinary traffic never allocates recovery state for
    /// peers that have never shown a PQ identity change.
    fn pq_identity_changes_existing(&self) -> Option<Arc<PqIdentityChanges>> {
        self.pq_identity_changes()
    }
    async fn is_trusted_identity(
        &self,
        address: &ProtocolAddress,
        identity: &IdentityKey,
        direction: Direction,
    ) -> Result<bool>;
    async fn get_identity(&self, address: &ProtocolAddress) -> Result<Option<IdentityKey>>;
    fn try_is_trusted_identity(
        &self,
        _address: &ProtocolAddress,
        _identity: &IdentityKey,
        _direction: Direction,
    ) -> Option<Result<bool>> {
        None
    }
    fn try_save_identity(
        &mut self,
        _address: &ProtocolAddress,
        _identity: &IdentityKey,
    ) -> Option<Result<IdentityChange>> {
        None
    }
}
#[cfg_attr(target_arch="wasm32",async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
pub trait PreKeyStore: ThreadSafe {
    async fn get_pre_key(&self, id: PreKeyId) -> Result<PreKeyRecord>;
    async fn save_pre_key(&mut self, id: PreKeyId, record: &PreKeyRecord) -> Result<()>;
    async fn remove_pre_key(&mut self, id: PreKeyId) -> Result<()>;
    fn kyber_prekeys(&mut self) -> Option<&mut dyn KyberPreKeyStore> {
        None
    }
}

#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
pub trait KyberPreKeyStore: ThreadSafe {
    /// Load this device's signed Kyber prekey. A missing or consumed ID
    /// returns [`SignalProtocolError::InvalidKyberPreKeyId`].
    async fn get_kyber_pre_key(&self, id: KyberPreKeyId) -> Result<KyberPreKeyRecord>;
}
#[cfg_attr(target_arch="wasm32",async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
pub trait SignedPreKeyStore: ThreadSafe {
    async fn get_signed_pre_key(&self, id: SignedPreKeyId) -> Result<SignedPreKeyRecord>;
    async fn save_signed_pre_key(
        &mut self,
        id: SignedPreKeyId,
        record: &SignedPreKeyRecord,
    ) -> Result<()>;
}
#[cfg_attr(target_arch="wasm32",async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
pub trait SenderKeyStore: ThreadSafe {
    async fn store_sender_key(
        &mut self,
        name: &SenderKeyName,
        record: SenderKeyRecord,
    ) -> Result<()>;
    async fn load_sender_key(&self, name: &SenderKeyName) -> Result<Option<SenderKeyRecord>>;
    async fn sender_key_lock(&self, _name: &SenderKeyName) -> Arc<async_lock::Mutex<()>> {
        Arc::new(async_lock::Mutex::new(()))
    }
    async fn session_setup_lock(&self, name: &SenderKeyName) -> Arc<async_lock::Mutex<()>> {
        self.sender_key_lock(name).await
    }
}
/// A checked-out slot is restored synchronously on drop. The host must implement
/// the checkout hooks when load transfers cache ownership; a borrowed-copy store
/// may use the default hooks because dropping that copy cannot hide its record.
pub struct SessionCheckout<'a, S: SessionStore + ?Sized> {
    store: &'a mut S,
    address: ProtocolAddress,
    record: Option<SessionRecord>,
    checkout: Option<SessionCheckoutKey>,
    had_session: bool,
}
impl<'a, S: SessionStore + ?Sized> SessionCheckout<'a, S> {
    pub async fn load(store: &'a mut S, address: &ProtocolAddress) -> Result<Option<Self>> {
        let (record, checkout) = if let Some(answer) = store.try_load_session_for_update(address) {
            answer?
        } else {
            store.load_session_for_update(address).await?
        };
        if record.is_none() {
            store.cancel_session_checkout(address, checkout);
            return Ok(None);
        }
        Ok(Some(Self {
            store,
            address: address.clone(),
            had_session: true,
            record,
            checkout,
        }))
    }
    pub(crate) async fn load_or_fresh(store: &'a mut S, address: &ProtocolAddress) -> Result<Self> {
        let (record, checkout) = if let Some(answer) = store.try_load_session_for_update(address) {
            answer?
        } else {
            store.load_session_for_update(address).await?
        };
        let had_session = record.is_some();
        Ok(Self {
            store,
            address: address.clone(),
            record: Some(record.unwrap_or_else(SessionRecord::new_fresh)),
            checkout,
            had_session,
        })
    }
    pub(super) fn supports_atomic_kyber_retirement(&self) -> bool {
        self.store.supports_atomic_kyber_retirement()
    }

    pub fn record(&self) -> &SessionRecord {
        self.record
            .as_ref()
            .expect("checkout record is present until consumed")
    }
    pub fn record_mut(&mut self) -> &mut SessionRecord {
        self.record
            .as_mut()
            .expect("checkout record is present until consumed")
    }
    /// Return the updated session without consuming a prekey.
    pub async fn commit(mut self) -> Result<()> {
        self.commit_received_in_place(None).await
    }
    /// Commit through [`SessionStore::try_store_received_session_from_checkout`].
    /// Hosts with deferred prekey deletion implement that hook to retain its
    /// intent across cancellation; the default keeps the ordinary store behavior.
    pub async fn commit_received(mut self, consumed_prekey: Option<PreKeyId>) -> Result<()> {
        self.commit_received_in_place(consumed_prekey).await
    }

    pub(super) async fn commit_received_in_place(
        &mut self,
        consumed_prekey: Option<PreKeyId>,
    ) -> Result<()> {
        self.commit_received_with_kyber(consumed_prekey, None).await
    }

    pub(super) async fn commit_received_with_kyber(
        &mut self,
        consumed_prekey: Option<PreKeyId>,
        consumed_kyber: Option<KyberPreKeyId>,
    ) -> Result<()> {
        let record = self.record.take().ok_or_else(|| {
            SignalProtocolError::InvalidState("checkout", "record already consumed".into())
        })?;
        let result = if let Some(kyber) = consumed_kyber {
            self.store.try_store_received_pq_session_from_checkout(
                &self.address,
                record,
                self.checkout,
                self.had_session,
                consumed_prekey,
                kyber,
            )
        } else {
            self.store.try_store_received_session_from_checkout(
                &self.address,
                record,
                self.checkout,
                self.had_session,
                consumed_prekey,
            )
        };
        match result {
            SessionCheckoutStoreResult::Stored => {
                self.checkout = None;
            }
            SessionCheckoutStoreResult::Rejected => {
                self.checkout = None;
                return Err(SignalProtocolError::InvalidState(
                    "SessionCheckout::commit",
                    "stale checkout".into(),
                ));
            }
            SessionCheckoutStoreResult::Pending(completion) => {
                self.checkout = None;
                if !completion.load(portable_atomic::Ordering::Acquire) {
                    self.store.complete_session_checkout().await;
                    if !completion.load(portable_atomic::Ordering::Acquire) {
                        return Err(SignalProtocolError::InvalidState(
                            "checkout",
                            "host did not complete queued restoration".into(),
                        ));
                    }
                }
            }
            SessionCheckoutStoreResult::Unhandled(record) => {
                if consumed_kyber.is_some() {
                    self.store
                        .cancel_session_checkout(&self.address, self.checkout.take());
                    return Err(SignalProtocolError::InvalidState(
                        "checkout",
                        "Kyber retirement was not handled".into(),
                    ));
                }
                if self.checkout.is_some() {
                    self.record = Some(record);
                    return Err(SignalProtocolError::InvalidState(
                        "checkout",
                        "owned checkout must implement synchronous restoration".into(),
                    ));
                }
                self.store.store_session(&self.address, record).await?;
            }
        }
        self.checkout = None;
        Ok(())
    }

    pub(super) fn receive_plaintext_commit(&self) -> Option<&dyn ReceivePlaintextCommit> {
        self.store.receive_plaintext_commit()
    }
}
impl<S: SessionStore + ?Sized> Drop for SessionCheckout<'_, S> {
    fn drop(&mut self) {
        if let Some(record) = self.record.take() {
            if !self.had_session
                && record.session_state().is_none()
                && record.inner.previous.is_empty()
            {
                self.store
                    .cancel_session_checkout(&self.address, self.checkout);
                return;
            }
            if let SessionCheckoutStoreResult::Unhandled(_) =
                self.store.try_store_session_from_checkout(
                    &self.address,
                    record,
                    self.checkout,
                    self.had_session,
                )
            {
                self.store
                    .cancel_session_checkout(&self.address, self.checkout);
            }
        } else if self.checkout.is_some() {
            self.store
                .cancel_session_checkout(&self.address, self.checkout);
        }
    }
}
pub async fn has_session<S: SessionStore + ?Sized>(
    store: &S,
    address: &ProtocolAddress,
) -> Result<bool> {
    if let Some(answer) = store.try_has_session(address) {
        answer
    } else {
        store.has_session(address).await
    }
}
pub async fn is_trusted_identity<I: IdentityKeyStore + ?Sized>(
    store: &I,
    address: &ProtocolAddress,
    identity: &IdentityKey,
    direction: Direction,
) -> Result<bool> {
    if let Some(answer) = store.try_is_trusted_identity(address, identity, direction) {
        answer
    } else {
        store
            .is_trusted_identity(address, identity, direction)
            .await
    }
}
pub(crate) async fn save_identity<I: IdentityKeyStore + ?Sized>(
    store: &mut I,
    address: &ProtocolAddress,
    identity: &IdentityKey,
) -> Result<IdentityChange> {
    if let Some(answer) = store.try_save_identity(address, identity) {
        answer
    } else {
        store.save_identity(address, identity).await
    }
}

#[cfg(test)]
mod pq_identity_tests {
    use super::*;

    #[test]
    fn full_pq_identity_recovery_preserves_existing_changes() {
        let pending = Arc::new(PqIdentityChanges::new(NonZeroUsize::MIN));
        let identity = IdentityKey::new(PublicKey::from_djb_public_key_bytes(&[7; 32]).unwrap());
        let generation = pending.generation();
        let first = ProtocolAddress::new("first", 0.into());
        let second = ProtocolAddress::new("second", 0.into());
        let reserve = |address| pending.clone().reserve(generation, address, identity);

        let mut unfinished = reserve(&first).unwrap();
        // A full tracker admits unrelated saves unreserved instead of
        // failing them, so one stuck peer cannot block the rest.
        assert_eq!(
            reserve(&second).unwrap().committed(),
            IdentityChange::NewOrUnchanged
        );
        unfinished.record_change(IdentityChange::ReplacedExisting);
        drop(unfinished);
        assert_eq!(
            reserve(&second).unwrap().committed(),
            IdentityChange::NewOrUnchanged
        );
        assert_eq!(
            reserve(&first).unwrap().committed(),
            IdentityChange::ReplacedExisting
        );

        // An unreserved publication that fails still retains its change
        // past the cap, and surfaces it on the retry for that address.
        let other = IdentityKey::new(PublicKey::from_djb_public_key_bytes(&[9; 32]).unwrap());
        let mut stuck = reserve(&first).unwrap();
        stuck.record_change(IdentityChange::ReplacedExisting);
        drop(stuck);
        let mut lost = pending.clone().reserve(generation, &second, other).unwrap();
        lost.record_change(IdentityChange::ReplacedExisting);
        drop(lost);
        assert_eq!(
            pending
                .clone()
                .reserve(generation, &second, other)
                .unwrap()
                .committed(),
            IdentityChange::ReplacedExisting
        );
        assert_eq!(
            reserve(&first).unwrap().committed(),
            IdentityChange::ReplacedExisting
        );

        let mut deleted = reserve(&first).unwrap();
        deleted.record_change(IdentityChange::ReplacedExisting);
        drop(deleted);
        pending.discard(&first);
        assert_eq!(
            reserve(&first).unwrap().committed(),
            IdentityChange::NewOrUnchanged
        );
    }

    #[test]
    fn retained_change_surfaces_only_for_its_identity_and_generation() {
        let pending = Arc::new(PqIdentityChanges::new(4.try_into().unwrap()));
        let identity = IdentityKey::new(PublicKey::from_djb_public_key_bytes(&[7; 32]).unwrap());
        let other_identity =
            IdentityKey::new(PublicKey::from_djb_public_key_bytes(&[9; 32]).unwrap());
        let generation = pending.generation();
        let address = ProtocolAddress::new("sender", 0.into());
        let mut failed = pending
            .clone()
            .reserve(generation, &address, identity)
            .unwrap();
        failed.record_change(IdentityChange::ReplacedExisting);
        drop(failed);

        assert_eq!(
            pending.take_pending(generation, &address, &other_identity),
            None
        );
        assert_eq!(
            pending.take_pending(generation.wrapping_add(1), &address, &identity),
            None
        );
        assert_eq!(
            pending.take_pending(generation, &address, &identity),
            Some(IdentityChange::ReplacedExisting)
        );
        assert_eq!(pending.take_pending(generation, &address, &identity), None);

        let mut failed = pending
            .clone()
            .reserve(generation, &address, identity)
            .unwrap();
        failed.record_change(IdentityChange::ReplacedExisting);
        drop(failed);
        pending.discard_pending(generation, &address);
        assert_eq!(pending.take_pending(generation, &address, &identity), None);
    }

    #[test]
    fn retained_change_from_a_cancelled_caller_surfaces_on_retry() {
        let pending = PqIdentityChanges::new(4.try_into().unwrap());
        let identity = IdentityKey::new(PublicKey::from_djb_public_key_bytes(&[7; 32]).unwrap());
        let generation = pending.generation();
        let address = ProtocolAddress::new("sender", 0.into());

        // Unchanged results retain nothing, and a stale generation cannot
        // resurrect a change into a cleared tracker.
        pending.retain_change(
            generation,
            &address,
            identity,
            IdentityChange::NewOrUnchanged,
        );
        assert_eq!(pending.take_pending(generation, &address, &identity), None);
        pending.retain_change(
            generation.wrapping_add(1),
            &address,
            identity,
            IdentityChange::ReplacedExisting,
        );
        assert_eq!(pending.take_pending(generation, &address, &identity), None);

        pending.retain_change(
            generation,
            &address,
            identity,
            IdentityChange::ReplacedExisting,
        );
        assert_eq!(
            pending.take_pending(generation, &address, &identity),
            Some(IdentityChange::ReplacedExisting)
        );
        assert_eq!(pending.take_pending(generation, &address, &identity), None);
    }

    #[test]
    fn cache_reset_fences_in_flight_pq_identity_publications() {
        let pending = Arc::new(PqIdentityChanges::new(2.try_into().unwrap()));
        let identity = IdentityKey::new(PublicKey::from_djb_public_key_bytes(&[7; 32]).unwrap());
        let sender = ProtocolAddress::new("sender", 0.into());
        let other = ProtocolAddress::new("other", 0.into());
        let reserve = |generation, address| {
            pending
                .clone()
                .reserve(generation, address, identity)
                .unwrap()
        };
        let old = pending.generation();
        let mut before_reset = reserve(old, &sender);
        before_reset.record_change(IdentityChange::ReplacedExisting);
        drop(before_reset);
        let mut stale = reserve(old, &sender);
        stale.record_change(IdentityChange::ReplacedExisting);
        let stale_commit = reserve(old, &other);
        pending.clear();
        let current = pending.generation();
        assert_eq!(
            reserve(current, &sender).committed(),
            IdentityChange::NewOrUnchanged
        );

        drop(stale);
        assert_eq!(
            reserve(current, &sender).committed(),
            IdentityChange::NewOrUnchanged
        );

        let mut new = reserve(current, &other);
        new.record_change(IdentityChange::ReplacedExisting);
        drop(new);
        assert_eq!(stale_commit.committed(), IdentityChange::NewOrUnchanged);
        assert_eq!(
            reserve(current, &other).committed(),
            IdentityChange::ReplacedExisting
        );
    }
}
