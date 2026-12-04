//! Post-quantum (PQXDH) pairwise Signal sessions: the gates, and the signed
//! Kyber prekeys this device uploads so peers can start PQXDH sessions.
//!
//! Mirrors WhatsApp Web's `WAWebPQGatingUtils`, `WAWebUploadPQPrekeysJob`,
//! `WAPQUploadPreKeysProtocol` and the PQ branch of `WAWebHandlePreKeyLow`.

use crate::client::Client;
use crate::request::IqError;
use wacore::iq::abprops::web as abprops;
use wacore::iq::prekeys::{KyberPreKeyNode, PqPreKeyAddSpec, PqPreKeySetSpec};
use wacore::libsignal::protocol::{
    IdentityKeyPair, KYBER_PRE_KEY_ID_LIMIT, KyberPreKeyRecord, ProtocolAddress,
    SignalProtocolError, Timestamp,
};
use wacore::store::error::StoreError;
use wacore::store::traits::KyberPreKeyRow;
use wacore::types::jid::JidExt as _;
use wacore_binary::JidExt as _;

/// Whether this client takes part in post-quantum (PQXDH) 1:1 sessions.
///
/// Incoming PQXDH messages are decrypted whenever the Kyber key they name is
/// stored, whatever the policy, so a peer that used one of our keys can
/// always reach us.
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

