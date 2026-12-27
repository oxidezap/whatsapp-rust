//! Post-quantum (PQXDH) pairwise Signal sessions: the gates, and the signed
//! Kyber prekeys this device uploads so peers can start PQXDH sessions.
//!
//! Mirrors WhatsApp Web's `WAWebPQGatingUtils`, `WAWebUploadPQPrekeysJob`,
//! `WAPQUploadPreKeysProtocol` and the PQ branch of `WAWebHandlePreKeyLow`.

use crate::client::{Client, SessionInstallMode};
use crate::request::IqError;
use wacore::iq::abprops::web as abprops;
use wacore::iq::prekeys::{KyberPreKeyNode, PqPreKeyAddSpec, PqPreKeySetSpec};
use wacore::libsignal::protocol::{
    IdentityKey, IdentityKeyPair, KYBER_PRE_KEY_ID_LIMIT, KyberPreKeyRecord, ProtocolAddress,
    SessionRecord, SignalProtocolError, Timestamp,
};
use wacore::store::error::StoreError;
use wacore::store::traits::{KyberKeyKind, KyberPreKeyRow, KyberSetPlan, PreKeyUploadState};
use wacore::types::jid::JidExt as _;
use wacore_binary::JidExt as _;

/// Whether this client takes part in post-quantum (PQXDH) 1:1 sessions.
///
/// Incoming PQXDH messages are decrypted whenever the Kyber key they name is
/// stored, whatever the policy, so a peer that used one of our keys can
/// always reach us.
///
/// PQXDH uses libcrux except on x86-64 when the AVX2 backend is unavailable
/// or disabled. That path uses RustCrypto ML-KEM-1024, whose
/// [security notice](https://docs.rs/ml-kem/0.3.7/ml_kem/#security-warning)
/// reports no independent audit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum PqSignalPolicy {
    /// Upload no Kyber prekeys and create no PQ sessions (default). Live
    /// interoperability with WhatsApp is not yet verified, so it is opt-in.
    #[default]
    Disabled,
    /// Follow the server's A/B props like WhatsApp Web: `pq_keys_upload`
    /// uploads Kyber prekeys, and with it `pq_1on1_message_enabled` creates
    /// PQ sessions for 1:1 chats. Needs a backend that stores Kyber prekeys.
    FollowServer,
}

/// The PQ gates in effect, resolved from [`PqSignalPolicy`], the backend and
/// the server's A/B props.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PqGates {
    /// `pq_keys_upload`.
    pub(crate) keys_upload: bool,
    /// `isPq1on1MessageEnabled`: `pq_keys_upload && pq_1on1_message_enabled`.
    pub(crate) one_to_one: bool,
    /// `pq_batch_upload_size`.
    pub(crate) batch: u32,
    /// `pq_max_keys_on_server`.
    pub(crate) max_keys: u32,
}

const DEFAULT_PQ_BATCH_UPLOAD_SIZE: u32 = 10;
const DEFAULT_PQ_MAX_KEYS_ON_SERVER: u32 = 200;

// Keep a single batch below about 400 KiB of public-key material and limit
// the total work a server-supplied pool size can demand in one upload.
const MAX_PQ_BATCH_UPLOAD_SIZE: u32 = 256;
const MAX_PQ_MAX_KEYS_ON_SERVER: u32 = 4096;

impl PqGates {
    fn from_props(keys_upload: bool, one_to_one: bool, batch: i64, max_keys: i64) -> Self {
        fn clamp(value: i64, default: u32, limit: u32) -> u32 {
            if value <= 0 {
                return default;
            }
            u32::try_from(value).map_or(limit, |value| value.min(limit))
        }
        let max_keys = clamp(
            max_keys,
            DEFAULT_PQ_MAX_KEYS_ON_SERVER,
            MAX_PQ_MAX_KEYS_ON_SERVER,
        );
        Self {
            keys_upload,
            one_to_one: keys_upload && one_to_one,
            batch: clamp(
                batch,
                DEFAULT_PQ_BATCH_UPLOAD_SIZE,
                MAX_PQ_BATCH_UPLOAD_SIZE,
            )
            .min(max_keys),
            max_keys,
        }
    }
}