impl PqGates {
    fn from_props(keys_upload: bool, one_to_one: bool, batch: i64, max_keys: i64) -> Self {
        // A non-positive prop falls back to the default; an oversized one is
        // capped by the ID space. A SET reserves max+1 IDs, so max leaves
        // room for the last-resort key.
        fn clamp(value: i64, default: u32, limit: u32) -> u32 {
            if value <= 0 {
                return default;
            }
            u32::try_from(value).map_or(limit, |value| value.min(limit))
        }
        Self {
            keys_upload,
            one_to_one: keys_upload && one_to_one,
            batch: clamp(
                batch,
                DEFAULT_PQ_BATCH_UPLOAD_SIZE,
                KYBER_PRE_KEY_ID_LIMIT - 1,
            ),
            max_keys: clamp(
                max_keys,
                DEFAULT_PQ_MAX_KEYS_ON_SERVER,
                KYBER_PRE_KEY_ID_LIMIT - 2,
            ),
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

/// Per-client PQXDH state, kept small because `Client` size is pinned.
#[derive(Default)]
pub(crate) struct PqClientState {
    /// Serializes Kyber prekey uploads and holds a SET whose outcome was
    /// unknown, to be sent again unchanged.
    upload: async_lock::Mutex<Option<Box<PendingPqSet>>>,
    /// [`PqSignalPolicy::FollowServer`] when set.
    follow_server: std::sync::atomic::AtomicBool,
}

/// The content of one PQ SET. After a SET whose outcome is unknown the same
/// keys are sent again, as `WAPQUploadPreKeysProtocol` retries the same
/// request, so repeated timeouts do not pile up private keys.
#[derive(Clone)]
pub(crate) struct PendingPqSet {
    start: u32,
    max_keys: u32,
    batch: u32,
    last_resort: KyberPreKeyRecord,
    first: Vec<KyberPreKeyRecord>,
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
        last_resort: record.is_last_resort(),
        uploaded: false,
        created_at_ms: i64::try_from(record.timestamp().epoch_millis()).unwrap_or(i64::MAX),
    }
}

fn kyber_ids(records: &[KyberPreKeyRecord]) -> Vec<u32> {
    records.iter().map(|record| record.id().into()).collect()
}

fn kyber_nodes(records: &[KyberPreKeyRecord]) -> Vec<KyberPreKeyNode> {
    records.iter().map(KyberPreKeyNode::from_record).collect()
}

impl Client {
    /// Choose whether this client takes part in PQXDH sessions; see
    /// [`PqSignalPolicy`]. Applies from the next upload or send.
    pub fn set_pq_signal_policy(&self, policy: PqSignalPolicy) {
        self.pq.follow_server.store(
            policy == PqSignalPolicy::FollowServer,
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// Returns the configured [`PqSignalPolicy`].
    pub fn pq_signal_policy(&self) -> PqSignalPolicy {
        if self
            .pq
            .follow_server
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            PqSignalPolicy::FollowServer
        } else {
            PqSignalPolicy::Disabled
        }
    }

    /// The gates in effect. A backend without Kyber storage stays classic.
    pub(crate) async fn pq_gates(&self) -> PqGates {
        if self.pq_signal_policy() != PqSignalPolicy::FollowServer
            || !self
                .persistence_manager
                .backend_ref()
                .supports_kyber_prekeys()
        {
            return PqGates::default();
        }
        let props = self.ab_props();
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
    pub(crate) async fn upload_pq_pre_keys(&self) -> Result<(), PqPreKeyError> {
        let gates = self.pq_gates().await;
        if !gates.keys_upload {
            return Ok(());
        }
        let mut pending = self.pq.upload.lock().await;
        let backend = self.persistence_manager.backend();
        if backend.load_pq_migrated().await? {
            return Ok(());
        }
        let (set, resent) = match pending.take() {
            Some(set) if self.pq_set_reusable(&set, gates).await? => (*set, true),
            _ => (self.prepare_pq_set(gates).await?, false),
        };
        let spec = PqPreKeySetSpec {
            last_resort: KyberPreKeyNode::from_record(&set.last_resort),
            keys: kyber_nodes(&set.first),
        };
        let mut sent = kyber_ids(&set.first);
        sent.push(set.last_resort.id().into());
        if let Err(error) = self.execute(spec).await {
            if !upload_rejected(&error) {
                *pending = Some(Box::new(set));
            } else if !resent {
                // A resent set may have been stored on the attempt whose
                // outcome was unknown, so only a fresh rejected set is
                // deleted.
                if let Err(error) = backend.remove_kyber_prekeys(&sent).await {
                    log::warn!("Failed to remove rejected Kyber prekeys: {error}");
                }
            }
            return Err(error.into());
        }
        // Marked before the migration flag: if marking fails the flag stays
        // off and the next call uploads again, instead of a migrated device
        // whose last-resort key a retry receipt cannot find.
        backend.mark_kyber_prekeys_uploaded(&sent).await?;
        backend.set_pq_migrated(true).await?;

        let mut uploaded = set.first.len() as u32;
        let mut offset = uploaded;
        while offset < set.max_keys {
            let count = set.batch.min(set.max_keys - offset);
            match self.add_pq_pre_keys(set.start, offset, count).await {
                Ok(added) => uploaded += added,
                Err(error) => {
                    log::warn!(
                        "Kyber prekey upload incomplete, {uploaded}/{} keys uploaded: {error}",
                        set.max_keys
                    );
                    return Ok(());
                }
            }
            offset += set.batch;
        }
        log::info!("Uploaded {uploaded} Kyber prekeys and a last-resort key");
        Ok(())
    }

    /// Answer a `<pq_count>` low-key notification with one more batch, as
    /// `WAWebHandlePreKeyLow` does once the device is PQ-migrated.
    pub(crate) async fn replenish_pq_pre_keys(&self) -> Result<(), PqPreKeyError> {
        let gates = self.pq_gates().await;
        if !gates.keys_upload {
            return Ok(());
        }
        let _guard = self.pq.upload.lock().await;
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
        let row = match backend.load_latest_kyber_last_resort().await {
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

    /// A pending set is resent only when the gates are unchanged and every
    /// key is still stored, unchanged and not yet uploaded.
    async fn pq_set_reusable(
        &self,
        set: &PendingPqSet,
        gates: PqGates,
    ) -> Result<bool, StoreError> {
        if set.max_keys != gates.max_keys || set.batch != gates.batch {
            return Ok(false);
        }
        let backend = self.persistence_manager.backend_ref();
        for record in std::iter::once(&set.last_resort).chain(&set.first) {
            let row = backend.load_kyber_prekey(record.id().into()).await?;
            let same = row.is_some_and(|row| {
                !row.uploaded
                    && KyberPreKeyRecord::deserialize(&row.record)
                        .is_ok_and(|stored| stored == *record)
            });
            if !same {
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn prepare_pq_set(&self, gates: PqGates) -> Result<PendingPqSet, PqPreKeyError> {
        let backend = self.persistence_manager.backend();
        let start = backend.reserve_kyber_prekey_ids(gates.max_keys + 1).await?;
        let last_resort = self.generate_kyber_pre_key(kyber_id_at(start, gates.max_keys), true)?;
        let first = self.generate_kyber_pre_keys(start, 0, gates.batch.min(gates.max_keys))?;
        let rows: Vec<_> = std::iter::once(&last_resort)
            .chain(&first)
            .map(kyber_row)
            .collect();
        backend.store_kyber_prekeys(&rows).await?;
        Ok(PendingPqSet {
            start,
            max_keys: gates.max_keys,
            batch: gates.batch,
            last_resort,
            first,
        })
    }

    async fn add_pq_pre_keys(
        &self,
        start: u32,
        offset: u32,
        count: u32,
    ) -> Result<u32, PqPreKeyError> {
        let keys = self.generate_kyber_pre_keys(start, offset, count)?;
        let backend = self.persistence_manager.backend();
        let rows: Vec<_> = keys.iter().map(kyber_row).collect();
        backend.store_kyber_prekeys(&rows).await?;
        let ids = kyber_ids(&keys);
        if let Err(error) = self
            .execute(PqPreKeyAddSpec {
                keys: kyber_nodes(&keys),
            })
            .await
        {
            if upload_rejected(&error)
                && let Err(error) = backend.remove_kyber_prekeys(&ids).await
            {
                log::warn!("Failed to remove rejected Kyber prekeys: {error}");
            }
            return Err(error.into());
        }
        backend.mark_kyber_prekeys_uploaded(&ids).await?;
        Ok(keys.len() as u32)
    }

    fn generate_kyber_pre_keys(
        &self,
        start: u32,
        offset: u32,
        count: u32,
    ) -> Result<Vec<KyberPreKeyRecord>, SignalProtocolError> {
        (0..count)
            .map(|i| self.generate_kyber_pre_key(kyber_id_at(start, offset + i), false))
            .collect()
    }

    fn generate_kyber_pre_key(
        &self,
        id: u32,
        last_resort: bool,
    ) -> Result<KyberPreKeyRecord, SignalProtocolError> {
        let identity: IdentityKeyPair = self
            .persistence_manager
            .get_device_snapshot()
            .identity_key
            .clone()
            .into();
        let now = u64::try_from(wacore::time::now_millis()).unwrap_or_default();
        KyberPreKeyRecord::generate(
            id.into(),
            &identity,
            Timestamp::from_epoch_millis(now),
            last_resort,
            &mut rand::make_rng::<rand::rngs::StdRng>(),
        )
    }
}

use wacore::types::jid::pq_send_address as pq_eligible_address;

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
    /// Kyber key. The classic session was already rebuilt from the same
    /// bundle without its Kyber key. A failure leaves the classic session in
    /// use, as WhatsApp Web only logs it.
    pub(crate) async fn refresh_pq_session_from_retry(
        &self,
        requester: &wacore_binary::Jid,
        kyber: Option<KyberPreKeyNode>,
        classic: &wacore::libsignal::protocol::PreKeyBundle,
        adapter: &mut crate::store::signal_adapter::SignalProtocolStoreAdapter,
        rng: &mut rand::rngs::StdRng,
    ) {
        if !self.pq_gates().await.one_to_one {
            return;
        }
        let Some(address) = pq_eligible_address(requester) else {
            return;
        };
        {
            let session_mutex = self.session_lock_for(address.as_str()).await;
            let _session_guard = session_mutex.lock().await;
            self.signal_cache.delete_session(&address).await;
        }
        let Some(kyber) = kyber else {
            return;
        };
        let bundle = match classic.clone().with_kyber_pre_key(
            kyber.id.into(),
            kyber.public,
            &kyber.signature,
        ) {
            Ok(bundle) => bundle,
            Err(error) => {
                log::warn!("Retry bundle Kyber key is unusable: {error}");
                return;
            }
        };
        match self
            .install_prekey_bundle_at(requester, &address, &bundle, adapter, rng)
            .await
        {
            Ok(_) => log::debug!(
                "Built a PQXDH session for {} from a retry bundle",
                requester.observe()
            ),
            Err(error) => log::warn!(
                "Failed to build a PQXDH session for {} from a retry bundle: {error}",
                requester.observe()
            ),
        }
    }

    /// Create PQ sessions for the devices of a 1:1 fan-out that have no
    /// session yet, as the PQ branch of `WAWebManageE2ESessionsJob` does: a
    /// device with a classic or PQ session is satisfied; the rest are
    /// fetched with `pqsupport`, and a bundle with a Kyber key builds a PQ
    /// session, one without it a classic session. Returns the devices left
    /// for the classic ensure, which also covers any device this pass could
    /// not settle, so a PQ failure falls back to a classic session.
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
        let mut fetch = Vec::new();
        for device in devices {
            let Some(pq_address) = pq_eligible_address(device) else {
                classic.push(device.clone());
                continue;
            };
            let has_pq = self.signal_cache.has_session(&pq_address, &*backend).await;
            let has_classic = self
                .signal_cache
                .has_session(&device.to_protocol_address(), &*backend)
                .await;
            match (has_pq, has_classic) {
                (Ok(true), _) => {}
                (Ok(false), Ok(false)) => fetch.push(device.clone()),
                _ => classic.push(device.clone()),
            }
        }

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
                        )
                        .await
                        .map(drop),
                    _ => self
                        .install_prekey_bundle_cached(device, bundle, &mut adapter, &mut rng)
                        .await
                        .map(drop),
                };
                if let Err(error) = installed {
                    log::warn!(
                        "Failed to build a session for {} from a PQ fetch: {error}",
                        device.observe()
                    );
                    classic.push(device.clone());
                }
            }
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
                false,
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
        assert_eq!(
            list_keys(&add).iter().map(|key| key.id).collect::<Vec<_>>(),
            [3, 4]
        );
        answer_iq(&client, &id, &result(&id)).await;
        upload.await.unwrap().unwrap();

        assert!(backend.load_pq_migrated().await.unwrap());
        for id in 1..=5 {
            let row = backend.load_kyber_prekey(id).await.unwrap().unwrap();
            assert!(row.uploaded, "key {id} is marked uploaded");
            assert_eq!(row.last_resort, id == 5);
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
            assert!(!row.uploaded);
        }
        assert!(!backend.load_pq_migrated().await.unwrap());

        let upload = spawn_upload(&client);
        let (id, set) = sent(&transport, 1).await;
        assert_eq!(set_keys(&set), first_attempt, "the same SET is sent again");
        answer_iq(&client, &id, &result(&id)).await;
        let (id, _) = sent(&transport, 2).await;
        // An ADD failure leaves the device migrated with fewer one-time keys.
        answer_iq(&client, &id, &error(&id, 500)).await;
        upload.await.unwrap().unwrap();
        assert!(backend.load_pq_migrated().await.unwrap());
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

    #[tokio::test]
    async fn a_classic_prekey_set_clears_the_pq_migration() {
        let (client, _transport) = pq_client().await;
        let backend = client.persistence_manager.backend();
        backend.set_pq_migrated(true).await.unwrap();
        client.reset_pq_migration().await.unwrap();
        assert!(!backend.load_pq_migrated().await.unwrap());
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
        assert_eq!(gates.batch, KYBER_PRE_KEY_ID_LIMIT - 1);
        assert_eq!(gates.max_keys, KYBER_PRE_KEY_ID_LIMIT - 2);
        let gates = PqGates::from_props(true, false, 3, 7);
        assert_eq!((gates.batch, gates.max_keys), (3, 7));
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