/// Why a Kyber prekey upload did not complete.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PqPreKeyError {
    #[error("kyber prekey store: {0}")]
    Store(#[from] StoreError),
    #[error("kyber prekey generation: {0}")]
    Signal(#[from] SignalProtocolError),
    #[error("kyber prekey upload: {0}")]
    Iq(#[from] IqError),
}

/// The content of one PQ SET. Its keys are stored as not-uploaded rows
/// before the request, so after an unknown outcome the same SET can be
/// rebuilt from the store and sent again, as `WAPQUploadPreKeysProtocol`
/// retries the same request. Repeated timeouts then do not pile up private
/// keys, and the resend survives a restart.
struct PqSet {
    plan: KyberSetPlan,
    spec: PqPreKeySetSpec,
}

/// Only a request error proves the server stored nothing, as
/// `WAPQUploadPreKeysProtocol` treats `SetResponseRequestError` and
/// `AddResponseRequestError`. After a timeout, disconnect or server error the
/// keys may be on the server, so their private halves are kept.
fn upload_rejected(error: &IqError) -> bool {
    matches!(error, IqError::ServerError { code, .. } if is_request_error(*code))
}

fn is_request_error(code: u16) -> bool {
    (400..500).contains(&code)
}

/// The ID `offset` positions after `start`, wrapped like
/// `WAWebUploadPQPrekeysJob`.
fn kyber_id_at(start: u32, offset: u32) -> u32 {
    ((u64::from(start) + u64::from(offset)) % u64::from(KYBER_PRE_KEY_ID_LIMIT)) as u32
}

fn kyber_row(record: &KyberPreKeyRecord) -> KyberPreKeyRow {
    KyberPreKeyRow {
        id: record.id().into(),
        record: record.serialize().into(),
        kind: KyberKeyKind::from_last_resort(record.is_last_resort()),
        upload_state: PreKeyUploadState::Pending,
        created_at_ms: i64::try_from(record.timestamp().epoch_millis()).unwrap_or(i64::MAX),
    }
}

pub(crate) enum PqRetryRefresh {
    Classic,
    Installed,
    RetireAfterClassic {
        address: ProtocolAddress,
        previous: std::sync::Arc<SessionRecord>,
    },
}

impl Client {
    /// Choose whether this client takes part in PQXDH sessions; see
    /// [`PqSignalPolicy`]. Applies from the next upload or send.
    pub fn set_pq_signal_policy(&self, policy: PqSignalPolicy) {
        let follow = policy == PqSignalPolicy::FollowServer;
        let was_following = self
            .pq_follow_server
            .load(std::sync::atomic::Ordering::Relaxed);
        self.pq_follow_server
            .store(follow, std::sync::atomic::Ordering::Relaxed);
        let props = self.ab_props();
        props.set_pq_interest(follow);
        if follow && !was_following {
            // Props fetched while disabled discarded the PQ codes, and a
            // delta fetch would never re-send them. Drop the seed so the
            // next fetch, which the gates trigger, is a full one.
            props.invalidate_seed();
        }
    }

    /// Returns the configured [`PqSignalPolicy`].
    pub fn pq_signal_policy(&self) -> PqSignalPolicy {
        if self
            .pq_follow_server
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            PqSignalPolicy::FollowServer
        } else {
            PqSignalPolicy::Disabled
        }
    }

    /// The gates in effect. A backend without Kyber storage stays classic.
    pub(crate) async fn pq_gates(&self) -> PqGates {
        let backend = self.persistence_manager.backend_ref();
        if self.pq_signal_policy() != PqSignalPolicy::FollowServer
            || !backend.supports_kyber_prekeys()
            || !backend.supports_atomic_kyber_retirement()
        {
            return PqGates::default();
        }
        let props = self.ab_props();
        if !props.is_seeded() {
            // Interest turned on after the seed fetch (or no fetch landed
            // yet): fetch now, full because the seed was invalidated, so
            // the reads below see the server's PQ values. Keep the IQ
            // future out of the seeded send path's frame.
            if let Err(error) = Box::pin(self.fetch_initial_props()).await {
                log::warn!("PQ gate props fetch failed, treating PQ as off: {error}");
            }
        }
        let _pq_read = props.admit_pq_read();
        let keys_upload = props.is_enabled(abprops::PQ_KEYS_UPLOAD).await;
        if !keys_upload {
            return PqGates::default();
        }
        PqGates::from_props(
            keys_upload,
            props.is_enabled(abprops::PQ_1ON1_MESSAGE_ENABLED).await,
            props.get_int(abprops::PQ_BATCH_UPLOAD_SIZE).await,
            props.get_int(abprops::PQ_MAX_KEYS_ON_SERVER).await,
        )
    }

    /// Clear the PQ migration flag before a classic prekey SET, as
    /// `WAWebUploadPreKeysJob` does; the Kyber keys are uploaded again after
    /// it. A failure stops the SET, so an accepted SET never leaves the old
    /// flag in place.
    pub(crate) async fn reset_pq_migration(&self) -> Result<(), StoreError> {
        let backend = self.persistence_manager.backend_ref();
        if !backend.supports_kyber_prekeys() {
            return Ok(());
        }
        backend.set_pq_migrated(false).await
    }

    /// Upload signed Kyber prekeys when `pq_keys_upload` is on and the
    /// upload has not completed since the last classic SET. Follows
    /// `WAWebUploadPQPrekeysJob.generateAndUploadPQPreKeys`: reserve max+1
    /// IDs, SET the last-resort key and the first batch, then ADD the rest in
    /// batches. Returns without a request when nothing is due.
    ///
    /// The caller must not hold `prekey_upload_lock`.
    #[inline(never)]
    pub(crate) async fn upload_pq_pre_keys(&self) -> Result<(), PqPreKeyError> {
        let gates = self.pq_gates().await;
        if !gates.keys_upload {
            return Ok(());
        }
        // Shared with the classic upload, whose SET clears the migration
        // flag. Without it, a Kyber SET acknowledged after that reset would
        // set the flag again and skip the Kyber upload the new classic SET
        // requires.
        let _guard = self.prekey_upload_lock.lock().await;
        let backend = self.persistence_manager.backend();
        if backend.load_pq_migrated().await? {
            return Ok(());
        }
        // Retire consumed keys durably before reconstructing a pending SET,
        // then hold the Kyber receive lock across reconstruction and the
        // SET publication itself: a peer consuming a key from the lost
        // first SET can neither slip between the eligibility check and the
        // send nor be re-offered by a SET built from a stale snapshot.
        if backend.load_kyber_set_plan().await?.is_some()
            && let Err(error) = self.flush_signal_cache_batch_safe().await
        {
            log::warn!("Failed to flush consumed Kyber keys before PQ SET resume: {error}");
        }
        let _kyber_guard = self.signal_cache.lock_kyber_receive().await;
        let (PqSet { plan, spec }, resumed) = match self.pending_pq_set(gates).await? {
            Some(set) => (set, true),
            None => (self.prepare_pq_set(gates).await?, false),
        };
        let sent: Vec<_> = spec
            .keys
            .iter()
            .map(|key| key.id)
            .chain([spec.last_resort.id])
            .collect();
        let mut uploaded = spec.keys.len() as u32;
        let KyberSetPlan {
            start,
            max_keys,
            batch,
        } = plan;
        if let Err(error) = self.execute(spec).await {
            // A rejection of a resend says nothing about the previous SET.
            // Peers may already have its keys, so only discard a fresh SET.
            if !resumed && upload_rejected(&error) {
                if let Err(error) = backend.remove_kyber_prekeys(&sent).await {
                    log::warn!("Failed to remove rejected Kyber prekeys: {error}");
                }
                if let Err(error) = backend.set_kyber_set_plan(None).await {
                    log::warn!("Failed to clear rejected Kyber SET: {error}");
                }
            }
            return Err(error.into());
        }
        // Marked before the migration flag: if marking fails the flag stays
        // off and the next call uploads again, instead of a migrated device
        // whose last-resort key a retry receipt cannot find.
        backend.mark_kyber_prekeys_uploaded(&sent).await?;
        backend.set_pq_migrated(true).await?;
        // The SET is published and marked; later ADD batches carry fresh
        // ids nobody can consume yet, so receives may proceed again.
        drop(_kyber_guard);

        let mut offset = uploaded;
        while offset < max_keys {
            let count = batch.min(max_keys - offset);
            match self.add_pq_pre_keys(start, offset, count).await {
                Ok(added) => uploaded += added,
                Err(error) => {
                    log::warn!(
                        "Kyber prekey upload incomplete, {uploaded}/{} keys uploaded: {error}",
                        max_keys
                    );
                    return Ok(());
                }
            }
            offset += batch;
        }
        log::info!("Uploaded {uploaded} Kyber prekeys and a last-resort key");
        Ok(())
    }

    /// Answer a `<pq_count>` low-key notification with one more batch, as
    /// `WAWebHandlePreKeyLow` does once the device is PQ-migrated. The caller
    /// must not hold `prekey_upload_lock`.
    #[inline(never)]
    pub(crate) async fn replenish_pq_pre_keys(&self) -> Result<(), PqPreKeyError> {
        let gates = self.pq_gates().await;
        if !gates.keys_upload {
            return Ok(());
        }
        let _guard = self.prekey_upload_lock.lock().await;
        let backend = self.persistence_manager.backend();
        if !backend.load_pq_migrated().await? {
            log::debug!("Skipping Kyber prekey replenish, PQ prekeys are not migrated");
            return Ok(());
        }
        let start = backend.reserve_kyber_prekey_ids(gates.batch).await?;
        self.add_pq_pre_keys(start, 0, gates.batch).await?;
        Ok(())
    }

    /// The `<pqkey>` a retry receipt carries (`WAWebSendRetryReceiptJob`):
    /// the latest uploaded last-resort key, only when PQ 1:1 messaging is on
    /// and the upload completed.
    pub(crate) async fn retry_receipt_kyber_key(&self) -> Option<KyberPreKeyNode> {
        if !self.pq_gates().await.one_to_one {
            return None;
        }
        let backend = self.persistence_manager.backend_ref();
        match backend.load_pq_migrated().await {
            Ok(true) => {}
            Ok(false) => return None,
            Err(error) => {
                log::warn!("Failed to read the PQ migration state for a retry receipt: {error}");
                return None;
            }
        }
        let row = match backend
            .load_latest_kyber_last_resort(PreKeyUploadState::Uploaded)
            .await
        {
            Ok(row) => row?,
            Err(error) => {
                log::warn!("Failed to load the Kyber last-resort key for a retry receipt: {error}");
                return None;
            }
        };
        match KyberPreKeyRecord::deserialize(&row.record) {
            Ok(record) => Some(KyberPreKeyNode::from_record(&record)),
            Err(error) => {
                log::warn!(
                    "Stored Kyber last-resort key {} is unreadable: {error}",
                    row.id
                );
                None
            }
        }
    }

    /// Recover only the SET whose exact range was persisted before transmission.
    async fn pending_pq_set(&self, gates: PqGates) -> Result<Option<PqSet>, StoreError> {
        let backend = self.persistence_manager.backend_ref();
        let Some(plan) = backend.load_kyber_set_plan().await? else {
            return Ok(None);
        };
        if plan.start >= KYBER_PRE_KEY_ID_LIMIT
            || plan.max_keys != gates.max_keys
            || plan.batch != gates.batch
        {
            return Ok(None);
        }
        // The upload path flushes consumed keys and holds the receive lock
        // across reconstruction and publication; direct callers still get
        // the consumed-id exclusion below.
        let last_id = kyber_id_at(plan.start, plan.max_keys);
        if self.signal_cache.kyber_prekey_consumed(last_id).await {
            return Ok(None);
        }
        let Some(row) = backend.load_kyber_prekey(last_id).await? else {
            return Ok(None);
        };
        if row.upload_state.is_uploaded() || row.kind != KyberKeyKind::LastResort {
            return Ok(None);
        }
        let Ok(last_resort) = KyberPreKeyRecord::deserialize(&row.record) else {
            return Ok(None);
        };
        let mut first = Vec::with_capacity(plan.batch as usize);
        for offset in 0..plan.batch {
            let id = kyber_id_at(plan.start, offset);
            if self.signal_cache.kyber_prekey_consumed(id).await {
                return Ok(None);
            }
            let Some(key) = backend.load_kyber_prekey(id).await? else {
                return Ok(None);
            };
            if key.upload_state.is_uploaded()
                || key.kind != KyberKeyKind::OneTime
                || key.created_at_ms != row.created_at_ms
            {
                return Ok(None);
            }
            let Ok(record) = KyberPreKeyRecord::deserialize(&key.record) else {
                return Ok(None);
            };
            first.push(record);
        }
        let spec = wacore::runtime::blocking(&*self.runtime, move || PqPreKeySetSpec {
            last_resort: KyberPreKeyNode::from_record(&last_resort),
            keys: first.iter().map(KyberPreKeyNode::from_record).collect(),
        })
        .await;
        Ok(Some(PqSet { plan, spec }))
    }

    async fn prepare_pq_set(&self, gates: PqGates) -> Result<PqSet, PqPreKeyError> {
        let backend = self.persistence_manager.backend();
        let start = backend.reserve_kyber_prekey_ids(gates.max_keys + 1).await?;
        let first_count = gates.batch.min(gates.max_keys);
        let ids = std::iter::once((kyber_id_at(start, gates.max_keys), KyberKeyKind::LastResort))
            .chain((0..first_count).map(|i| (kyber_id_at(start, i), KyberKeyKind::OneTime)))
            .collect();
        let mut keys = self.generate_and_store_kyber_pre_keys(ids).await?;
        let plan = KyberSetPlan {
            start,
            max_keys: gates.max_keys,
            batch: gates.batch,
        };
        backend.set_kyber_set_plan(Some(plan)).await?;
        let last_resort = keys.remove(0);
        keys.shrink_to_fit();
        Ok(PqSet {
            plan,
            spec: PqPreKeySetSpec { last_resort, keys },
        })
    }

    #[inline(never)]
    async fn add_pq_pre_keys(
        &self,
        start: u32,
        offset: u32,
        count: u32,
    ) -> Result<u32, PqPreKeyError> {
        let ids = (offset..offset + count)
            .map(|i| (kyber_id_at(start, i), KyberKeyKind::OneTime))
            .collect();
        let keys = self.generate_and_store_kyber_pre_keys(ids).await?;
        let backend = self.persistence_manager.backend();
        let ids: Vec<_> = keys.iter().map(|key| key.id).collect();
        let count = ids.len() as u32;
        if let Err(error) = self.execute(PqPreKeyAddSpec { keys }).await {
            if upload_rejected(&error)
                && let Err(error) = backend.remove_kyber_prekeys(&ids).await
            {
                log::warn!("Failed to remove rejected Kyber prekeys: {error}");
            }
            return Err(error.into());
        }
        backend.mark_kyber_prekeys_uploaded(&ids).await?;
        Ok(count)
    }

    /// Generate `(id, kind)` keys with one timestamp. ML-KEM key
    /// generation and the XEdDSA signatures are CPU work, so the batch runs
    /// on the blocking pool like the classic prekey batch.
    #[inline(never)]
    async fn generate_and_store_kyber_pre_keys(
        &self,
        ids: Vec<(u32, KyberKeyKind)>,
    ) -> Result<Vec<KyberPreKeyNode>, PqPreKeyError> {
        let identity: IdentityKeyPair = self
            .persistence_manager
            .get_device_snapshot()
            .identity_key
            .clone()
            .into();
        let now = Timestamp::from_epoch_millis(
            u64::try_from(self.runtime.wall_time_millis()).unwrap_or_default(),
        );
        let (rows, keys) = wacore::runtime::blocking(&*self.runtime, move || {
            let mut rng = rand::make_rng::<rand::rngs::StdRng>();
            let mut rows = Vec::with_capacity(ids.len());
            let mut keys = Vec::with_capacity(ids.len());
            for (id, kind) in ids {
                let (record, public) = KyberPreKeyRecord::generate_with_public_key(
                    id.into(),
                    &identity,
                    now,
                    kind.is_last_resort(),
                    &mut rng,
                )?;
                rows.push(kyber_row(&record));
                keys.push(KyberPreKeyNode {
                    id,
                    public: wacore::types::byte_roles::KyberPublicKey::from_vec(public),
                    signature: wacore::types::byte_roles::KyberPreKeySignature::from_bytes(
                        *record.signature(),
                    ),
                });
            }
            Ok::<_, SignalProtocolError>((rows, keys))
        })
        .await?;
        self.persistence_manager
            .backend_ref()
            .store_kyber_prekeys(&rows)
            .await?;
        Ok(keys)
    }
}

use wacore::types::jid::pq_send_address as pq_eligible_address;

/// Whether a 1:1 destination may take part in PQ fan-out. Bot
/// classification is checked on the original destination as well as the
/// LID-normalized wire destination: `is_bot` recognizes legacy PN bots by
/// their PN form, which LID normalization erases, so checking only the
/// wire JID would silently reclassify a bot as an ordinary LID user.
pub(crate) fn pq_destination_allows(
    original: &wacore_binary::Jid,
    wire: &wacore_binary::Jid,
) -> bool {
    matches!(
        wire.server,
        wacore_binary::Server::Pn | wacore_binary::Server::Lid
    ) && !original.is_bot()
        && !wire.is_bot()
}

impl Client {
    /// `WAWebSendRetryReceiptJob`'s is1on1 for a receipt's sender: a user
    /// that is neither a bot nor this account. Group and status receipts
    /// come from the group or broadcast JID and are excluded.
    pub(crate) fn is_pq_retry_peer(&self, from: &wacore_binary::Jid) -> bool {
        if !matches!(
            from.server,
            wacore_binary::Server::Pn | wacore_binary::Server::Lid
        ) || from.is_bot()
        {
            return false;
        }
        let device = self.persistence_manager.get_device_snapshot();
        !device
            .pn
            .as_ref()
            .is_some_and(|pn| from.is_same_user_as(pn))
            && !device
                .lid
                .as_ref()
                .is_some_and(|lid| from.is_same_user_as(lid))
    }

    /// The PQ half of `WAWebProcessRetryKeyBundle` for a 1:1 retry: drop
    /// the PQ session, then build a new one when the receipt carries a
    /// Kyber key. Reports whether a PQ session is available to the resend.
    #[inline(never)]
    pub(crate) async fn refresh_pq_session_from_retry(
        &self,
        requester: &wacore_binary::Jid,
        kyber: Option<KyberPreKeyNode>,
        classic: &wacore::libsignal::protocol::PreKeyBundle,
        mode: SessionInstallMode,
        adapter: &mut crate::store::signal_adapter::SignalProtocolStoreAdapter,
        rng: &mut rand::rngs::StdRng,
    ) -> Result<PqRetryRefresh, SignalProtocolError> {
        if !self.pq_gates().await.one_to_one {
            return Ok(PqRetryRefresh::Classic);
        }
        let Some(address) = pq_eligible_address(requester) else {
            return Ok(PqRetryRefresh::Classic);
        };
        let Some(kyber) = kyber else {
            let session_mutex = self.session_lock_for(address.as_str()).await;
            let _session_guard = session_mutex.lock().await;
            self.signal_cache.delete_session(&address).await;
            return Ok(PqRetryRefresh::Classic);
        };
        let previous = {
            let session_mutex = self.session_lock_for(address.as_str()).await;
            let _session_guard = session_mutex.lock().await;
            self.peek_pq_retry_session(&address).await?
        };
        let fallback = || match previous {
            Some(previous) => PqRetryRefresh::RetireAfterClassic {
                address: address.clone(),
                previous,
            },
            None => PqRetryRefresh::Classic,
        };
        let bundle = match classic.clone().with_kyber_pre_key(
            kyber.id.into(),
            kyber.public.into_vec(),
            kyber.signature.as_bytes(),
        ) {
            Ok(bundle) => bundle,
            Err(error) => {
                log::warn!("Retry bundle Kyber key is unusable: {error}");
                return Ok(fallback());
            }
        };
        match self
            .install_prekey_bundle_at(requester, &address, &bundle, adapter, rng, mode)
            .await
        {
            Ok(_) => {
                self.resolve_pending_pq_retirement(&address).await;
                log::debug!(
                    "Built a PQXDH session from a retry bundle for {}",
                    requester.observe()
                );
                Ok(PqRetryRefresh::Installed)
            }
            Err(error) => {
                log::warn!(
                    "Failed to build a PQXDH session for {} from a retry bundle: {error}",
                    requester.observe()
                );
                Ok(fallback())
            }
        }
    }

    async fn peek_pq_retry_session(
        &self,
        address: &ProtocolAddress,
    ) -> Result<Option<std::sync::Arc<SessionRecord>>, SignalProtocolError> {
        self.signal_cache
            .peek_session(address, self.persistence_manager.backend_ref())
            .await
            .map_err(|error| {
                SignalProtocolError::BackendError("load PQ retry session", Box::new(error))
            })
    }

    #[inline(never)]
    pub(crate) async fn retire_pq_session_after_classic_retry(
        &self,
        address: &ProtocolAddress,
        previous: &std::sync::Arc<SessionRecord>,
    ) -> Result<(), SignalProtocolError> {
        let lock = self.session_lock_for(address.as_str()).await;
        let _guard = lock.lock().await;
        fn base_key(record: &SessionRecord) -> Option<&[u8]> {
            record.session_state()?.alice_base_key().ok()
        }

        let Some(current) = self.peek_pq_retry_session(address).await? else {
            return Ok(());
        };
        if std::sync::Arc::ptr_eq(&current, previous)
            || base_key(&current).is_some_and(|base| Some(base) == base_key(previous))
        {
            self.signal_cache.delete_session(address).await;
        }
        Ok(())
    }

    /// Clear a pending retirement once a verified replacement session is
    /// installed for the identity the ordinary anchor currently holds. The
    /// saved intent may name an older identity a later authenticated
    /// install superseded, so the decision reads the anchor under the
    /// ordinary lock (the installer holds the PQ lock, taken second).
    async fn resolve_pending_pq_retirement(&self, pq_address: &ProtocolAddress) {
        let Some(ordinary_name) = wacore::types::jid::scoped_session_base_name(pq_address.name())
        else {
            return;
        };
        let ordinary = ProtocolAddress::new(ordinary_name, pq_address.device_id());
        let ordinary_lock = self.session_lock_for(ordinary.as_str()).await;
        let _ordinary_guard = ordinary_lock.lock().await;
        let Some(anchor) = (match self
            .signal_cache
            .get_identity(&ordinary, self.persistence_manager.backend_ref())
            .await
        {
            Ok(Some(bytes)) => {
                wacore::libsignal::protocol::PublicKey::from_djb_public_key_bytes(&bytes)
                    .ok()
                    .map(IdentityKey::new)
            }
            _ => None,
        }) else {
            return;
        };
        if let Ok(Some(record)) = self.peek_pq_retry_session(pq_address).await {
            let remote = record
                .session_state()
                .and_then(|state| state.remote_identity_key().ok())
                .flatten();
            if remote.as_ref() == Some(&anchor) {
                self.clear_pending_pq_retirement(pq_address);
            }
        }
    }

    fn clear_pending_pq_retirement(&self, pq_address: &ProtocolAddress) {
        if let Some(tracker) = self.signal_cache.pq_identity_changes_if_initialized() {
            tracker.clear_pending_retirement(pq_address);
        }
    }

    /// Retire the primary PQ session after an authenticated classic receive
    /// replaced the ordinary identity. The PQ session is deleted unless it
    /// already belongs to `current`. The caller holds the ordinary session
    /// lock; the PQ lock is taken second, the ordinary-before-PQ order.
    #[inline(never)]
    pub(crate) async fn retire_stale_pq_primary_session(
        &self,
        ordinary: &ProtocolAddress,
        current: &IdentityKey,
    ) {
        let Some(pq_address) = wacore::types::jid::pq_session_address(ordinary) else {
            return;
        };
        let lock = self.session_lock_for(pq_address.as_str()).await;
        let _guard = lock.lock().await;
        match self.peek_pq_retry_session(&pq_address).await {
            Ok(Some(record)) => {
                let remote = record
                    .session_state()
                    .and_then(|state| state.remote_identity_key().ok())
                    .flatten();
                if remote.as_ref() != Some(current) {
                    self.signal_cache.delete_session(&pq_address).await;
                }
                self.clear_pending_pq_retirement(&pq_address);
            }
            Ok(None) => {
                self.clear_pending_pq_retirement(&pq_address);
            }
            Err(error) => {
                // A later receive for the new identity reports no further
                // change, so nothing would retry this. Retain the intent:
                // selection stays blocked and the ensure pass retries.
                self.signal_cache
                    .pq_identity_changes()
                    .record_pending_retirement(&pq_address, *current);
                log::warn!("Failed to read the PQ primary session for stale retirement: {error}");
            }
        }
    }

    /// Create PQ sessions for the devices of a 1:1 fan-out that have no
    /// session yet, as the PQ branch of `WAWebManageE2ESessionsJob` does: a
    /// device with a classic or PQ session is satisfied; the rest are
    /// fetched with `pqsupport`, and a bundle with a Kyber key builds a PQ
    /// session, one without it a classic session. Returns the devices left
    /// for the classic ensure, which also covers any device this pass could
    /// not settle, so a PQ failure falls back to a classic session.
    #[inline(never)]
    pub(crate) async fn ensure_pq_sessions(
        &self,
        devices: &[wacore_binary::Jid],
    ) -> Vec<wacore_binary::Jid> {
        self.wait_for_offline_delivery_end().await;
        let backend = self
            .persistence_manager
            .get_device_snapshot()
            .backend
            .clone();
        let mut classic = Vec::with_capacity(devices.len());
        let mut candidates = Vec::new();
        for device in devices {
            let Some(pq_address) = pq_eligible_address(device) else {
                classic.push(device.clone());
                continue;
            };
            if self
                .signal_cache
                .pq_identity_changes_if_initialized()
                .is_some_and(|tracker| tracker.pending_retirement(&pq_address).is_some())
            {
                // Decide from the current ordinary anchor, not the saved
                // intent: a newer authenticated session may have superseded
                // it since the failed inspection. If the anchor cannot be
                // read, keep the intent and the selection block.
                let ordinary = device.to_protocol_address();
                let ordinary_lock = self.session_lock_for(ordinary.as_str()).await;
                let _ordinary_guard = ordinary_lock.lock().await;
                if let Ok(Some(bytes)) = self.signal_cache.get_identity(&ordinary, &*backend).await
                    && let Ok(public) =
                        wacore::libsignal::protocol::PublicKey::from_djb_public_key_bytes(&bytes)
                {
                    self.retire_stale_pq_primary_session(&ordinary, &IdentityKey::new(public))
                        .await;
                }
            }
            if self.signal_cache.try_has_session(&pq_address) != Some(true) {
                candidates.push(device.clone());
            }
        }
        if candidates.is_empty() {
            return classic;
        }

        let mut reservation = self.ensure_inflight.reserve_pq(&candidates);
        let mut fetch = Vec::new();
        let mut satisfied = Vec::new();
        for device in std::mem::take(&mut reservation.owned) {
            let Some(pq_address) = pq_eligible_address(&device) else {
                classic.push(device);
                continue;
            };
            match self.signal_cache.has_session(&pq_address, &*backend).await {
                Ok(true) => satisfied.push(device),
                Ok(false)
                    if matches!(
                        self.signal_cache
                            .has_session(&device.to_protocol_address(), &*backend)
                            .await,
                        Ok(false)
                    ) =>
                {
                    fetch.push(device);
                }
                _ => classic.push(device),
            }
        }
        if !fetch.is_empty() {
            let mut adapter = self.signal_adapter();
            let mut rng = rand::make_rng::<rand::rngs::StdRng>();
            for batch in fetch.chunks(crate::session::SESSION_CHECK_BATCH_SIZE) {
                let outcome = match self
                    .fetch_pre_keys_scoped(
                        batch,
                        Some(wacore::iq::prekeys::PreKeyFetchReason::Identity),
                        true,
                    )
                    .await
                {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        log::warn!("PQ prekey fetch failed, using classic sessions: {error}");
                        classic.extend_from_slice(batch);
                        continue;
                    }
                };
                for device in batch {
                    let Some(bundle) = outcome.bundles.get(device) else {
                        classic.push(device.clone());
                        continue;
                    };
                    let installed = match pq_eligible_address(device) {
                        Some(pq_address) if bundle.has_kyber_pre_key() => self
                            .install_prekey_bundle_at(
                                device,
                                &pq_address,
                                bundle,
                                &mut adapter,
                                &mut rng,
                                SessionInstallMode::IfMissing,
                            )
                            .await
                            .map(drop),
                        _ => self
                            .install_classic_prekey_bundle(
                                device,
                                bundle,
                                &mut adapter,
                                &mut rng,
                                SessionInstallMode::IfMissing,
                            )
                            .await
                            .map(drop),
                    };
                    match installed {
                        Ok(()) => satisfied.push(device.clone()),
                        Err(error) => {
                            log::warn!(
                                "Failed to build a session for {} from a PQ fetch: {error}",
                                device.observe()
                            );
                            classic.push(device.clone());
                        }
                    }
                }
            }
        }
        if !satisfied.is_empty() {
            match self.flush_signal_cache_batch_safe().await {
                Ok(()) => reservation.complete(&satisfied),
                Err(error) => log::warn!("Failed to flush sessions during PQ ensure: {error}"),
            }
        }
        for device in reservation.wait().await {
            if let Some(address) = pq_eligible_address(&device)
                && matches!(
                    self.signal_cache.has_session(&address, &*backend).await,
                    Ok(true)
                )
            {
                continue;
            }
            classic.push(device);
        }
        classic
    }

    /// Session locks for the PQ sessions of `devices` that may have one,
    /// in the same order as [`Self::session_guards_for`] takes its keys.
    pub(crate) async fn pq_session_guards_for(
        &self,
        devices: &[wacore_binary::Jid],
    ) -> Vec<async_lock::MutexGuardArc<()>> {
        let mut guards = Vec::new();
        for address in devices.iter().filter_map(pq_eligible_address) {
            let mutex = self.session_lock_for(address.as_str()).await;
            guards.push(mutex.lock_arc().await);
        }
        guards
    }

    /// Whether a 1:1 resend to `device` uses its PQ session: one exists and
    /// PQ 1:1 messaging is on (`WAWebPQSessionScope.resolvePqSendScope`).
    pub(crate) async fn pq_resend_address(
        &self,
        device: &wacore_binary::Jid,
    ) -> Option<ProtocolAddress> {
        if !self.pq_gates().await.one_to_one {
            return None;
        }
        let address = pq_eligible_address(device)?;
        let backend = self
            .persistence_manager
            .get_device_snapshot()
            .backend
            .clone();
        match self.signal_cache.has_session(&address, &*backend).await {
            Ok(true) => Some(address),
            Ok(false) => None,
            Err(error) => {
                log::warn!(
                    "Failed to read the PQ session of {}: {error}",
                    device.observe()
                );
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq};
    use std::sync::Arc;
    use wacore_binary::Node;
    use wacore_binary::builder::NodeBuilder;

    /// A client that follows the server, with the PQ props on and small
    /// sizes so a full upload is one SET of 2 keys and one ADD of 2 keys.
    async fn pq_client() -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        let (client, transport) = create_iq_test_client().await;
        client.set_pq_signal_policy(PqSignalPolicy::FollowServer);
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [
                    (abprops::PQ_KEYS_UPLOAD.code, "1".into()),
                    (abprops::PQ_1ON1_MESSAGE_ENABLED.code, "1".into()),
                    (abprops::PQ_BATCH_UPLOAD_SIZE.code, "2".into()),
                    (abprops::PQ_MAX_KEYS_ON_SERVER.code, "4".into()),
                ]
                .into_iter(),
            )
            .await;
        (client, transport)
    }

    fn spawn_upload(client: &Arc<Client>) -> tokio::task::JoinHandle<Result<(), PqPreKeyError>> {
        let client = client.clone();
        tokio::spawn(async move { client.upload_pq_pre_keys().await })
    }

    async fn sent(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
    ) -> (String, Node) {
        let node = decode_sent_iq(transport, index).await.get().to_owned();
        let id = node
            .attrs()
            .optional_string("id")
            .expect("every IQ carries an id")
            .into_owned();
        (id, node)
    }

    fn result(id: &str) -> Node {
        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", id)
            .attr("from", "s.whatsapp.net")
            .build()
    }

    fn error(id: &str, code: u16) -> Node {
        NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("id", id)
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("error")
                .attr("code", code.to_string())
                .attr("text", "test")
                .build()])
            .build()
    }

    /// The last-resort key and the one-time keys of a PQ SET.
    fn set_keys(node: &Node) -> (KyberPreKeyNode, Vec<KyberPreKeyNode>) {
        let last_resort = node
            .get_optional_child("pq_last_resort_key")
            .and_then(|child| KyberPreKeyNode::parse(&child.as_node_ref()))
            .expect("a PQ SET carries a last-resort key");
        (last_resort, list_keys(node))
    }

    fn list_keys(node: &Node) -> Vec<KyberPreKeyNode> {
        node.get_optional_child("pq_list")
            .and_then(Node::children)
            .unwrap_or_default()
            .iter()
            .map(|key| KyberPreKeyNode::parse(&key.as_node_ref()).expect("valid key"))
            .collect()
    }

    #[tokio::test]
    async fn a_disabled_policy_sends_no_pq_upload() {
        let (client, transport) = create_iq_test_client().await;
        assert_eq!(client.pq_signal_policy(), PqSignalPolicy::Disabled);
        client.upload_pq_pre_keys().await.unwrap();
        client.replenish_pq_pre_keys().await.unwrap();
        assert!(client.retry_receipt_kyber_key().await.is_none());
        assert!(transport.sent().is_empty());
    }

    #[tokio::test]
    async fn a_full_upload_migrates_and_feeds_retry_receipts() {
        let (client, transport) = pq_client().await;
        let backend = client.persistence_manager.backend();
        let upload = spawn_upload(&client);

        let (id, set) = sent(&transport, 0).await;
        assert_eq!(
            set.attrs().optional_string("xmlns").as_deref(),
            Some("encrypt")
        );
        let (last_resort, first) = set_keys(&set);
        assert_eq!(first.iter().map(|key| key.id).collect::<Vec<_>>(), [1, 2]);
        // Max keys 4 reserve ids 1..=5; the last-resort key takes the last.
        assert_eq!(last_resort.id, 5);
        answer_iq(&client, &id, &result(&id)).await;

        let (id, add) = sent(&transport, 1).await;
        assert_eq!(
            add.get_optional_child("op")
                .and_then(|op| op.attrs().optional_string("mode").map(|m| m.into_owned()))
                .as_deref(),
            Some("add")
        );
        let added = list_keys(&add);
        assert_eq!(added.iter().map(|key| key.id).collect::<Vec<_>>(), [3, 4]);
        answer_iq(&client, &id, &result(&id)).await;
        upload.await.unwrap().unwrap();

        assert!(backend.load_pq_migrated().await.unwrap());
        for key in first.iter().chain(&added).chain([&last_resort]) {
            let id = key.id;
            let row = backend.load_kyber_prekey(id).await.unwrap().unwrap();
            assert_eq!(row.upload_state, PreKeyUploadState::Uploaded, "key {id}");
            assert_eq!(row.kind.is_last_resort(), id == 5);
            let stored = KyberPreKeyRecord::deserialize(&row.record).unwrap();
            assert_eq!(key, &KyberPreKeyNode::from_record(&stored));
        }
        assert_eq!(client.retry_receipt_kyber_key().await, Some(last_resort));

        // A migrated device does not upload again.
        client.upload_pq_pre_keys().await.unwrap();
        assert_eq!(transport.sent().len(), 2);
    }

    #[tokio::test]
    async fn a_request_error_deletes_the_rejected_keys() {
        let (client, transport) = pq_client().await;
        let backend = client.persistence_manager.backend();
        let upload = spawn_upload(&client);
        let (id, set) = sent(&transport, 0).await;
        let (last_resort, first) = set_keys(&set);
        answer_iq(&client, &id, &error(&id, 406)).await;
        assert!(upload.await.unwrap().is_err());

        assert!(!backend.load_pq_migrated().await.unwrap());
        for key in std::iter::once(&last_resort).chain(&first) {
            assert!(backend.load_kyber_prekey(key.id).await.unwrap().is_none());
        }
        assert!(client.retry_receipt_kyber_key().await.is_none());

        // The next attempt mints new ids instead of reusing rejected ones.
        let upload = spawn_upload(&client);
        let (id, set) = sent(&transport, 1).await;
        let (retry_last_resort, retry_first) = set_keys(&set);
        assert_eq!(retry_first[0].id, 6);
        assert_ne!(retry_last_resort, last_resort);
        answer_iq(&client, &id, &error(&id, 400)).await;
        assert!(upload.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn an_uncertain_failure_resends_the_same_keys() {
        let (client, transport) = pq_client().await;
        let backend = client.persistence_manager.backend();
        let upload = spawn_upload(&client);
        let (id, set) = sent(&transport, 0).await;
        let first_attempt = set_keys(&set);
        answer_iq(&client, &id, &error(&id, 500)).await;
        assert!(upload.await.unwrap().is_err());

        // The server may have stored the keys, so their private halves stay.
        for key in std::iter::once(&first_attempt.0).chain(&first_attempt.1) {
            let row = backend.load_kyber_prekey(key.id).await.unwrap().unwrap();
            assert_eq!(row.upload_state, PreKeyUploadState::Pending);
        }
        assert!(!backend.load_pq_migrated().await.unwrap());
        let mut gates = client.pq_gates().await;
        gates.batch = 1;
        assert!(client.pending_pq_set(gates).await.unwrap().is_none());

        let upload = spawn_upload(&client);
        let (id, set) = sent(&transport, 1).await;
        assert_eq!(set_keys(&set), first_attempt, "the same SET is sent again");
        answer_iq(&client, &id, &error(&id, 429)).await;
        assert!(upload.await.unwrap().is_err());
        for key in std::iter::once(&first_attempt.0).chain(&first_attempt.1) {
            assert!(backend.load_kyber_prekey(key.id).await.unwrap().is_some());
        }

        let upload = spawn_upload(&client);
        let (id, set) = sent(&transport, 2).await;
        assert_eq!(set_keys(&set), first_attempt);
        answer_iq(&client, &id, &result(&id)).await;
        let (id, _) = sent(&transport, 3).await;
        // An ADD failure leaves the device migrated with fewer one-time keys.
        answer_iq(&client, &id, &error(&id, 500)).await;
        upload.await.unwrap().unwrap();
        assert!(backend.load_pq_migrated().await.unwrap());
    }

    /// A Kyber upload waits for a classic upload in flight, whose SET clears
    /// the migration flag, so an older Kyber SET cannot set it again after.
    #[tokio::test]
    async fn pq_uploads_wait_for_the_classic_upload_lock() {
        let (client, transport) = pq_client().await;
        let classic = client.prekey_upload_lock.lock().await;
        let upload = spawn_upload(&client);
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        assert!(transport.sent().is_empty(), "the SET waits for the lock");
        drop(classic);
        let (id, set) = sent(&transport, 0).await;
        assert!(set.get_optional_child("pq_last_resort_key").is_some());
        answer_iq(&client, &id, &error(&id, 500)).await;
        assert!(upload.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn replenish_waits_for_the_migration_then_adds_one_batch() {
        let (client, transport) = pq_client().await;
        let backend = client.persistence_manager.backend();
        client.replenish_pq_pre_keys().await.unwrap();
        assert!(transport.sent().is_empty(), "not migrated yet");

        backend.set_pq_migrated(true).await.unwrap();
        let replenish = {
            let client = client.clone();
            tokio::spawn(async move { client.replenish_pq_pre_keys().await })
        };
        let (id, add) = sent(&transport, 0).await;
        assert_eq!(list_keys(&add).len(), 2);
        assert!(add.get_optional_child("pq_last_resort_key").is_none());
        answer_iq(&client, &id, &result(&id)).await;
        replenish.await.unwrap().unwrap();
    }

    fn test_pq_bundle(rng: &mut rand::rngs::StdRng) -> wacore::libsignal::protocol::PreKeyBundle {
        use wacore::libsignal::protocol::{KeyPair, PreKeyBundle};
        let identity = IdentityKeyPair::generate(rng);
        let signed = KeyPair::generate(rng);
        let signature = identity
            .private_key()
            .calculate_signature(&signed.public_key.serialize(), rng)
            .unwrap();
        let classic = PreKeyBundle::new(
            42,
            1.into(),
            None,
            3.into(),
            signed.public_key,
            signature.to_vec(),
            *identity.identity_key(),
        )
        .unwrap();
        let key = KyberPreKeyRecord::generate(
            4.into(),
            &identity,
            Timestamp::from_epoch_millis(1),
            true,
            rng,
        )
        .unwrap();
        classic
            .with_kyber_pre_key(key.id(), key.public_key(), key.signature())
            .unwrap()
    }

    #[tokio::test]
    async fn a_pq_install_keeps_a_classic_session_that_finished_first() {
        let (client, _) = pq_client().await;
        let peer = wacore_binary::Jid::lid("100000000000089");
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let pq = test_pq_bundle(&mut rng);
        let classic = pq.clone().without_kyber_pre_key();
        let mut adapter = client.signal_adapter();
        client
            .install_prekey_bundle_cached(&peer, &classic, &mut adapter, &mut rng)
            .await
            .unwrap();

        let pq_address = pq_eligible_address(&peer).unwrap();
        client
            .install_prekey_bundle_at(
                &peer,
                &pq_address,
                &pq,
                &mut adapter,
                &mut rng,
                SessionInstallMode::IfMissing,
            )
            .await
            .unwrap();

        let backend = client.persistence_manager.backend_ref();
        assert!(
            client
                .signal_cache
                .has_session(&peer.to_protocol_address(), backend)
                .await
                .unwrap()
        );
        assert!(
            !client
                .signal_cache
                .has_session(&pq_address, backend)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn pq_primary_rotation_retires_the_classic_session() {
        let (client, _) = pq_client().await;
        let peer = wacore_binary::Jid::lid("100000000000089");
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let classic = test_pq_bundle(&mut rng).without_kyber_pre_key();
        let pq = test_pq_bundle(&mut rng);
        let mut adapter = client.signal_adapter();
        client
            .install_prekey_bundle_cached(&peer, &classic, &mut adapter, &mut rng)
            .await
            .unwrap();
        let pq_address = pq_eligible_address(&peer).unwrap();
        let change = client
            .install_prekey_bundle_at(
                &peer,
                &pq_address,
                &pq,
                &mut adapter,
                &mut rng,
                SessionInstallMode::Replace,
            )
            .await
            .unwrap();
        assert!(change.is_changed());
        assert!(
            !client
                .signal_cache
                .has_session(
                    &peer.to_protocol_address(),
                    client.persistence_manager.backend_ref()
                )
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn pq_retry_retirement_follows_the_ratchet_across_writes() {
        use wacore::libsignal::protocol::message_encrypt;

        let (client, _) = pq_client().await;
        let peer = wacore_binary::Jid::lid("100000000000089");
        let address = pq_eligible_address(&peer).unwrap();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let bundle = test_pq_bundle(&mut rng);
        let mut adapter = client.signal_adapter();
        client
            .install_prekey_bundle_at(
                &peer,
                &address,
                &bundle,
                &mut adapter,
                &mut rng,
                SessionInstallMode::Replace,
            )
            .await
            .unwrap();
        let previous = client
            .peek_pq_retry_session(&address)
            .await
            .unwrap()
            .unwrap();
        message_encrypt(
            b"advance the ratchet",
            &address,
            &mut adapter.session_store,
            &mut adapter.identity_store,
        )
        .await
        .unwrap();
        client
            .retire_pq_session_after_classic_retry(&address, &previous)
            .await
            .unwrap();
        assert!(
            client
                .peek_pq_retry_session(&address)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn public_classic_decrypt_rejects_a_pq_envelope() {
        use wacore::libsignal::protocol::{CiphertextMessage, message_encrypt};
        use wacore::message_processing::EncType;

        let (client, _) = pq_client().await;
        let peer = wacore_binary::Jid::lid("100000000000089");
        let address = pq_eligible_address(&peer).unwrap();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let bundle = test_pq_bundle(&mut rng);
        let mut adapter = client.signal_adapter();
        client
            .install_prekey_bundle_at(
                &peer,
                &address,
                &bundle,
                &mut adapter,
                &mut rng,
                SessionInstallMode::Replace,
            )
            .await
            .unwrap();
        let ciphertext = message_encrypt(
            b"scoped envelope",
            &address,
            &mut adapter.session_store,
            &mut adapter.identity_store,
        )
        .await
        .unwrap();
        let CiphertextMessage::PreKeySignalMessage(ciphertext) = ciphertext else {
            panic!("new PQ session must send a prekey envelope");
        };
        assert!(matches!(
            client
                .signal()
                .decrypt_message(&peer, EncType::PreKeyMessage, ciphertext.serialized())
                .await,
            Err(crate::SignalError::Unsupported(_))
        ));
        assert!(matches!(
            client
                .signal()
                .decrypt_message(&peer, EncType::Message, ciphertext.message().serialized())
                .await,
            Err(crate::SignalError::Protocol(
                SignalProtocolError::SessionNotFound(_)
            ))
        ));
    }

    async fn test_resend_client() -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        wacore_binary::Jid,
        ProtocolAddress,
    ) {
        let (client, transport) = pq_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetAccount(Some(
                Default::default(),
            )))
            .await;
        let peer = wacore_binary::Jid::lid("100000000000089");
        let address = pq_eligible_address(&peer).unwrap();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let bundle = test_pq_bundle(&mut rng);
        let mut adapter = client.signal_adapter();
        client
            .install_prekey_bundle_cached(
                &peer,
                &bundle.clone().without_kyber_pre_key(),
                &mut adapter,
                &mut rng,
            )
            .await
            .unwrap();
        client
            .install_prekey_bundle_at(
                &peer,
                &address,
                &bundle,
                &mut adapter,
                &mut rng,
                SessionInstallMode::Replace,
            )
            .await
            .unwrap();
        (client, transport, peer, address)
    }

    fn test_resend_request(
        chat: wacore_binary::Jid,
        peer: wacore_binary::Jid,
    ) -> crate::retry::PreparedRetransmission {
        let mut message = waproto::whatsapp::Message::default();
        message.conversation = Some("test resend".into());
        crate::retry::PreparedRetransmission {
            scheduled: None,
            route: crate::retry::RetransmissionRoute::Direct,
            session_policy: crate::retry::RetrySessionPolicy::AllowPq,
            chat,
            wire_requester: peer.clone(),
            encryption_jid: peer,
            message: Arc::new(message),
            message_id: "RETRY001".into(),
            retry_count: 1,
            recipient: None,
            group_info: None,
            pre_encoded: None,
            audience_envelope: None,
        }
    }

    #[tokio::test]
    async fn pq_resend_rechecks_the_session_after_waiting_for_its_lock() {
        let (client, _, peer, address) = test_resend_client().await;
        let lock = client.session_lock_for(address.as_str()).await;
        let guard = lock.lock().await;
        let resend = client.retransmit_message_prepared(test_resend_request(peer.clone(), peer));
        futures::pin_mut!(resend);
        assert!(futures::poll!(&mut resend).is_pending());
        client.signal_cache.delete_session(&address).await;
        drop(guard);
        resend.await.unwrap();
    }

    #[tokio::test]
    async fn bot_dm_resend_remains_classic_after_device_resolution() {
        let (client, transport, peer, _) = test_resend_client().await;
        let bot = wacore_binary::Jid::pn("13135550000");
        client
            .retransmit_message_prepared(test_resend_request(bot, peer))
            .await
            .unwrap();
        let (_, stanza) = sent(&transport, 0).await;
        let enc = stanza
            .get_optional_child("enc")
            .expect("pairwise ciphertext");
        assert!(enc.attrs().optional_string("session_type").is_none());
    }

    #[tokio::test]
    async fn pq_retry_snapshot_propagates_a_backend_failure() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::AtomicBool;

        let (mut backend, _) = ProbeBackend::new();
        backend.fail_before_method = Some(("get_session", Arc::new(AtomicBool::new(true))));
        let (client, _) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
        let peer = wacore_binary::Jid::lid("100000000000089");
        let address = pq_eligible_address(&peer).unwrap();
        assert!(matches!(
            client.peek_pq_retry_session(&address).await,
            Err(SignalProtocolError::BackendError(
                "load PQ retry session",
                _
            ))
        ));
    }

    /// Mark one uploaded Kyber key consumed the way an inbound PQ receive
    /// would: checkout, restore with the consumed intent buffered.
    async fn mark_kyber_consumed(client: &Client, consumed: u32) {
        let peer = ProtocolAddress::new("100000000000089@lid_pq", 0.into());
        let backend = client.persistence_manager.backend_ref();
        let (_, checkout) = client
            .signal_cache
            .checkout_session(&peer, backend)
            .await
            .unwrap();
        let restored = client.signal_cache.restore_session_with_consumed_prekeys(
            &peer,
            SessionRecord::new_fresh(),
            checkout,
            false,
            None,
            Some(consumed),
        );
        assert!(matches!(
            restored,
            wacore::libsignal::protocol::SessionCheckoutStoreResult::Stored
        ));
        assert!(client.signal_cache.kyber_prekey_consumed(consumed).await);
    }

    /// A resumed SET must not re-offer a Kyber key a peer already consumed
    /// from the lost first SET: the consumed row is retired on flush and
    /// the pending SET is rebuilt with fresh ids.
    #[tokio::test]
    async fn a_consumed_kyber_key_is_not_reoffered_on_resume() {
        let (client, transport) = pq_client().await;
        let upload = spawn_upload(&client);
        let (id, set) = sent(&transport, 0).await;
        let (_, first) = set_keys(&set);
        answer_iq(&client, &id, &error(&id, 500)).await;
        assert!(upload.await.unwrap().is_err());

        let consumed = first[0].id;
        mark_kyber_consumed(&client, consumed).await;

        assert!(
            client
                .pending_pq_set(client.pq_gates().await)
                .await
                .unwrap()
                .is_none(),
            "the consumed key's SET must not be rebuilt"
        );

        let upload = spawn_upload(&client);
        let (id, set) = sent(&transport, 1).await;
        let (_, fresh_first) = set_keys(&set);
        assert_eq!(fresh_first[0].id, 6, "a fresh SET mints new ids");
        assert_ne!(fresh_first[0].id, consumed);
        answer_iq(&client, &id, &result(&id)).await;
        let (id, _) = sent(&transport, 2).await;
        answer_iq(&client, &id, &result(&id)).await;
        upload.await.unwrap().unwrap();
    }

    /// The reverse ordering: a peer consumption that starts while the
    /// resumed SET is in flight is serialized after the SET publication,
    /// so the check and the send cannot straddle it.
    #[tokio::test]
    async fn consumption_during_resumed_set_waits_for_publication() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let (client, transport) = pq_client().await;
        let upload = spawn_upload(&client);
        let (id, set) = sent(&transport, 0).await;
        let (_, first) = set_keys(&set);
        answer_iq(&client, &id, &error(&id, 500)).await;
        assert!(upload.await.unwrap().is_err());

        let upload = spawn_upload(&client);
        let (id, resumed_set) = sent(&transport, 1).await;
        let (_, resumed_first) = set_keys(&resumed_set);
        assert_eq!(resumed_first[0].id, first[0].id);

        let entered = Arc::new(AtomicBool::new(false));
        let consumed_id = first[0].id;
        let consume = tokio::spawn({
            let client = client.clone();
            let entered = entered.clone();
            async move {
                let _guard = client.signal_cache.lock_kyber_receive().await;
                entered.store(true, Ordering::SeqCst);
                mark_kyber_consumed(&client, consumed_id).await;
            }
        });
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        assert!(
            !entered.load(Ordering::SeqCst),
            "consumption must wait while the resumed SET is unpublished"
        );

        answer_iq(&client, &id, &result(&id)).await;
        let (id, _) = sent(&transport, 2).await;
        answer_iq(&client, &id, &result(&id)).await;
        upload.await.unwrap().unwrap();
        consume.await.unwrap();
        assert!(entered.load(Ordering::SeqCst));
        assert!(client.signal_cache.kyber_prekey_consumed(first[0].id).await);
    }

    /// The retry peek runs under the per-address session lock: while an
    /// encrypt holds the PQ session checked out, the refresh waits instead
    /// of recording no previous session.
    #[tokio::test]
    async fn pq_retry_peek_waits_for_the_session_lock() {
        let (client, _, peer, address) = test_resend_client().await;
        let lock = client.session_lock_for(address.as_str()).await;
        let guard = lock.lock().await;
        let mut adapter = client.signal_adapter();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let classic = test_pq_bundle(&mut rng).without_kyber_pre_key();
        let kyber = KyberPreKeyNode {
            id: 9,
            public: crate::KyberPublicKey::from_vec(
                vec![7; wacore::libsignal::engine::kem::PUBLIC_KEY_SIZE],
            ),
            signature: crate::KyberPreKeySignature::from_bytes([0; 64]),
        };
        let refresh = client.refresh_pq_session_from_retry(
            &peer,
            Some(kyber),
            &classic,
            SessionInstallMode::Replace,
            &mut adapter,
            &mut rng,
        );
        futures::pin_mut!(refresh);
        assert!(futures::poll!(&mut refresh).is_pending());
        drop(guard);
        let outcome = refresh.await.unwrap();
        assert!(matches!(
            outcome,
            PqRetryRefresh::RetireAfterClassic { address: ref retired, .. } if *retired == address
        ));
    }

    /// A classic-receive identity replacement retires a PQ primary session
    /// still bound to the previous identity, and keeps one already
    /// established for the new identity.
    #[tokio::test]
    async fn stale_pq_primary_session_retires_only_for_the_previous_identity() {
        let (client, _) = pq_client().await;
        let peer = wacore_binary::Jid::lid("100000000000089");
        let pq_address = pq_eligible_address(&peer).unwrap();
        let ordinary = peer.to_protocol_address();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let mut adapter = client.signal_adapter();
        let previous_bundle = test_pq_bundle(&mut rng);
        let previous_identity = *previous_bundle.identity_key().unwrap();
        client
            .install_prekey_bundle_at(
                &peer,
                &pq_address,
                &previous_bundle,
                &mut adapter,
                &mut rng,
                SessionInstallMode::Replace,
            )
            .await
            .unwrap();
        let backend = client.persistence_manager.backend_ref();
        assert!(
            client
                .signal_cache
                .has_session(&pq_address, backend)
                .await
                .unwrap()
        );

        let current_bundle = test_pq_bundle(&mut rng);
        let current_identity = *current_bundle.identity_key().unwrap();
        client
            .retire_stale_pq_primary_session(&ordinary, &current_identity)
            .await;
        assert!(
            !client
                .signal_cache
                .has_session(&pq_address, backend)
                .await
                .unwrap(),
            "the previous identity's PQ session is retired"
        );

        client
            .install_prekey_bundle_at(
                &peer,
                &pq_address,
                &current_bundle,
                &mut adapter,
                &mut rng,
                SessionInstallMode::Replace,
            )
            .await
            .unwrap();
        client
            .retire_stale_pq_primary_session(&ordinary, &current_identity)
            .await;
        assert!(
            client
                .signal_cache
                .has_session(&pq_address, backend)
                .await
                .unwrap(),
            "the new identity's PQ session is preserved"
        );
        let _ = previous_identity;
    }

    #[tokio::test]
    async fn a_classic_refresh_schedules_the_kyber_set() {
        let (client, transport) = pq_client().await;
        let refresh = tokio::spawn({
            let client = client.clone();
            async move { client.refresh_pre_keys_with_count(1).await }
        });
        let (id, classic) = sent(&transport, 0).await;
        assert!(classic.get_optional_child("list").is_some());
        answer_iq(&client, &id, &result(&id)).await;
        refresh.await.unwrap().unwrap();

        let (id, pq) = sent(&transport, 1).await;
        assert!(pq.get_optional_child("pq_last_resort_key").is_some());
        answer_iq(&client, &id, &error(&id, 500)).await;
    }

    #[tokio::test]
    async fn pq_recovery_runs_when_retry_count_confirms_a_classic_set() {
        let (client, transport) = pq_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        client
            .persistence_manager
            .backend_ref()
            .set_pq_migrated(true)
            .await
            .unwrap();
        let ensure = tokio::spawn({
            let client = client.clone();
            async move { client.ensure_pre_keys().await }
        });
        let count = |id: &str, value: &str| {
            NodeBuilder::new("iq")
                .attr("type", "result")
                .attr("id", id)
                .attr("from", "s.whatsapp.net")
                .children([NodeBuilder::new("count").attr("value", value).build()])
                .build()
        };
        let (id, get) = sent(&transport, 0).await;
        assert!(get.get_optional_child("count").is_some());
        answer_iq(&client, &id, &count(&id, "0")).await;

        let (id, classic) = sent(&transport, 1).await;
        assert!(classic.get_optional_child("list").is_some());
        answer_iq(&client, &id, &error(&id, 500)).await;

        let (id, get) = sent(&transport, 2).await;
        assert!(get.get_optional_child("count").is_some());
        answer_iq(&client, &id, &count(&id, "1000")).await;
        ensure.await.unwrap().unwrap();

        let (id, pq) = sent(&transport, 3).await;
        assert!(pq.get_optional_child("pq_last_resort_key").is_some());
        answer_iq(&client, &id, &error(&id, 500)).await;
    }

    #[tokio::test]
    async fn a_classic_prekey_set_clears_the_pq_migration() {
        let (client, _transport) = pq_client().await;
        let backend = client.persistence_manager.backend();
        backend.set_pq_migrated(true).await.unwrap();
        client.reset_pq_migration().await.unwrap();
        assert!(!backend.load_pq_migrated().await.unwrap());
    }

    #[test]
    fn pq_destination_allows_checks_bot_before_lid_normalization() {
        let bot_pn = wacore_binary::Jid::pn("13135550000");
        let lid = wacore_binary::Jid::lid("100000000000089");
        assert!(
            !pq_destination_allows(&bot_pn, &lid),
            "a legacy PN bot stays excluded after LID normalization"
        );
        assert!(pq_destination_allows(&lid, &lid));
        assert!(pq_destination_allows(
            &wacore_binary::Jid::pn("15551234567"),
            &lid
        ));
        assert!(!pq_destination_allows(&lid, &bot_pn));
    }

    #[test]
    fn gates_need_keys_upload_for_one_to_one() {
        assert!(!PqGates::from_props(false, true, 10, 200).one_to_one);
        assert!(PqGates::from_props(true, true, 10, 200).one_to_one);
        assert!(!PqGates::from_props(true, false, 10, 200).one_to_one);
    }

    #[test]
    fn gate_sizes_fall_back_and_stay_inside_the_id_space() {
        let gates = PqGates::from_props(true, false, 0, -5);
        assert_eq!((gates.batch, gates.max_keys), (10, 200));
        let gates = PqGates::from_props(true, false, i64::MAX, i64::MAX);
        assert_eq!(gates.batch, MAX_PQ_BATCH_UPLOAD_SIZE);
        assert_eq!(gates.max_keys, MAX_PQ_MAX_KEYS_ON_SERVER);
        let gates = PqGates::from_props(true, false, 3, 7);
        assert_eq!((gates.batch, gates.max_keys), (3, 7));
        let gates = PqGates::from_props(true, true, 10, 4);
        assert_eq!((gates.batch, gates.max_keys), (4, 4));
    }

    #[test]
    fn ids_wrap_below_the_limit() {
        assert_eq!(kyber_id_at(5, 3), 8);
        assert_eq!(kyber_id_at(KYBER_PRE_KEY_ID_LIMIT - 1, 1), 0);
        assert_eq!(kyber_id_at(KYBER_PRE_KEY_ID_LIMIT - 1, 3), 2);
    }

    #[test]
    fn only_request_errors_reject_an_upload() {
        assert!(is_request_error(400));
        assert!(is_request_error(406));
        assert!(!is_request_error(500));
        assert!(!is_request_error(503));
        assert!(!upload_rejected(&IqError::Timeout));
        assert!(!upload_rejected(&IqError::NotConnected));
    }
}
