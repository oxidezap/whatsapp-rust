//! Outgoing message pipeline.
//!
//! Cost model, clock reads: one per send operation, sampled as `SendInstant`
//! and carried to every stamp. A new timestamp here should take that instant
//! rather than read again, or the path silently accumulates reads the way it
//! had accumulated four.
use wacore::types::byte_roles::IdentityKeyBytes;

use crate::client::Client;
use crate::types::message::EditAttribute;
use log::debug;
use wacore::libsignal::protocol::SignalProtocolError;
use wacore::send::{RecipientFanout, StanzaType};
use wacore::types::jid::JidExt;
use wacore::types::message::AddressingMode;
#[cfg(test)]
use wacore_binary::DeviceKey;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::diagnostics::ObservedId;
use wacore_binary::jid::ObservedJid;
use wacore_binary::{Jid, JidExt as _, Server};
use wacore_binary::{Node, NodeContent};
use waproto::whatsapp as wa;

use crate::client::ClientError;
use crate::features::GroupError;
use crate::request::IqError;
use thiserror::Error;

mod actions;
mod lid_adoption;
mod requests;
pub use requests::{EditRequest, SendRequest};
pub(crate) mod group_repair;
mod tctoken_lifecycle;
mod tctoken_storage;
pub(crate) use tctoken_lifecycle::is_own_identity;

/// Error returned by the message send path ([`Client::send_message`],
/// [`Client::send_text`], [`Client::forward_message`], reactions, edits,
/// revokes, pins, polls, events, comments, status) and the bot
/// [`crate::bot::MessageContext`] helpers.
///
/// Audience-write capacity was full when a group send was admitted,
/// so nothing was sent. Retry the send once capacity frees.
#[derive(Debug, Error)]
#[error("audience evidence capacity unavailable; retry the send")]
pub struct AudienceCapacityUnavailable;

/// Every failure a send can return, named by the capacity that failed.
///
/// There is no catch-all variant. Each wrapping variant keeps its cause in
/// `source()`, so [`crate::ErrorChainExt`] answers the same questions it
/// answered through the old boxed catch-all.
#[derive(Error)]
pub enum SendError {
    /// Invalid or incomplete target addressing, rejected before sending.
    #[error("{0}")]
    MessageRef(#[from] crate::MessageRefError),
    /// Malformed raw message-secret material, rejected before encryption.
    #[error("{0}")]
    InvalidSecret(#[from] crate::InvalidMessageSecret),
    /// Connection/transport/IQ failure (embeds the shared base error).
    // No `#[from]`: the manual `From<ClientError>` impl flattens a bare `?` so
    // `NotLoggedIn`/`Iq` stay matchable instead of nesting under `Client(..)`.
    #[error("{0}")]
    Client(#[source] ClientError),
    /// The client has no PN/LID identity yet (not paired / mid LID migration).
    #[error("client is not logged in")]
    NotLoggedIn,
    /// An IQ issued as part of the send (e.g. a group-info query) failed.
    #[error("IQ request failed: {0}")]
    Iq(#[from] IqError),
    /// The request itself was refused.
    /// The payload names the refused field, chat, recipient or material, so
    /// a caller can fix the input instead of parsing the message.
    #[error("invalid send request: {0}")]
    InvalidRequest(#[from] crate::error::InvalidSendRequest),
    /// No requested status recipient resolved to an address.
    #[error("{0}")]
    StatusRecipients(#[from] wacore::send::StatusRecipientsError),
    #[error("{0}")]
    SenderKeyCache(
        #[source] wacore::error::BoxedErrorSource<wacore::store::signal_cache::SenderKeyCacheError>,
    ),
    #[error("{0}")]
    Store(#[source] wacore::error::BoxedErrorSource<wacore::store::error::StoreError>),
    /// A DM could not be encrypted for a single device of the recipient, so
    /// nothing was sent. Distinct from a transport failure: the connection is
    /// fine and the message id was never on the wire, so the useful retry is
    /// one that resolves the device list again
    /// ([`crate::cache::Freshness::Refresh`]) rather than an immediate resend.
    #[error("{0}")]
    NoRecipientDevice(#[source] wacore::send::NoRecipientDeviceError),
    /// The server rejected a primary device (device 0) while the send was
    /// establishing its sessions, so nothing was built or sent. The device
    /// lists it names have been refreshed by the time this returns, so an
    /// immediate retry resolves them again rather than repeating the question.
    #[error("{0}")]
    PrimaryDeviceRejected(#[source] wacore::send::PrimaryDeviceRejected),
    /// Audience-write capacity was full before this group send was
    /// attempted, so nothing was sent. Retry once capacity frees.
    #[error("{0}")]
    AudienceCapacity(#[from] AudienceCapacityUnavailable),
    /// A group or status send was refused because the required sender-key
    /// distribution could not reach every primary device, so nothing was
    /// sent. The attached error names the stale users behind any 406 in its
    /// chain. On the client send paths, those users are invalidated before
    /// this error returns, so a retry resolves their device lists again.
    /// The same primary can stay unreachable and fail the retry the same
    /// way. A 406 here is a recipient device with no server prekey. It is not
    /// the server rate limiting this sender, which arrives as a different
    /// error.
    #[error("{0}")]
    RequiredSenderKeyDistribution(
        #[source] wacore::error::BoxedErrorSource<wacore::send::RequiredSenderKeyDistributionError>,
    ),
    /// A PN recipient with no known LID and no existing PN session. The LID
    /// lookup was answered with no mapping, so establishing a new session
    /// would need a prekey fetch in the PN namespace, which the server
    /// refuses. Nothing was sent and no prekey IQ was issued.
    #[error("no LID known for recipient {0} and no existing PN session")]
    RecipientNoLid(Jid),
    #[error("{0}")]
    Reaction(#[from] wacore::reaction::ReactionError),
    #[error("{0}")]
    Addon(#[from] wacore::secret_enc_addon::AddonError),
    #[error("{0}")]
    SignalMaintenance(#[from] crate::client::SignalMaintenanceError),
    /// Send preparation inside the client failed: proven-peer WASA root
    /// state, group-direct audience shape, or the group distribution lock.
    #[error("{0}")]
    Preparation(#[source] wacore::error::BoxedErrorSource<SendInternalError>),
    /// Building a direct-message stanza failed past recipient resolution.
    #[error("{0}")]
    DirectStanza(#[source] wacore::error::BoxedErrorSource<wacore::send::DmStanzaError>),
    /// Building a group stanza failed past required sender-key distribution.
    #[error("{0}")]
    GroupStanza(#[source] wacore::error::BoxedErrorSource<wacore::send::GroupStanzaError>),
    /// Building a peer (own-device) stanza failed.
    #[error("{0}")]
    PeerStanza(#[source] wacore::error::BoxedErrorSource<wacore::send::PeerStanzaError>),
    /// Establishing a Signal session for the send failed.
    #[error("{0}")]
    SessionSetup(#[source] wacore::error::BoxedErrorSource<wacore::send::SessionSetupError>),
    /// A Signal primitive failed while encrypting or distributing keys.
    #[error("{0}")]
    Signal(#[source] wacore::error::BoxedErrorSource<SignalProtocolError>),
    /// The sending device identity could not be proven for this stanza.
    #[error("{0}")]
    DeviceIdentity(#[source] wacore::send::DeviceIdentityError),
    /// Preparing a pairwise retransmission failed.
    #[error("{0}")]
    PairwiseRetry(#[source] wacore::error::BoxedErrorSource<wacore::send::PairwiseRetryError>),
    /// Stored message bytes could not be decoded for the send.
    #[error("{0}")]
    Decode(#[source] wacore::error::BoxedErrorSource<waproto::protobuf::DecodeError>),
    /// A bot-message helper failed while preparing the send.
    #[error("{0}")]
    BotMessage(#[source] wacore::error::BoxedErrorSource<wacore::bot_message::BotMessageError>),
    /// Resolving recipient devices failed outside the IQ layer.
    #[error("{0}")]
    DeviceSync(#[source] wacore::error::BoxedErrorSource<crate::usync::DeviceSyncError>),
    /// Resetting sender-key state failed outside the store layer.
    #[error("{0}")]
    SenderKeyReset(#[source] wacore::error::BoxedErrorSource<crate::client::SenderKeyResetError>),
    /// Preparing a retransmission failed its history or authorization checks.
    #[error("{0}")]
    RetryPreparation(#[source] wacore::error::BoxedErrorSource<crate::retry::RetryPrepareError>),
    /// A group query issued for the send failed outside the IQ layer.
    #[error("{0}")]
    GroupQuery(#[source] wacore::error::BoxedErrorSource<GroupError>),
    /// Ensuring Signal sessions for the send failed outside the prekey IQ
    /// and primary-rejection layers, which have their own variants above.
    #[error("{0}")]
    SessionEnsure(#[source] wacore::error::BoxedErrorSource<crate::client::SessionEnsureError>),
}

impl std::fmt::Debug for SendError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

#[derive(Error)]
#[non_exhaustive]
pub enum SendInternalError {
    #[error("proven peer identity is missing")]
    ProvenPeerIdentityMissing,
    #[error("recipient identity changed while preparing the direct message")]
    DmRecipientIdentityConflict,
    #[error("proven peer session is missing")]
    ProvenPeerSessionMissing,
    #[error("proven peer session has no current state")]
    ProvenPeerSessionMissingState,
    #[error("proven peer session has an invalid remote identity")]
    ProvenPeerSessionInvalidIdentity,
    #[error("proven peer session has no remote identity")]
    ProvenPeerSessionMissingRemoteIdentity,
    #[error("peer identity changed after proof validation")]
    PeerIdentityChangedAfterProof,
    #[error("LID not set, cannot send to group")]
    MissingOwnLidForGroup,
    #[error("restricted chat prevents linked devices from sending to this group")]
    RestrictedChat,
    #[error("connection changed while preparing group message")]
    ConnectionChangedDuringGroupPrepare,
    #[error("group membership changed before sender key distribution")]
    GroupMembershipChanged,
    #[error("group-direct audience must contain user JIDs")]
    InvalidGroupDirectAudience,
    #[error("group-direct recipient is no longer a group member")]
    GroupDirectRecipientNotMember,
    #[error("group-direct audience became empty")]
    EmptyGroupDirectAudience,
    #[error("group-direct message lost its participant fanout")]
    MissingGroupDirectFanout,
    #[error("group history device resolution omitted a requested identity")]
    HistoryDeviceResolutionIncomplete,
    #[error("group repair could not encrypt for any missed device")]
    GroupRepairNoEncryptedDevices,
    #[error("timed out waiting for group distribution lock")]
    GroupDistributionLockTimeout,
    #[error("missing active WASA root secret for {0}")]
    MissingWasaRootSecret(String),
    #[error("missing active WASA root secret for {0}: no root state has been synced")]
    WasaRootNotSynced(String),
    #[error("WASA root secret {root_id} not found in storage for {bot}")]
    WasaRootSecretNotFound { root_id: String, bot: String },
    #[cfg(test)]
    #[error("injected app-state key-share preparation failure")]
    AppStateKeySharePrepareFailed,
}

impl std::fmt::Debug for SendInternalError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl From<SendInternalError> for SendError {
    fn from(error: SendInternalError) -> Self {
        Self::Preparation(wacore::error::BoxedErrorSource::new(error))
    }
}

impl From<ClientError> for SendError {
    fn from(err: ClientError) -> Self {
        match err {
            ClientError::NotLoggedIn => SendError::NotLoggedIn,
            ClientError::Iq(iq) => SendError::Iq(iq),
            client => SendError::Client(client),
        }
    }
}

impl From<wacore::send::DmStanzaError> for SendError {
    fn from(error: wacore::send::DmStanzaError) -> Self {
        match error {
            wacore::send::DmStanzaError::NoRecipient(error) => Self::NoRecipientDevice(error),
            other => Self::DirectStanza(wacore::error::BoxedErrorSource::new(other)),
        }
    }
}

impl From<wacore::store::signal_cache::SenderKeyCacheError> for SendError {
    fn from(error: wacore::store::signal_cache::SenderKeyCacheError) -> Self {
        Self::SenderKeyCache(wacore::error::BoxedErrorSource::new(error))
    }
}

impl From<wacore::store::error::StoreError> for SendError {
    fn from(error: wacore::store::error::StoreError) -> Self {
        Self::Store(wacore::error::BoxedErrorSource::new(error))
    }
}

impl From<wacore::send::GroupStanzaError> for SendError {
    fn from(error: wacore::send::GroupStanzaError) -> Self {
        match error {
            wacore::send::GroupStanzaError::RequiredDistribution(failure) => {
                Self::RequiredSenderKeyDistribution(failure)
            }
            other => Self::GroupStanza(wacore::error::BoxedErrorSource::new(other)),
        }
    }
}

impl From<SignalProtocolError> for SendError {
    fn from(error: SignalProtocolError) -> Self {
        Self::Signal(wacore::error::BoxedErrorSource::new(error))
    }
}

impl From<wacore::send::PeerStanzaError> for SendError {
    fn from(error: wacore::send::PeerStanzaError) -> Self {
        Self::PeerStanza(wacore::error::BoxedErrorSource::new(error))
    }
}

impl From<wacore::send::SessionSetupError> for SendError {
    fn from(error: wacore::send::SessionSetupError) -> Self {
        Self::SessionSetup(wacore::error::BoxedErrorSource::new(error))
    }
}

impl From<wacore::send::DeviceIdentityError> for SendError {
    fn from(error: wacore::send::DeviceIdentityError) -> Self {
        Self::DeviceIdentity(error)
    }
}

impl From<wacore::socket::EncryptSendError> for SendError {
    fn from(error: wacore::socket::EncryptSendError) -> Self {
        Self::Client(ClientError::EncryptSend(error))
    }
}

impl From<wacore::send::PairwiseRetryError> for SendError {
    fn from(error: wacore::send::PairwiseRetryError) -> Self {
        Self::PairwiseRetry(wacore::error::BoxedErrorSource::new(error))
    }
}

impl From<waproto::protobuf::DecodeError> for SendError {
    fn from(error: waproto::protobuf::DecodeError) -> Self {
        Self::Decode(wacore::error::BoxedErrorSource::new(error))
    }
}

impl From<crate::client::SessionEnsureError> for SendError {
    fn from(error: crate::client::SessionEnsureError) -> Self {
        match error {
            crate::client::SessionEnsureError::PrimaryRejected(rejected) => {
                Self::PrimaryDeviceRejected(rejected)
            }
            crate::client::SessionEnsureError::PreKeyFetch(
                crate::prekeys::PreKeyFetchError::Iq(iq),
            ) => Self::Iq(iq),
            other => Self::SessionEnsure(wacore::error::BoxedErrorSource::new(other)),
        }
    }
}

impl From<wacore::bot_message::BotMessageError> for SendError {
    fn from(error: wacore::bot_message::BotMessageError) -> Self {
        Self::BotMessage(wacore::error::BoxedErrorSource::new(error))
    }
}

impl From<crate::usync::DeviceSyncError> for SendError {
    fn from(error: crate::usync::DeviceSyncError) -> Self {
        match error.into_iq() {
            Ok(iq) => Self::Iq(iq),
            Err(other) => Self::DeviceSync(wacore::error::BoxedErrorSource::new(other)),
        }
    }
}

impl From<crate::client::SenderKeyResetError> for SendError {
    fn from(error: crate::client::SenderKeyResetError) -> Self {
        match error {
            crate::client::SenderKeyResetError::Store(store) => {
                Self::Store(wacore::error::BoxedErrorSource::new(store))
            }
            other => Self::SenderKeyReset(wacore::error::BoxedErrorSource::new(other)),
        }
    }
}

impl From<crate::retry::RetryPrepareError> for SendError {
    fn from(error: crate::retry::RetryPrepareError) -> Self {
        Self::RetryPreparation(wacore::error::BoxedErrorSource::new(error))
    }
}

impl From<GroupError> for SendError {
    fn from(err: GroupError) -> Self {
        match err {
            GroupError::Iq(iq) => SendError::Iq(iq),
            // Preserve domain errors without a dedicated send variant as typed
            // sources rather than flattening their Display text.
            group => SendError::GroupQuery(wacore::error::BoxedErrorSource::new(group)),
        }
    }
}

pub(crate) struct HistoryDeadlineObserver {
    pub(crate) runtime: std::sync::Arc<dyn wacore::runtime::Runtime>,
    pub(crate) deadline: u64,
    pub(crate) inner: Option<Box<crate::send_observer::InternalSendObserver>>,
}

impl wacore::socket::noise_socket::SendObserver for HistoryDeadlineObserver {
    fn should_discard(&self) -> bool {
        self.runtime.wall_time_secs_u64() > self.deadline
            || self
                .inner
                .as_ref()
                .is_some_and(|observer| observer.should_discard())
    }

    fn flush_after(&self) -> bool {
        self.inner
            .as_ref()
            .is_some_and(|observer| observer.flush_after())
    }

    fn queued(&self) {
        // The deadline wrapper is transparent: an inner observer that marks
        // the frame at enqueue time must still see the enqueue, or wrapping
        // it would silently change its settlement timing.
        if let Some(observer) = &self.inner {
            observer.queued();
        }
    }

    fn sending(&self) {
        if let Some(observer) = &self.inner {
            observer.sending();
        }
    }

    fn sent(&self) {
        if let Some(observer) = &self.inner {
            observer.sent();
        }
    }
}

fn require_history_device_coverage(requested: &[Jid], devices: &[Jid]) -> Result<(), SendError> {
    if requested.iter().any(|user| {
        !devices.iter().any(|device| {
            !device.is_hosted() && crate::features::same_participant_jid(device, user)
        })
    }) {
        return Err(SendInternalError::HistoryDeviceResolutionIncomplete.into());
    }
    Ok(())
}

#[inline(never)]
pub(crate) fn includes_sender(participants: &[Jid], sender: &Jid) -> bool {
    participants
        .iter()
        .any(|participant| participant.is_same_user_as(sender))
}

/// Returns a `GroupRoutingInfo` whose participant list is guaranteed to contain our own
/// sending JID, without deep-cloning the shared (cached) metadata in the common
/// case where the server's participant list already includes us.
fn ensure_self_in_group(
    info: std::sync::Arc<wacore::client::context::GroupRoutingInfo>,
    own_sending_jid: &Jid,
) -> std::sync::Arc<wacore::client::context::GroupRoutingInfo> {
    if includes_sender(&info.participants, own_sending_jid) {
        info
    } else {
        let mut owned = (*info).clone();
        owned.participants.push(own_sending_jid.to_non_ad());
        std::sync::Arc::new(owned)
    }
}

/// Whether a loaded `skdm_warm_memo` entry still describes this send, and
/// if not, the FIRST term that ruled it out (terms in original `&&` order).
/// One definition shared with the tests that pin memo behaviour.
pub(crate) fn skdm_memo_entry_stale_term(
    memo: &crate::client::SkdmWarmMemoEntry,
    devices: &std::sync::Arc<wacore::send::ResolvedGroupDevices>,
    cached_map: &std::sync::Arc<crate::sender_key_device_cache::SenderKeyDeviceMap>,
    cached_map_generation: u64,
    own_sending_jid: &Jid,
) -> Option<crate::client::SkdmTargetsMemoOutcome> {
    use crate::client::SkdmTargetsMemoOutcome as Term;
    let (memo_devices, memo_map, memo_generation, memo_sender, _) = memo;
    if !std::ptr::eq(memo_devices.as_ptr(), std::sync::Arc::as_ptr(devices)) {
        return Some(Term::MissDevices);
    }
    if !std::ptr::eq(memo_map.as_ptr(), std::sync::Arc::as_ptr(cached_map)) {
        return Some(Term::MissMap);
    }
    if *memo_generation != cached_map_generation {
        return Some(Term::MissMapGeneration);
    }
    if !crate::features::same_exact_jid(memo_sender, own_sending_jid) {
        return Some(Term::MissSender);
    }
    None
}

/// SKDM update data — only populated for group sends, applied right after
/// send_node() returns, i.e. after the socket write and before the server ack.
/// WA Web marks only after the ack and skips it on a 420/421 nack; here the
/// marking is optimistic and the nack undoes it (`check_phash_against_ack`).
/// Outcome of one sender-key marking pass, shared by the inline
/// epilogue and the detached reconciliation that runs it.
enum MarkingOutcome {
    Committed,
    CommittedFiltered(Vec<Jid>),
    Cleared,
    Uncertain,
}

/// Devices whose candidate the touched set marks (or leaves
/// untouched, when `want_touched` is false), in send order.
#[inline(never)]
fn devices_by_touched(
    devices: &[Jid],
    device_candidates: &[usize],
    touched: &[bool],
    want_touched: bool,
) -> Vec<Jid> {
    let mut selected = Vec::new();
    for (device, candidate) in devices.iter().zip(device_candidates) {
        if touched[*candidate] == want_touched {
            selected.push(device.clone());
        }
    }
    selected
}

/// Arms the phase-3 reconciliation for one marking pass. The inline
/// happy path disarms it; dropping it armed (the sender future was
/// cancelled after the warm write committed but before
/// revalidation) spawns the same reconciliation detached, so a
/// cancelled ordinary send cannot strand a stale warm mark that the
/// next send would read as usable. The guard owns the group's
/// distribution guard for the duration of the pass: cancellation
/// therefore cannot release the lane while the detached cleanup
/// still writes, which is what would let it erase a newer send's
/// legitimate marks (and with them the rotation a later participant
/// removal owes). The detached pass also re-checks the sending
/// chain, so a rotation that somehow landed first makes it stand
/// down instead of clearing the successor chain's marks.
struct MarkingRevalidateGuard<'a> {
    armed: bool,
    client: std::sync::Weak<Client>,
    runtime: std::sync::Arc<dyn wacore::runtime::Runtime>,
    group_jid: std::borrow::Cow<'a, str>,
    devices: std::borrow::Cow<'a, [Jid]>,
    snapshot_generation: u64,
    group_info: Option<std::sync::Arc<wacore::client::context::GroupRoutingInfo>>,
    sender: Option<Jid>,
    chain: Option<wacore::send::SenderChainIdentity>,
    distribution_guard: Option<async_lock::MutexGuardArc<()>>,
}

impl Drop for MarkingRevalidateGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Some(client) = self.client.upgrade() else {
            return;
        };
        let group_jid = self.group_jid.clone().into_owned();
        let devices = self.devices.clone().into_owned();
        let snapshot_generation = self.snapshot_generation;
        let group_info = self.group_info.clone();
        let sender = self.sender.clone();
        let chain = self.chain;
        let distribution_guard = self.distribution_guard.take();
        self.runtime.spawn_detached(Box::pin(async move {
            // Passes that never held the lane (the unguarded wrapper)
            // take it here, bounded: past the bound the devices pend
            // as owed cold instead of clearing marks unserialized.
            let _distribution_guard = match distribution_guard {
                Some(guard) => Some(guard),
                None => {
                    let group = group_jid.parse::<Jid>().ok();
                    match group {
                        Some(group) => client.group_distribution_lock_bounded(&group).await.ok(),
                        None => None,
                    }
                }
            };
            if _distribution_guard.is_none() {
                client
                    .pend_sender_key_cold_and_forget(&group_jid, &devices, chain)
                    .await;
                return;
            }
            if let (Some(chain), Some(sender)) = (chain, sender.as_ref()) {
                match client.own_sender_chain_checked(&group_jid, sender).await {
                    Ok(current) if current == Some(chain) => {}
                    Ok(_) => {
                        client.clear_sender_key_reconciling(&group_jid, &devices);
                        return;
                    }
                    Err(error) => {
                        // A failed lookup proves no rotation: keep
                        // the devices owed cold instead of clearing
                        // the pending check over stale warm rows.
                        log::warn!(
                            "sender-key chain lookup failed for {}: {error:?}",
                            ObservedJid::from(&group_jid)
                        );
                        client
                            .pend_sender_key_cold_and_forget(&group_jid, &devices, Some(chain))
                            .await;
                        return;
                    }
                }
            }
            let outcome = client
                .reconcile_sender_key_marking(
                    &group_jid,
                    &devices,
                    snapshot_generation,
                    group_info.as_deref(),
                )
                .await;
            client.settle_marking_outcome(&group_jid, &devices, &outcome, chain);
        }));
    }
}

struct SkdmUpdate {
    topology_generation: u64,
    group_info: std::sync::Arc<wacore::client::context::GroupRoutingInfo>,
    to_str: String,
    devices: Vec<Jid>,
    stale_users: Vec<String>,
    /// The identity this stanza sent as; its chain is the one the
    /// marking pass must still belong to when it settles.
    sender: Jid,
}

struct MarkingPassRequest<'a> {
    topology_generation: u64,
    group_info: Option<std::sync::Arc<wacore::client::context::GroupRoutingInfo>>,
    record: bool,
    sender: Option<&'a Jid>,
    ownership: MarkingOwnership,
}

/// Who keeps a marking pass alive if its caller future drops.
/// `Owned` passes run detached from admission: the stanza is
/// already on the wire, so cancelling the caller must not strand
/// the warm write's result (a failed write nobody observes
/// leaves recipients holding a key no warm row records, and a
/// later removal would skip rotation). `Inline` is for passes
/// an owned task already drives, and for tests.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MarkingOwnership {
    Inline,
    Owned,
}

/// One send branch's result: the wire stanza plus the state the shared
/// epilogue of `send_message_impl` consumes. Each branch runs as its own
/// boxed future, so a DM send never pays for the group branch's frame.
struct SendBranchOutput {
    node: wacore::session_engine::publication::PreparedSignal<Node>,
    /// Generated `MessageContextInfo.message_secret`, persisted after send_node.
    msg_secret: Option<wacore::types::message_secret::MessageSecret>,
    /// Group sends: the identity (LID or PN) the secret must be keyed under,
    /// matching what `<meta target_sender_jid>` echoes back.
    group_sender_identity: Option<Jid>,
    skdm_update: Option<Box<SkdmUpdate>>,
    /// Single-flight for cold group sends: held from SKDM target resolution
    /// through `update_sender_key_devices` in the epilogue so a concurrent
    /// cold send re-resolves against the winner's warm marking.
    distribution_guard: Option<async_lock::MutexGuardArc<()>>,
    issue_tc_token_after_send: bool,
    /// The phash this stanza carries, when it carries one. The server echoes
    /// its own on the ack and a disagreement is the only signal a send gets
    /// that its participant device set is stale.
    ack_phash: Option<wacore_binary::CompactString>,
    /// DM branch only: what the recipient half of the fan-out reached.
    recipient_fanout: Option<RecipientFanout>,
    /// DM branch only: the device set the stanza covered, shared with the memo
    /// entry it came from. Handed to the phash waiter as its exclude list.
    dm_devices: Option<DmSentFanout>,
    group_devices: Option<std::sync::Arc<wacore::send::ResolvedGroupDevices>>,
    /// Pairwise group-direct sends refresh the group/device topology too, so
    /// they must not cross a connection generation while preparing encryption.
    requires_connection_generation_check: bool,
    /// Of those, the ones that produced no `<enc>`. Empty on a complete fan-out.
    dm_unreached: Vec<Jid>,
    /// Group branch only: canonical proto bytes already serialized for
    /// the wire, retained for the phash repair fallback and written
    /// once as the retry record when the ack accepts.
    retry_payload: Option<std::sync::Arc<Vec<u8>>>,
    /// Group branch only: capacity reserved before preparation for
    /// the single audience write on the accepted ack.
    audience_permit: Option<crate::retry::AudiencePermit>,
}

fn restricted_for_role(role: wacore::send::SenderIdentityRole) -> bool {
    !matches!(role, wacore::send::SenderIdentityRole::MobilePrimary(_))
}

struct GroupBranchRequest<'a> {
    observer: &'a mut Option<Box<crate::send_observer::InternalSendObserver>>,
    to: &'a Jid,
    message: &'a wa::Message,
    request_id: &'a str,
    edit: Option<EditAttribute>,
    extra_stanza_nodes: &'a [Node],
    group_metadata_freshness: crate::cache::Freshness,
    device_freshness: crate::cache::Freshness,
    borrowed_message_id: bool,
    is_scheduled: bool,
}

#[derive(Clone, Copy)]
struct StatusSender<'a> {
    phone: &'a Jid,
    lid: &'a Jid,
    revision: u64,
}

impl StatusSender<'_> {
    fn ensure_current(self, client: &Client) -> Result<(), crate::usync::DeviceSyncError> {
        let published = client.persistence_manager.lock_published_snapshot();
        let device = published.device();
        if published.account_revision() == self.revision
            && device.pn.as_ref() == Some(self.phone)
            && device.lid.as_ref() == Some(self.lid)
        {
            Ok(())
        } else {
            Err(crate::usync::DeviceSyncErrorKind::StaleDeviceResponse.into())
        }
    }
}

struct DmBranchRequest<'a> {
    to: &'a Jid,
    message: &'a wa::Message,
    request_id: &'a str,
    sent_at: SendInstant,
    edit: Option<EditAttribute>,
    extra_stanza_nodes: Vec<Node>,
    is_status_addon: bool,
    device_freshness: crate::cache::Freshness,
    borrowed_message_id: bool,
    creation_sender: Option<&'a mut Option<Jid>>,
}

struct GroupDirectBranchRequest<'a> {
    to: &'a Jid,
    message: &'a wa::Message,
    request_id: &'a str,
    recipients: &'a [Jid],
}

type PrepareHistoryBundle =
    for<'a> fn(
        &'a Client,
        GroupDirectBranchRequest<'a>,
    ) -> wacore::runtime::BoxFuture<'a, Result<SendBranchOutput, SendError>>;

type AuthorizeHistoryPublication =
    for<'a> fn(
        &'a Client,
        &'a Jid,
        &'a wa::Message,
        &'a GroupHistorySend<'_>,
    ) -> wacore::runtime::BoxFuture<'a, Result<Option<u64>, SendError>>;

pub(crate) struct GroupHistorySend<'a> {
    recipients: Option<&'a [Jid]>,
    mode: crate::features::GroupHistoryShareKind,
    prepare_bundle: PrepareHistoryBundle,
    authorize_publication: AuthorizeHistoryPublication,
}

enum GroupDeviceSnapshot {
    Owned(wacore::send::ResolvedGroupDevices),
    Shared(std::sync::Arc<wacore::send::ResolvedGroupDevices>),
}

impl AsRef<wacore::send::ResolvedGroupDevices> for GroupDeviceSnapshot {
    fn as_ref(&self) -> &wacore::send::ResolvedGroupDevices {
        match self {
            Self::Owned(devices) => devices,
            Self::Shared(devices) => devices,
        }
    }
}

/// Keep each branch future out of the shared send frame. In tracing builds the
/// dedicated span lets allocation profilers distinguish this deliberate box
/// from work performed while polling the selected branch.
#[inline]
#[cfg_attr(
    feature = "tracing",
    tracing::instrument(
        name = "wa.send.branch_box",
        level = "debug",
        skip_all,
        fields(future_bytes = size_of::<F>())
    )
)]
fn box_send_branch<F>(future: F) -> std::pin::Pin<Box<F>>
where
    F: Future,
{
    Box::pin(future)
}

// Keep the large send state machine out of its callers under fat LTO.
#[inline(never)]
fn poll_send_pipeline<F: Future<Output = Result<Option<RecipientFanout>, SendError>>>(
    future: std::pin::Pin<&mut F>,
    cx: &mut std::task::Context<'_>,
) -> std::task::Poll<F::Output> {
    future.poll(cx)
}

type LockKeys = (Vec<Jid>, wacore::client::context::AnchorBindings);
type DmGuards = (
    Vec<async_lock::MutexGuardArc<()>>,
    wacore::client::context::SessionLockGuard,
);

/// Sort/deduplicate session lock keys into the one acquisition order;
/// every `session_guards_for` caller passes keys that went through here.
fn sort_session_lock_keys(keys: &mut Vec<Jid>) {
    // The primary lock fences the anchor through fetch/check/install.
    let primaries: Vec<_> = keys
        .iter()
        .filter(|jid| jid.device != 0)
        .map(wacore::types::jid::adv_account_jid)
        .collect();
    keys.extend(primaries);
    keys.sort_unstable_by(wacore::types::jid::cmp_for_lock_order);
    keys.dedup_by(|a, b| wacore::types::jid::cmp_for_lock_order(a, b).is_eq());
}

/// Bounds repeated refreshes when the server keeps rejecting the same device set.
const GROUP_DEVICE_RESYNC_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(60);
/// Short backoff after a failed refresh (network error, retired connection):
/// the next mismatch is likely legitimate, so it must not wait out the full
/// cooldown, which exists for a divergence the refresh could not settle.
const GROUP_DEVICE_RESYNC_RETRY_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(5);

fn group_distribution_targets(devices: &wacore::send::ResolvedGroupDevices, own: &Jid) -> Vec<Jid> {
    let mut targets = devices.devices().to_vec();
    wacore::send::retain_skdm_distribution_targets(&mut targets, own);
    targets
}

/// True when every SKDM target belongs to our own account (PN or LID user).
/// Own devices are never memoized warm (WA Web's `!isMeDevice` guard on
/// `markHasSenderKey`), so an own-only `needs` set is the permanent
/// warm-send steady state — not a cold-group signal.
fn skdm_needs_only_own_devices(needs: &[Jid], own_pn: Option<&Jid>, own_lid: Option<&Jid>) -> bool {
    !needs.is_empty()
        && needs
            .iter()
            .all(|j| crate::retry::is_own_account_jid(j, own_pn, own_lid))
}

const RESERVED_EXTRA_STANZA_CHILDREN: &[&str] =
    &["enc", "participants", "device-identity", "plaintext"];

fn validate_extra_stanza_nodes(nodes: &[Node]) -> Result<(), SendError> {
    if let Some(node) = nodes.iter().find(|node| {
        RESERVED_EXTRA_STANZA_CHILDREN
            .iter()
            .any(|reserved| node.tag == *reserved)
    }) {
        return Err(SendError::InvalidRequest(
            crate::error::InvalidSendRequest::InvalidArgument(
                crate::error::InvalidArgument::ExtraStanzaChildReserved {
                    tag: node.tag.to_string(),
                },
            ),
        ));
    }
    Ok(())
}

impl SendBranchOutput {
    fn stanza_only(node: Node) -> Self {
        Self {
            node: wacore::session_engine::publication::PreparedSignal::new(node),
            msg_secret: None,
            group_sender_identity: None,
            skdm_update: None,
            distribution_guard: None,
            issue_tc_token_after_send: false,
            ack_phash: None,
            recipient_fanout: None,
            dm_devices: None,
            group_devices: None,
            requires_connection_generation_check: false,
            dm_unreached: Vec::new(),
            retry_payload: None,
            audience_permit: None,
        }
    }
}

/// Options for [`SendRequest`] passed to [`Client::send`].
///
/// Start from [`SendOptions::default`] and chain the `with_*` setters; the
/// struct is `#[non_exhaustive]` so new knobs can be added without breaking
/// consumers.
///
/// ```
/// # use whatsapp_rust::send::SendOptions;
/// # use whatsapp_rust::MessageId;
/// let options = SendOptions::default().with_message_id(MessageId::new("3EB0ABCDEF")?);
/// # Ok::<(), whatsapp_rust::MessageRefError>(())
/// ```
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct SendOptions {
    /// Override the auto-generated message ID.
    /// Useful for resending a failed message with the same ID or idempotency.
    pub message_id: Option<crate::MessageId>,
    /// Extra XML child nodes on the message stanza. A node the send already
    /// derives from the message content — `<biz>`, and `<bot>` on a DM payment
    /// flow — is refused with [`SendError::InvalidRequest`] rather than stacked
    /// next to the derived one, which the receiving client renders as nothing.
    pub extra_stanza_nodes: Vec<Node>,
    /// Ephemeral duration in seconds. Sets `contextInfo.expiration` on the
    /// message (WA Web `EProtoGenerator.js:183` parity).
    /// Common values: 86400 (24h), 604800 (7d), 7776000 (90d).
    pub ephemeral_expiration: Option<u32>,
    /// Force the `<message type="...">` attribute instead of deriving it from
    /// content. Escape hatch for a type the classifier can't infer.
    pub stanza_type_override: Option<StanzaType>,
    /// Freshness policy for group metadata used by this send.
    pub group_metadata_freshness: crate::cache::Freshness,
    /// Freshness policy for recipient device lists used by this send.
    pub device_freshness: crate::cache::Freshness,
}

impl SendOptions {
    /// See [`SendOptions::message_id`].
    #[must_use]
    pub fn with_message_id(mut self, message_id: crate::MessageId) -> Self {
        self.message_id = Some(message_id);
        self
    }

    /// See [`SendOptions::extra_stanza_nodes`].
    #[must_use]
    pub fn with_extra_stanza_nodes(mut self, nodes: Vec<Node>) -> Self {
        self.extra_stanza_nodes = nodes;
        self
    }

    /// See [`SendOptions::ephemeral_expiration`].
    #[must_use]
    pub fn with_ephemeral_expiration(mut self, seconds: u32) -> Self {
        self.ephemeral_expiration = Some(seconds);
        self
    }

    /// See [`SendOptions::stanza_type_override`].
    #[must_use]
    pub fn with_stanza_type_override(mut self, stanza_type: StanzaType) -> Self {
        self.stanza_type_override = Some(stanza_type);
        self
    }

    /// See [`SendOptions::group_metadata_freshness`].
    #[must_use]
    pub fn with_group_metadata_freshness(mut self, freshness: crate::cache::Freshness) -> Self {
        self.group_metadata_freshness = freshness;
        self
    }

    /// See [`SendOptions::device_freshness`].
    #[must_use]
    pub fn with_device_freshness(mut self, freshness: crate::cache::Freshness) -> Self {
        self.device_freshness = freshness;
        self
    }
}

/// Options for [`EditRequest`] passed to [`Client::edit_message`].
///
/// Start from [`EditOptions::default`] and chain the `with_*` setters; the
/// struct is `#[non_exhaustive]` so new knobs can be added without breaking
/// consumers.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct EditOptions {
    /// Override the outer stanza id (default: a fresh id, like
    /// [`Client::edit_message`]). Pinning it to an **existing** message's id is
    /// a best-effort, side-effect-aware operation:
    /// - No id-keyed local state is bound to the borrowed id — the edit does not
    ///   persist an outbound message secret or a retry-cache entry under it, so
    ///   the original message's secret and retry content are left intact.
    /// - Whether the wire-level collision is honored is server- and
    ///   client-dependent (the server may dedupe against the outer id), so treat
    ///   the visible outcome as non-guaranteed.
    pub stanza_id: Option<crate::StanzaId>,
}

impl EditOptions {
    /// See [`EditOptions::stanza_id`].
    #[must_use]
    pub fn with_stanza_id(mut self, stanza_id: crate::StanzaId) -> Self {
        self.stanza_id = Some(stanza_id);
        self
    }
}

/// The wall-clock second one send operation is stamped with.
///
/// Sampled once where the operation starts and carried down, so the message id,
/// the biz node, the privacy-token decision and the outbound message secret
/// describe one instant instead of four reads that can straddle a second
/// boundary, on a path where a clock read is not always cheap.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SendInstant(i64);

impl SendInstant {
    pub(crate) fn from_runtime(runtime: &std::sync::Arc<dyn wacore::runtime::Runtime>) -> Self {
        Self(runtime.wall_time_secs())
    }

    #[cfg(test)]
    pub(crate) fn now() -> Self {
        Self(wacore::time::now_secs())
    }

    pub(crate) fn unix_secs(self) -> i64 {
        self.0
    }

    /// Saturated at 0 for the encodings that carry unsigned seconds.
    pub(crate) fn unix_secs_u64(self) -> u64 {
        self.0.max(0) as u64
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GroupDirectAcknowledgement {
    Accepted,
    Rejected {
        error: Option<String>,
        code: Option<String>,
    },
    /// The ACK timed out, was malformed, or did not match this exact stanza.
    /// The server may still have accepted the message; callers must not send a
    /// follow-up notice on this outcome.
    Indeterminate,
}

#[derive(Debug)]
pub(crate) enum GroupDirectSendError {
    /// Another send with this message ID already owns the ACK waiter; it may
    /// still be in flight, so the result is indeterminate rather than unsent.
    AckAlreadyPending,
    Send(SendError),
}

#[derive(Debug)]
pub(crate) struct GroupDirectSendOutcome {
    /// For group-direct sends, counts both opted-in receivers and the sender's
    /// relevant companion devices (the sender's active device is excluded).
    pub recipient_fanout: Option<RecipientFanout>,
    pub acknowledgement: GroupDirectAcknowledgement,
    pub retry_publication: Option<crate::retry::HistoryRetryPublication>,
}

fn parse_group_direct_ack(
    ack: &wacore_binary::OwnedNodeRef,
    message_id: &str,
    group: &Jid,
    expected_phash: Option<&str>,
) -> GroupDirectAcknowledgement {
    let node = ack.get();
    let group = group.to_string();
    if node.tag != "ack"
        || node
            .get_attr("id")
            .is_none_or(|value| value.as_str() != message_id)
        || node
            .get_attr("class")
            .is_none_or(|value| value.as_str() != "message")
        || node
            .get_attr("from")
            .is_none_or(|value| value.as_str() != group)
    {
        return GroupDirectAcknowledgement::Indeterminate;
    }

    let error = node.get_attr("error").map(|value| value.to_string());
    let code = node
        .get_attr("code")
        .map(|value| value.to_string())
        .or_else(|| {
            error
                .as_ref()
                .filter(|value| value.parse::<u16>().is_ok())
                .cloned()
        });
    if error.is_some() || code.is_some() {
        GroupDirectAcknowledgement::Rejected { error, code }
    } else if node
        .get_attr("phash")
        .is_some_and(|server| expected_phash.is_none_or(|ours| ours != server.as_str()))
    {
        // A device added after resolution cannot be declared covered. A retry
        // refreshes only the same authorized audience, with the same ID.
        GroupDirectAcknowledgement::Indeterminate
    } else {
        GroupDirectAcknowledgement::Accepted
    }
}

#[cfg(test)]
mod group_direct_tests {
    use super::*;
    use wacore_binary::builder::NodeBuilder;

    fn owned_node(node: Node) -> wacore_binary::OwnedNodeRef {
        let packed = wacore_binary::marshal::marshal_ref(&node.as_node_ref()).expect("marshal");
        wacore_binary::OwnedNodeRef::new(
            wacore_binary::util::unpack(&packed)
                .expect("unpack")
                .into_owned(),
        )
        .expect("owned protocol node")
    }

    #[test]
    fn group_direct_ack_requires_matching_class_id_and_group() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let accepted = owned_node(
            NodeBuilder::new("ack")
                .attr("id", "SYNTHETIC-ID")
                .attr("class", "message")
                .attr("from", &group)
                .build(),
        );
        assert_eq!(
            parse_group_direct_ack(&accepted, "SYNTHETIC-ID", &group, None),
            GroupDirectAcknowledgement::Accepted
        );

        for (id, class, from) in [
            ("OTHER-ID", "message", group.to_string()),
            ("SYNTHETIC-ID", "receipt", group.to_string()),
            (
                "SYNTHETIC-ID",
                "message",
                "120363000000000002@g.us".to_string(),
            ),
        ] {
            let malformed = owned_node(
                NodeBuilder::new("ack")
                    .attr("id", id)
                    .attr("class", class)
                    .attr("from", from)
                    .build(),
            );
            assert_eq!(
                parse_group_direct_ack(&malformed, "SYNTHETIC-ID", &group, None),
                GroupDirectAcknowledgement::Indeterminate
            );
        }

        let mismatched_phash = owned_node(
            NodeBuilder::new("ack")
                .attr("id", "SYNTHETIC-ID")
                .attr("class", "message")
                .attr("from", &group)
                .attr("phash", "server-devices")
                .build(),
        );
        assert_eq!(
            parse_group_direct_ack(
                &mismatched_phash,
                "SYNTHETIC-ID",
                &group,
                Some("sent-devices")
            ),
            GroupDirectAcknowledgement::Indeterminate
        );
        assert_eq!(
            parse_group_direct_ack(
                &mismatched_phash,
                "SYNTHETIC-ID",
                &group,
                Some("server-devices")
            ),
            GroupDirectAcknowledgement::Accepted
        );

        let rejected = owned_node(
            NodeBuilder::new("ack")
                .attr("id", "SYNTHETIC-ID")
                .attr("class", "message")
                .attr("from", &group)
                .attr("error", "500")
                .attr("code", "500")
                .build(),
        );
        assert_eq!(
            parse_group_direct_ack(&rejected, "SYNTHETIC-ID", &group, None),
            GroupDirectAcknowledgement::Rejected {
                error: Some("500".into()),
                code: Some("500".into()),
            }
        );
    }

    #[test]
    fn group_history_writer_rejects_expired_deadline() {
        use wacore::socket::noise_socket::SendObserver as _;

        let runtime: std::sync::Arc<dyn wacore::runtime::Runtime> =
            std::sync::Arc::new(crate::TokioRuntime);
        let now = runtime.wall_time_secs_u64();
        let mut observer = HistoryDeadlineObserver {
            runtime,
            deadline: now.saturating_add(60),
            inner: None,
        };
        assert!(!observer.should_discard());
        observer.deadline = now.saturating_sub(1);
        assert!(observer.should_discard());
    }

    #[test]
    fn group_history_ack_normalizes_numeric_rejection_codes() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        for (error, code, expected) in [
            (Some("503"), None, Some("503")),
            (Some("429"), None, Some("429")),
            (Some("403"), None, Some("403")),
            (Some("unavailable"), None, None),
            (None, Some("503"), Some("503")),
            (Some("unavailable"), Some("503"), Some("503")),
            (Some("503"), Some("403"), Some("403")),
        ] {
            let mut ack = NodeBuilder::new("ack")
                .attr("id", "SYNTHETIC-ID")
                .attr("class", "message")
                .attr("from", &group);
            if let Some(error) = error {
                ack = ack.attr("error", error);
            }
            if let Some(code) = code {
                ack = ack.attr("code", code);
            }
            let ack = owned_node(ack.build());
            assert_eq!(
                parse_group_direct_ack(&ack, "SYNTHETIC-ID", &group, None),
                GroupDirectAcknowledgement::Rejected {
                    error: error.map(str::to_owned),
                    code: expected.map(str::to_owned),
                }
            );
        }
    }

    #[tokio::test]
    async fn group_direct_ack_waiters_do_not_replace_or_remove_a_newer_retry() {
        let client = crate::test_utils::create_test_client().await;
        let (first_receiver, first_generation) = client
            .try_register_ack_waiter("SYNTHETIC-ID")
            .expect("first ACK waiter");
        assert!(client.try_register_ack_waiter("SYNTHETIC-ID").is_none());

        drop(first_receiver);
        client.response_waiters_guard().remove("SYNTHETIC-ID");
        let (second_receiver, second_generation) = client
            .try_register_ack_waiter("SYNTHETIC-ID")
            .expect("retry waiter after the first ACK was consumed");
        assert_ne!(first_generation, second_generation);
        client
            .response_waiters_guard()
            .remove_guarded("SYNTHETIC-ID", first_generation);
        assert!(client.response_waiters_guard().contains_key("SYNTHETIC-ID"));
        client
            .response_waiters_guard()
            .remove_guarded("SYNTHETIC-ID", second_generation);
        drop(second_receiver);
    }

    #[tokio::test]
    async fn raw_group_history_cannot_fall_through_to_sender_key_broadcast() {
        let client = crate::test_utils::create_test_client().await;
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        for message in [
            {
                let mut proto = wa::Message::default();
                proto.message_history_bundle =
                    waproto::protobuf::MessageField::some(Default::default());
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.message_history_notice =
                    waproto::protobuf::MessageField::some(Default::default());
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.ephemeral_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::FutureProofMessage::default();
                    proto.message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::Message::default();
                        proto.message_history_bundle =
                            waproto::protobuf::MessageField::some(Default::default());
                        proto
                    });
                    proto
                });
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.edited_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::FutureProofMessage::default();
                    proto.message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::Message::default();
                        proto.message_history_bundle =
                            waproto::protobuf::MessageField::some(Default::default());
                        proto
                    });
                    proto
                });
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.bot_task_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::FutureProofMessage::default();
                    proto.message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::Message::default();
                        proto.message_history_bundle =
                            waproto::protobuf::MessageField::some(Default::default());
                        proto
                    });
                    proto
                });
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.newsletter_admin_profile_status_message =
                    waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::FutureProofMessage::default();
                        proto.message = waproto::protobuf::MessageField::some({
                            let mut proto = wa::Message::default();
                            proto.message_history_bundle =
                                waproto::protobuf::MessageField::some(Default::default());
                            proto
                        });
                        proto
                    });
                proto
            },
            {
                let mut proto = wa::Message::default();
                proto.bot_platform_registration_success_message =
                    waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::FutureProofMessage::default();
                        proto.message = waproto::protobuf::MessageField::some({
                            let mut proto = wa::Message::default();
                            proto.message_history_bundle =
                                waproto::protobuf::MessageField::some(Default::default());
                            proto
                        });
                        proto
                    });
                proto
            },
        ] {
            let error = client
                .send_message_impl(group.clone(), &message, SendPipelineOptions::default())
                .await
                .expect_err("raw group send must not broadcast history");
            assert!(error.to_string().contains("add-with-history"));
        }
    }

    #[tokio::test]
    async fn group_direct_send_rejects_empty_or_non_user_audiences() {
        let client = crate::test_utils::create_test_client().await;
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let message = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("synthetic history test".into());
            proto
        };
        let invalid_group_recipient = [group.clone()];

        for recipients in [&[][..], &invalid_group_recipient[..]] {
            let result = client
                .send_group_direct_branch(GroupDirectBranchRequest {
                    to: &group,
                    message: &message,
                    request_id: "SYNTHETIC-ID",
                    recipients,
                })
                .await;
            let Err(error) = result else {
                panic!("invalid pairwise audience must be rejected before sending");
            };
            assert!(error.to_string().contains("group-direct"));
        }
    }
}

/// Handed the filled ack context to its settler at the write boundary.
/// Native tasks require the closure to be `Send`. Wasm tasks are local,
/// and the context itself is not `Send` there because the waiter map
/// holds a non-`Send` stream sink, so the wasm shape drops the bound.
#[cfg(not(target_arch = "wasm32"))]
type SendAckDetach = Box<dyn FnOnce(SendAckContext) + Send>;
#[cfg(target_arch = "wasm32")]
type SendAckDetach = Box<dyn FnOnce(SendAckContext)>;

#[derive(Default)]
pub(crate) struct SendAckContext {
    pub(crate) expected_phash: Option<wacore_binary::CompactString>,
    pub(crate) scheduled: Option<crate::features::scheduled::ScheduledWireGuard>,
    /// Reveal key id of a scheduled-message cancel, set only by the
    /// unschedule path. A DM cancel has no publish wire to rebuild the
    /// scheduled meta from, so the repair stanza's rkid travels here.
    pub(crate) scheduled_cancel_rkid: Option<String>,
    pub(crate) repair: Option<ScheduledAckRepair>,
    /// Removes the caller's ack waiter when dropped. It rides along at the
    /// detach, so it stays with the caller before the worker claims the
    /// job (a dropped caller future removes the waiter synchronously) and
    /// with the settler after it.
    pub(crate) ack_waiter_guard: Option<crate::request::ResponseWaiterGuard>,
    /// One-winner ownership against the socket worker for scheduled sends.
    /// See `ScheduledAckHandoff`. Absent on the group history path, whose
    /// caller holds its waiter guard locally instead.
    pub(crate) handoff: Option<std::sync::Arc<crate::features::scheduled::ScheduledAckHandoff>>,
    /// Shutdown signal of the connection sampled with the generation at
    /// pipeline start, before encryption and the write. The live marking
    /// wait and the detached rollback wait share it instead of
    /// subscribing again after the write, when a reconnect may already
    /// have swapped in a successor signal that never fires for this
    /// attempt. The handle does not hold the client.
    pub(crate) shutdown: Option<wacore::runtime::ShutdownSignal>,
    /// Handed the filled context right after the transport write succeeds,
    /// before any post-write await (secret persistence, SKDM marking), so a
    /// caller-owned settler task owns the ack state from the write boundary
    /// on. The caller invokes it instead when a started write fails, so an
    /// already-queued reply still settles. When the worker claimed the job
    /// but this future drops before the pipeline gets to detach, the
    /// context drop below transfers ownership the same way.
    pub(crate) detach: Option<SendAckDetach>,
}

impl SendAckContext {
    pub(crate) fn has_scheduled_wire(&self) -> bool {
        self.scheduled
            .as_ref()
            .is_some_and(|guard| guard.has_scheduled())
    }

    pub(crate) fn scheduled_wire(&self) -> Option<&crate::features::scheduled::ScheduledWire> {
        self.scheduled
            .as_ref()
            .and_then(|guard| guard.as_scheduled())
    }

    pub(crate) fn take_scheduled_wire(
        &mut self,
    ) -> Option<crate::features::scheduled::ScheduledWire> {
        self.scheduled
            .as_mut()
            .and_then(|guard| guard.take_scheduled())
    }
}

impl Drop for SendAckContext {
    fn drop(&mut self) {
        let Some(handoff) = self.handoff.clone() else {
            return;
        };
        if handoff.claim_discard() {
            // The caller won against the worker, or the attempt was
            // already discarded. Free the waiter here, before the field
            // drops below restore the wire, so no retry can observe a
            // restored wire under the old id. Dropping the detach closure
            // with the fields below closes the settler's wait.
            drop(self.ack_waiter_guard.take());
            return;
        }
        // The worker won. Invoke the pending detach so the whole filled
        // context reaches the settler, exactly as the pipeline detach
        // would have handed it over after a successful write.
        if let Some(detach) = self.detach.take() {
            let parts = std::mem::take(&mut *self);
            detach(parts);
        }
    }
}

/// How a group 420/421 rollback completion is owed to the settler.
/// `NotRequired` needs no wait. `Unconfirmed` means cleanup was
/// required but never confirmed, so the retry wire must not return.
/// `Waiting` carries the rollback task's completion receiver.
pub(crate) enum GroupRollbackCompletion {
    NotRequired,
    Unconfirmed,
    Waiting(futures::channel::oneshot::Receiver<()>),
}

/// What a caller-owned attempt recorded about its marking work.
/// `Marked` is settled truth. `Uncertain` keeps the topology-filtered
/// candidates when the write outcome could not be confirmed, so
/// rollback reconciles them instead of assuming they never landed.
pub(crate) enum MarkedDevicesState {
    Marked(Vec<Jid>),
    Uncertain(Vec<Jid>),
}

pub(crate) type MarkedDevicesRecord = std::sync::Arc<std::sync::Mutex<Option<MarkedDevicesState>>>;

pub(crate) const OWNED_MARKING_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

pub(crate) struct ScheduledAckRepair {
    pub(crate) generation: u64,
    pub(crate) identity: group_repair::GroupIdentitySnapshot,
    pub(crate) waiter: crate::client::PhashWaiter,
    pub(crate) dm_primary: Option<Box<DmSentPrimary>>,
    pub(crate) group: Option<group_repair::GroupSendSnapshot>,
    /// Encoded send payload retained by the caller-owned ack path, used only
    /// when the retry-cache row is absent (a DB-only store failure lets the
    /// stanza reach the wire without a row the repair could read back). It
    /// lives here rather than on `GroupSendSnapshot`: that snapshot also sits
    /// in every `ResponseWaiter::GroupPhash` entry of the retained waiter
    /// map, where a field only this path sets would grow every bucket.
    pub(crate) resend_payload: Option<std::sync::Arc<Vec<u8>>>,
    /// Devices this attempt's epilogue actually marked warm, written
    /// under the distribution guard before that guard drops. `None`
    /// until marking completes. A 420/421 rollback un-marks exactly
    /// this list, never the planned targets, so a dropped attempt that
    /// never marked cannot erase a newer send's marks.
    pub(crate) marked_devices: Option<MarkedDevicesRecord>,
}

pub(crate) struct ScheduledDmRepair {
    pub(crate) generation: u64,
    pub(crate) identity: group_repair::GroupIdentitySnapshot,
    pub(crate) message: std::sync::Arc<wa::Message>,
    pub(crate) meta: ScheduledDmRepairMeta,
}

/// The scheduled meta a DM repair resend re-attaches. WA Web's DM job
/// passes its `scheduledMsgMetadata` through the resend unchanged
/// (`WAWebSendUserMsgJob` -> `resendUserMsg` in both the pinned and latest
/// bundles): a publish rebuilds the full meta from its wire and key, an
/// unschedule carries only the reveal key id.
pub(crate) enum ScheduledDmRepairMeta {
    Publish {
        wire: crate::features::scheduled::ScheduledWire,
        key: crate::ScheduledRevealKey,
    },
    Cancel {
        reveal_key_id: String,
    },
}

/// One connection captured coherently for a caller-owned attempt:
/// the socket that must write the stanza, the generation that
/// socket belongs to, and that connection's shutdown signal. The
/// pipeline derives its generation and shutdown from the scope, so
/// a reconnect during preparation fails before the write (leaving
/// the attempt retryable) instead of writing on the successor
/// socket under the predecessor's settlement context.
pub(crate) struct SendScope {
    pub(crate) generation: u64,
    pub(crate) socket: std::sync::Arc<crate::socket::NoiseSocket>,
    pub(crate) shutdown: Option<wacore::runtime::ShutdownSignal>,
}

#[derive(Default)]
pub(crate) struct SendPipelineOptions<'a> {
    /// Instant this operation is stamped with, when the caller already sampled
    /// one. `None` makes [`Client::send_message_impl`] sample its own.
    pub(crate) sent_at: Option<SendInstant>,
    /// Borrowed on purpose: the caller that already owns an id (because it
    /// returns it, or stamped state with it) lends it for the whole send
    /// instead of handing over a copy.
    pub(crate) request_id: Option<&'a str>,
    pub(crate) peer: bool,
    /// A proven companion identity, checked again under the encryption session lock.
    /// Only valid for peer sends; None preserves ordinary send behavior.
    pub(crate) expected_peer_identity: Option<IdentityKeyBytes>,
    /// A peer recovery must use the socket its request generation names.
    pub(crate) send_scope: Option<SendScope>,
    pub(crate) send_observer: Option<Box<crate::send_observer::InternalSendObserver>>,
    pub(crate) edit: Option<EditAttribute>,
    pub(crate) extra_stanza_nodes: Vec<Node>,
    pub(crate) stanza_type: Option<StanzaType>,
    pub(crate) group_metadata_freshness: crate::cache::Freshness,
    pub(crate) device_freshness: crate::cache::Freshness,
    /// The outer stanza id is borrowed from another message (caller-forced
    /// `request_id`), so id-keyed state must NOT be bound to it: skip
    /// `add_recent_message` (retry cache) and `persist_outbound_msg_secret`.
    /// Without this, the borrowed id clobbers the original message's retry
    /// content and outbound secret.
    pub(crate) borrowed_message_id: bool,
    /// Prepared publication context supplied only by the group-history APIs.
    pub(crate) group_history: Option<&'a GroupHistorySend<'a>>,
    /// Capture the fanout phash when the caller owns the ACK waiter.
    pub(crate) caller_ack: Option<&'a mut SendAckContext>,
    /// Capture the identity actually selected by the encryption branch, not a
    /// later metadata lookup that can change namespaces after the send.
    pub(crate) creation_sender: Option<&'a mut Option<Jid>>,
}

/// The devices a freshly resolved fan-out holds that the sent stanza did not.
///
/// The other direction is deliberately not reported: a device the send covered
/// and the refresh dropped has already received its copy, and the refresh is
/// the whole repair it needs.
fn devices_missed_by_send(
    addressed: &[Jid],
    unreached: &[Jid],
    fresh: &[Jid],
    upgrade: Option<&DmRepairUpgrade>,
) -> Vec<Jid> {
    // Linear scans rather than sets: both sides are one user's devices plus our
    // own, which is single digits, and this runs only on a mismatch.
    let has_device = |list: &[Jid], device: &Jid| {
        list.iter().any(|previous| {
            previous == device
                || upgrade.is_some_and(|upgrade| upgrade.same_device(previous, device))
        })
    };
    fresh
        .iter()
        .filter(|device| !has_device(addressed, device) || has_device(unreached, device))
        .cloned()
        .collect()
}

/// What a DM phash mismatch needs to deliver the message to the devices its
/// stanza missed: the id to resend under, and the set it already covered.
pub(crate) struct DmDeltaResend<'a> {
    pub(crate) message_id: &'a str,
    pub(crate) addressed: DmSentFanout,
    /// The subset of `addressed` that produced no `<enc>`, so holds no copy.
    pub(crate) unreached: Vec<Jid>,
}

#[derive(Clone)]
pub(crate) struct DmSentFanout {
    pub(crate) devices: std::sync::Arc<wacore::send::ResolvedDmDevices>,
    pub(crate) primary: Option<DmSentPrimary>,
}

#[derive(Clone)]
pub(crate) struct DmSentPrimary {
    key: std::sync::Arc<[u8]>,
    epoch: u64,
}

struct DmRepairTargets {
    recipient: Jid,
    uncovered: Vec<Jid>,
    cold_outcome: Option<ColdLidOutcome>,
    original_peer: Option<DmOriginalPeer>,
    upgrade: Option<DmRepairUpgrade>,
}

pub(crate) struct DmRepairUpgrade {
    phone: Jid,
    lid: Jid,
    epoch: u64,
}

impl DmRepairUpgrade {
    fn same_device(&self, previous: &Jid, current: &Jid) -> bool {
        same_dm_peer(previous, &self.phone)
            && same_dm_peer(current, &self.lid)
            && previous.device == current.device
            && previous.is_hosted() == current.is_hosted()
    }

    pub(crate) fn identity_is_current(&self, client: &Client) -> bool {
        client
            .signal_cache
            .identity_continuity
            .unchanged_primary_for(
                Some(self.epoch),
                [self.phone.user.as_str(), self.lid.user.as_str()],
            )
    }

    fn authorizes(&self, signal: &Jid) -> bool {
        same_dm_peer(signal, &self.lid)
    }
}

struct DmOriginalPeer {
    address: Jid,
    primary: Option<([u8; 32], u64)>,
}

struct DmRepairAddressing {
    devices: Vec<Jid>,
    encryption: Vec<Jid>,
    has_peer: bool,
}

fn dm_repair_peer(addressed: &DmSentFanout) -> Option<DmOriginalPeer> {
    let addressing = addressed.devices.signal_addressing()?;
    let signals = addressing
        .encryption()
        .get(..addressed.devices.recipient_devices().len())?;
    let (first, rest) = signals.split_first()?;
    rest.iter()
        .all(|signal| same_dm_peer(signal, first))
        .then(|| DmOriginalPeer {
            address: first.to_non_ad(),
            primary: addressed.primary.as_ref().and_then(|identity| {
                Some((identity.key.as_ref().try_into().ok()?, identity.epoch))
            }),
        })
}

fn same_dm_peer(left: &Jid, right: &Jid) -> bool {
    left.user == right.user && left.server.user_server() == right.server.user_server()
}

/// Result of a successfully sent message.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SendResult {
    pub message_id: crate::MessageId,
    pub to: Jid,
    /// The message as handed to the encoder, after caller-behalf changes
    /// (ephemeral, forward, edit/revoke/pin/poll/status construction). Not
    /// wire bytes: reporting-token context and the own-device
    /// `DeviceSentMessage` wrap are delivery metadata spliced later.
    /// Shared so publishing to several consumers stays a pointer hand-out.
    pub message: std::sync::Arc<wa::Message>,
    /// For a DM, what the recipient half of the fan-out actually encrypted for.
    /// `None` for every other send shape: a group, a status, a peer sync and a
    /// newsletter plaintext each answer a different question about who was
    /// reached, and answering it with a DM's numbers would be a lie the caller
    /// cannot see through.
    ///
    /// A send that dropped devices still returns `Ok`, matching what WA Web
    /// itself sends, so a caller that treats delivery as more than "the server
    /// took it" reads [`RecipientFanout::is_partial`] and
    /// [`RecipientFanout::skipped_primary`] here and decides its own policy.
    pub recipient_fanout: Option<RecipientFanout>,
}

impl SendResult {
    /// Reference the emitted message, not the original target of an edit,
    /// revoke or add-on. Its body stays in the existing Arc, untouched. For
    /// newsletter plaintext sends use `newsletter_ref` instead.
    pub fn message_ref(&self) -> Result<crate::MessageRef<'_>, crate::MessageRefError> {
        crate::MessageRef::new(&self.to, self.message_id.clone(), None, true)
    }

    /// A freshly sent newsletter post has a client id but no server id until
    /// learned from the server. This result does not manufacture that id.
    pub fn newsletter_ref(
        &self,
    ) -> Result<crate::NewsletterMessageRef<'_>, crate::MessageRefError> {
        crate::NewsletterMessageRef::new(&self.to, Some(self.message_id.clone()), None)
            .map(|r| r.with_from_me(true))
    }

    /// Outer operation id for ACK correlation. For edits/revokes this is NOT
    /// the original target id; an ACK match does not prove recipient delivery.
    pub fn stanza_id(&self) -> crate::StanzaId {
        crate::StanzaId::from_message_id(&self.message_id)
    }

    /// `participant` is `None` -- only valid for the sender's own messages.
    pub fn message_key(&self) -> wa::MessageKey {
        {
            let mut proto = wa::MessageKey::default();
            proto.remote_jid = Some(self.to.to_string());
            proto.from_me = Some(true);
            proto.id = Some(self.message_id.to_string());
            proto.participant = None;
            proto
        }
    }
}

/// Duration for pinned messages. Default is 7 days (matches WA Web).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum PinDuration {
    Hours24,
    #[default]
    Days7,
    Days30,
    /// Keep the message pinned until someone unpins it.
    Always,
}

impl PinDuration {
    fn as_secs(self) -> u32 {
        match self {
            Self::Hours24 => 86_400,
            Self::Days7 => 604_800,
            Self::Days30 => 2_592_000,
            Self::Always => 0,
        }
    }
}

/// Specifies who is revoking (deleting) the message.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum RevokeType {
    /// The message sender deleting their own message.
    #[default]
    Sender,
    /// A group admin deleting another user's message.
    /// `original_sender` is the JID of the user who sent the message being deleted.
    Admin { original_sender: Jid },
}

/// Derive stanza-level edit attribute and meta node from message content.
///
/// The `edit` attribute and the `<meta>` child are independent in WA Web: the
/// edit attribute comes from `editAttribute(msg, subtype)` and the meta node
/// from `genMetaNode(...)`. A message can carry both (e.g. a poll vote sets
/// `polltype=vote` meta; an event edit sets both `event_type=edit` meta and
/// `edit="1"` attribute).
pub(crate) fn infer_stanza_metadata(msg: &wa::Message) -> (Option<EditAttribute>, Option<Node>) {
    (
        EditAttribute::infer_from_message(msg),
        wacore::send::message_meta_from_message(msg),
    )
}

// Status posts use the outer wire ID as their content ID. Revokes/reactions
// instead carry their target in an embedded key and need an operation ID.
fn status_id_override<'a>(
    message: &wa::Message,
    options: &'a crate::features::status::StatusSendOptions,
) -> Result<Option<&'a str>, SendError> {
    let is_content = wacore::send::status_carries_privacy_meta(message);
    if (is_content && options.stanza_id.is_some()) || (!is_content && options.message_id.is_some())
    {
        return Err(SendError::InvalidRequest(
            crate::error::InvalidSendRequest::InvalidArgument(
                crate::error::InvalidArgument::StanzaIdOverrideNotAllowed,
            ),
        ));
    }
    let outer_id = if is_content {
        options.message_id.as_ref().map(crate::MessageId::as_str)
    } else {
        options.stanza_id.as_ref().map(crate::StanzaId::as_str)
    };
    validate_status_message_id(message, outer_id)?;
    Ok(outer_id)
}

fn validate_status_message_id(
    message: &wa::Message,
    outer_id: Option<&str>,
) -> Result<(), SendError> {
    let Some(outer_id) = outer_id else {
        return Ok(());
    };
    if outer_id.is_empty() {
        return Err(SendError::InvalidRequest(
            crate::error::InvalidSendRequest::EmptyField(crate::error::EmptyField::StatusMessageId),
        ));
    }
    if wacore::send::status_revoke_target_id(message) == Some(outer_id) {
        return Err(SendError::InvalidRequest(
            crate::error::InvalidSendRequest::InvalidArgument(
                crate::error::InvalidArgument::RevokeStanzaIdMustDiffer,
            ),
        ));
    }
    Ok(())
}

/// Offset subtracted from the current unix timestamp to produce the
/// `privacy_mode_ts` attr value on a `<biz>` stanza. Empirically confirmed
/// against live WhatsApp servers.
const BIZ_PRIVACY_MODE_TS_OFFSET: u64 = 77_980_457;

enum BizCategory<'a> {
    /// `<biz actual_actors host_storage privacy_mode_ts native_flow_name=X/>` — no children.
    /// The one shape WA Web also emits attrs-only: `createFanoutMsgStanza`
    /// builds exactly these four attrs (and never a child) when the peer
    /// contact carries a `privacyMode`.
    PaymentSimple(&'a str),
    /// Nested form with `name="mixed"`.
    Mixed,
    /// Nested form with `v="2" name="send_location"`.
    SendLocation,
}

/// Pick the `<biz>` shape from the first button. Payment/`send_location`
/// keep literal names (location as `mixed` is acked, never delivered);
/// every other name routes `mixed`: live probes (#1132) found named nested
/// shapes refused (473/405) while `mixed` delivered 10/10, and our nested
/// form matches none of WA Web's three `<biz>` shapes anyway.
fn classify_button(button_name: &str) -> BizCategory<'_> {
    match button_name {
        // Untouched by the collapse: #1132 probed only `payment_info` of the
        // six, and a merchant-provisioned account on real payment rails may
        // legitimately answer differently than the test account did.
        "payment_info" => BizCategory::PaymentSimple("payment_info"),
        "review_and_pay" => BizCategory::PaymentSimple("order_details"),
        "review_order" | "order_status" => BizCategory::PaymentSimple("order_status"),
        "payment_status" => BizCategory::PaymentSimple("payment_status"),
        "payment_method" => BizCategory::PaymentSimple("payment_method"),
        "payment_reminder" => BizCategory::PaymentSimple("payment_reminder"),

        "send_location" => BizCategory::SendLocation,

        _ => BizCategory::Mixed,
    }
}

/// Does this interactive message carry something a client can render on its
/// own, independent of native-flow buttons?
///
/// WA Web's rule verbatim (the `f` term of `getNativeFlowNameFromMsg`): a body,
/// a header title, a footer, or a header image. `hasMediaAttachment` and the
/// non-image header media are deliberately not part of it.
fn has_renderable_envelope(im: &wa::message::InteractiveMessage) -> bool {
    let non_empty = |text: Option<&str>| text.is_some_and(|t| !t.is_empty());

    if non_empty(im.body.as_option().and_then(|b| b.text.as_deref()))
        || non_empty(im.footer.as_option().and_then(|f| f.text.as_deref()))
    {
        return true;
    }
    let Some(header) = im.header.as_option() else {
        return false;
    };
    non_empty(header.title.as_deref())
        || matches!(
            header.media,
            Some(wa::message::interactive_message::header::Media::ImageMessage(_))
        )
}

/// Classify an interactive payload into the `<biz>` shape it should carry,
/// mirroring WA Web's `getNativeFlowNameFromMsg`: the first native-flow
/// button's name decides when there is one, otherwise a payload that renders
/// on its own is announced as `mixed`.
///
/// That second arm is what makes a carousel work (issue #1133): its buttons
/// live on the cards, not at the top level, so the button rule never fires and
/// the message used to leave without a `<biz>` at all — accepted, acked, and
/// then invisible on the handset. A `shopStorefrontMessage` is excluded, as it
/// is in WA Web.
fn classify_interactive(im: &wa::message::InteractiveMessage) -> Option<BizCategory<'_>> {
    use wa::message::interactive_message::InteractiveMessage as Payload;
    match im.interactive_message.as_ref()? {
        Payload::NativeFlowMessage(nf) if !nf.buttons.is_empty() => {
            nf.buttons.first()?.name.as_deref().map(classify_button)
        }
        Payload::ShopStorefrontMessage(_) => None,
        _ => has_renderable_envelope(im).then_some(BizCategory::Mixed),
    }
}

/// Derive the `<biz>` stanza child for interactive messages.
///
/// Returns `None` when the message has no interactive payload, or one that
/// announces nothing (a storefront, or a payload with neither buttons nor any
/// renderable envelope). Otherwise returns the assembled `<biz>` node. The
/// caller is responsible for prepending `<bot biz_bot="1"/>` for DM-bound
/// payment flows (see `build_extra_stanza_nodes`).
///
/// `now_unix_secs` is the current wall-clock time in unix seconds. Taking it
/// as a parameter keeps the function pure and lets tests pin the resulting
/// `privacy_mode_ts` deterministically without touching the global time
/// provider.
fn infer_biz_node(msg: &wa::Message, now_unix_secs: u64) -> Option<Node> {
    let category = classify_interactive(extract_interactive_message(msg)?)?;
    let privacy_mode_ts = now_unix_secs
        .saturating_sub(BIZ_PRIVACY_MODE_TS_OFFSET)
        .to_string();

    Some(match category {
        BizCategory::PaymentSimple(flow_name) => NodeBuilder::new("biz")
            .attr("actual_actors", "2")
            .attr("host_storage", "2")
            .attr("privacy_mode_ts", &privacy_mode_ts)
            .attr("native_flow_name", flow_name)
            .build(),
        BizCategory::Mixed => build_nested_biz(&privacy_mode_ts, "9", "mixed"),
        BizCategory::SendLocation => build_nested_biz(&privacy_mode_ts, "2", "send_location"),
    })
}

fn build_nested_biz(privacy_mode_ts: &str, version: &str, flow_name: &str) -> Node {
    NodeBuilder::new("biz")
        .attr("actual_actors", "2")
        .attr("host_storage", "2")
        .attr("privacy_mode_ts", privacy_mode_ts)
        .children([
            NodeBuilder::new("interactive")
                .attr("type", "native_flow")
                .attr("v", "1")
                .children([NodeBuilder::new("native_flow")
                    .attr("v", version)
                    .attr("name", flow_name)
                    .build()])
                .build(),
            NodeBuilder::new("quality_control")
                .attr("source_type", "third_party")
                .build(),
        ])
        .build()
}

fn extract_interactive_message(msg: &wa::Message) -> Option<&wa::message::InteractiveMessage> {
    use wacore::proto_helpers::MessageExt;
    // A wrapper (documentWithCaption for media headers, ephemeral in a
    // disappearing-messages chat, viewOnce) must not hide the payload: without
    // the <biz> node the server accepts and acks the message but the phone
    // renders it as plain text with no buttons.
    msg.get_base_message().interactive_message.as_option()
}

/// Refuse a caller node that repeats one this send already derives.
///
/// A `<message>` carries at most one `<biz>` and one `<bot>`: WA Web's outgoing
/// builders declare both non-repeating and its message parser reads them with a
/// single-child accessor, so a second copy is a shape no client produces and
/// none of them agrees on how to read. Which one the server honours is not
/// observable from here, so neither side silently wins the other's slot; the
/// caller hears about the conflict instead of watching a message get acked,
/// delivered and then rendered as nothing.
fn reject_duplicate_extra_stanza_node(tag: &str, user_nodes: &[Node]) -> Result<(), SendError> {
    if user_nodes.iter().any(|node| node.tag == tag) {
        return Err(SendError::InvalidRequest(
            crate::error::InvalidSendRequest::InvalidArgument(
                crate::error::InvalidArgument::ExtraStanzaChildConflicts {
                    tag: tag.to_owned(),
                },
            ),
        ));
    }
    Ok(())
}

/// Assemble the `extra_stanza_nodes` vector for a non-newsletter send.
///
/// Order: `inferred_meta`, optional `<bot biz_bot="1"/>` (payment flow in a
/// DM only), `<biz>`,
/// then any user-provided extra nodes. Pure so the caller stays trivial and
/// the assembly logic is unit-testable.
///
/// `<meta>` is deliberately not covered by the duplicate check: WA Web's own
/// fanout builder emits two of them in one message, so a caller adding a second
/// is asking for a shape the protocol already carries.
fn build_extra_stanza_nodes(
    to: &Jid,
    inferred_meta: Option<Node>,
    biz: Option<Node>,
    user_nodes: Vec<Node>,
) -> Result<Vec<Node>, SendError> {
    if inferred_meta.is_none() && biz.is_none() {
        return Ok(user_nodes);
    }
    // Only the flat payment `<biz>` keeps the `<bot>`: since 2026-11 the phone
    // silently drops a DM native-flow message (buttons, lists) that carries it,
    // while the same stanza without it renders (oxidezap/whatsapp-rust#1881).
    // WA Web's fanout builder never emits it either.
    let bot_emitted = !to.is_group()
        && biz
            .as_ref()
            .is_some_and(|node| node.attrs().optional_string("native_flow_name").is_some());
    if biz.is_some() {
        reject_duplicate_extra_stanza_node("biz", &user_nodes)?;
        if bot_emitted {
            reject_duplicate_extra_stanza_node("bot", &user_nodes)?;
        }
    }
    let extra = inferred_meta.is_some() as usize + biz.is_some() as usize + bot_emitted as usize;
    let mut nodes = Vec::with_capacity(user_nodes.len() + extra);
    nodes.extend(inferred_meta);
    if let Some(node) = biz {
        if bot_emitted {
            nodes.push(NodeBuilder::new("bot").attr("biz_bot", "1").build());
        }
        nodes.push(node);
    }
    nodes.extend(user_nodes);
    Ok(nodes)
}

#[inline]
fn chat_jid_key_string(remote_jid: &Jid) -> String {
    if remote_jid.device == 0 {
        remote_jid.to_string()
    } else {
        let mut buf = String::with_capacity(remote_jid.user.len() + 16);
        wacore_binary::jid::push_jid_to_string(
            &remote_jid.user,
            remote_jid.server,
            remote_jid.agent,
            0,
            &mut buf,
        );
        buf
    }
}

pub(crate) fn build_revoke_message(
    remote_jid: &Jid,
    from_me: bool,
    message_id: String,
    participant: Option<String>,
) -> wa::Message {
    {
        let mut proto_ = wa::Message::default();
        proto_.protocol_message = waproto::protobuf::MessageField::some({
            let mut proto_ = wa::message::ProtocolMessage::default();
            proto_.key = waproto::protobuf::MessageField::some({
                let mut proto = wa::MessageKey::default();
                proto.remote_jid = Some(chat_jid_key_string(remote_jid));
                proto.from_me = Some(from_me);
                proto.id = Some(message_id);
                proto.participant = participant;
                proto
            });
            proto_.r#type = Some(wa::message::protocol_message::Type::Revoke);
            proto_
        });
        proto_
    }
}

/// A newsletter (channel) admin op on an existing message: edit (with the
/// replacement body) or revoke. Keeping content tied to the variant makes the
/// invalid edit-without-body / revoke-with-body states unrepresentable.
pub(crate) enum NewsletterEdit<'a> {
    Edit(&'a wa::Message),
    Revoke,
}

/// Build a newsletter (channel) plaintext edit/revoke stanza. The target is keyed
/// by `message_id` (the original message's stanza id string, the wire `id`), NOT
/// by `server_id`: WA Web (mergeNewsletterClientIDMixin -> `id`) and whatsmeow
/// (sendNewsletter, req.ID = protocolMessage.key.id) both reference edit/revoke by
/// the message id and emit no `server_id` (that attr is reaction-only).
pub(crate) fn build_newsletter_edit_node(
    to: &Jid,
    message_id: &str,
    op: NewsletterEdit<'_>,
) -> Node {
    use crate::types::message::EditAttribute;
    let mut plaintext = NodeBuilder::new("plaintext");
    let (edit, stanza_type, body) = match op {
        NewsletterEdit::Edit(m) => {
            if let Some(mt) = wacore::send::media_type_from_message(m) {
                plaintext = plaintext.attr("mediatype", mt);
            }
            (
                EditAttribute::AdminEdit,
                wacore::send::stanza_type_from_message(m),
                waproto::codec::message_to_vec(m),
            )
        }
        NewsletterEdit::Revoke => (EditAttribute::AdminRevoke, "text", Vec::new()),
    };
    NodeBuilder::new("message")
        .attr("to", to)
        .attr("id", message_id)
        .attr("type", stanza_type)
        .attr("edit", edit.to_string_val())
        .children([plaintext.bytes(body).build()])
        .build()
}

/// Build a message edit in WA Web's wire shape: a top-level
/// protocolMessage(type=MESSAGE_EDIT) carrying the new content under
/// editedMessage, same as build_revoke_message and our own receive path. The
/// top-level Message.editedMessage FutureProofMessage is the history/storage
/// form, not what WA Web sends on the wire.
pub(crate) fn build_edit_message(
    remote_jid: &Jid,
    message_id: String,
    participant: Option<String>,
    new_content: Box<wa::Message>,
    timestamp_ms: i64,
) -> wa::Message {
    {
        let mut proto_ = wa::Message::default();
        proto_.protocol_message = waproto::protobuf::MessageField::some({
            let mut proto_ = wa::message::ProtocolMessage::default();
            proto_.key = waproto::protobuf::MessageField::some({
                let mut proto = wa::MessageKey::default();
                proto.remote_jid = Some(chat_jid_key_string(remote_jid));
                proto.from_me = Some(true);
                proto.id = Some(message_id);
                proto.participant = participant;
                proto
            });
            proto_.r#type = Some(wa::message::protocol_message::Type::MessageEdit);
            proto_.edited_message = waproto::protobuf::MessageField::from_box(new_content);
            proto_.timestamp_ms = Some(timestamp_ms);
            proto_
        });
        proto_
    }
}

/// Route evidence carried into DM preparation when the cache alone cannot
/// supply an ordinary current pair.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ColdLidOutcome {
    Resolved(wacore_binary::CompactString),
    /// The old number still routes to this LID on a migrated sender.
    RetiredAlias(wacore_binary::CompactString),
    /// The server answered and returned no LID for the queried number.
    AnsweredNoLid,
    /// An empty server reply for a retired alias permits only native PN sessions.
    NativePhone(wacore_binary::CompactString),
    /// The query itself failed, so nothing is known.
    Failed,
}

/// One cold LID lookup in flight, shared by every concurrent send to the
/// same PN peer on the same connection. The leader fetches and publishes
/// the outcome here before its lease retires the registry entry, so a
/// joiner reads the same verdict the leader got. Nothing is kept past
/// the live fetch: the next sequential send claims a flight of its own
/// and asks again. Mirrors `AdvBootstrapFlight` in `prekeys.rs`.
pub(crate) struct LidQueryFlight {
    #[cfg(test)]
    joined: std::sync::atomic::AtomicBool,
    result: std::sync::Mutex<Option<ColdLidOutcome>>,
    /// Closed when the leader lease drops, on completion or on
    /// cancellation alike, so a joiner can never wait on a dead leader.
    released: async_channel::Receiver<std::convert::Infallible>,
}

enum ColdLidClaim {
    Leader(LidQueryLease),
    Joined(std::sync::Arc<LidQueryFlight>),
}

/// The claim that owns one registered flight. Dropping it retires the
/// entry and releases joiners, whatever the fetch reached.
struct LidQueryLease {
    registry: std::sync::Arc<crate::prekeys::AdvBootstrapRegistry>,
    key: crate::prekeys::LidFlightKey,
    flight: std::sync::Arc<LidQueryFlight>,
    _release: async_channel::Sender<std::convert::Infallible>,
}

impl Drop for LidQueryLease {
    fn drop(&mut self) {
        let mut flights = self
            .registry
            .lid_flights
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if flights
            .get(&self.key)
            .is_some_and(|flight| std::sync::Arc::ptr_eq(flight, &self.flight))
        {
            flights.remove(&self.key);
        }
        crate::client::release_after_burst_map(&mut flights);
    }
}

/// The account, generation and connection a cold lookup started under,
/// captured once for the life of one send's lookup. A flight result is
/// only ever used while this scope is still current. Generation moving,
/// own PN/LID changing under the same generation, or the connection
/// signal firing each stop the original send with the stale-connection
/// error. Only a genuinely new send captures a fresh scope.
#[derive(Clone)]
pub(crate) struct ColdLidScope {
    generation: u64,
    account_revision: u64,
    account_pn: Option<Jid>,
    account_lid: Option<Jid>,
    shutdown: wacore::runtime::ShutdownSignal,
}

/// Borrowed branch scope: identity fields reference the device snapshot
/// the send already read, so capturing and validating it clones no
/// Jids on the warm path. Owned keys materialize only on a cache miss,
/// at flight claim and at learn time.
struct ColdLidScopeRef<'a> {
    generation: u64,
    account_revision: u64,
    account_pn: Option<&'a Jid>,
    account_lid: Option<&'a Jid>,
    shutdown: wacore::runtime::ShutdownSignal,
}

/// Admission token for one synchronous migration mutation. `Scoped`
/// holds the published snapshot against the next paired-identity
/// publication until the mutation lands; `Unscoped` is the unrelated
/// learning path, which has no account scope to retire.
pub(crate) enum ColdLidAdmission<'a> {
    Unscoped,
    Scoped {
        _snapshot: crate::store::persistence_manager::PublishedSnapshot<'a>,
    },
}

impl ColdLidScopeRef<'_> {
    fn to_owned(&self) -> ColdLidScope {
        ColdLidScope {
            generation: self.generation,
            account_revision: self.account_revision,
            account_pn: self.account_pn.map(|jid| jid.to_non_ad()),
            account_lid: self.account_lid.map(|jid| jid.to_non_ad()),
            shutdown: self.shutdown.clone(),
        }
    }
}

/// Output of the synchronous pre-routing audience preparation:
/// the shared encode when present, the retry payload bytes, and
/// the atomically reserved base permit.
struct GroupAudienceReservation {
    shared_content: Option<std::sync::Arc<Vec<u8>>>,
    retry_payload: Option<std::sync::Arc<Vec<u8>>>,
    audience_permit: Option<crate::retry::AudiencePermit>,
}

impl Client {
    pub(crate) fn new_message_id_at(&self, sent_at: SendInstant) -> crate::MessageId {
        let device = self.persistence_manager.get_device_snapshot();
        wacore::request::RequestUtils::typed_message_id_at(
            device.pn.as_ref(),
            sent_at.unix_secs_u64(),
        )
    }

    /// Canonical send entry point. All content shortcuts use this implementation.
    ///
    /// Newsletter content remains plaintext; status uses the dedicated facade.
    pub fn send(
        &self,
        request: SendRequest,
    ) -> impl Future<Output = Result<SendResult, SendError>> + '_ {
        use futures::FutureExt as _;

        // Reuse the request's space once polling moves it into the boxed send.
        futures::future::lazy(move |_| self.box_message_send(request)).flatten()
    }

    fn box_message_send(
        &self,
        request: SendRequest,
    ) -> wacore::runtime::BoxFuture<'_, Result<SendResult, SendError>> {
        let SendRequest {
            to,
            message,
            options,
        } = request;
        // Plaintext sends never allocate room for the encrypted pipeline.
        if to.is_newsletter() {
            Box::pin(self.send_newsletter_message_inner(to, message, options))
        } else {
            Box::pin(self.send_encrypted_message_inner(to, message, options, None))
        }
    }

    /// Send a message to a user, group, or newsletter with default options.
    /// For configurable sends use [`Self::send`] with [`SendRequest`].
    ///
    /// Newsletter messages are sent as plaintext (no E2E encryption).
    /// For status/story updates use [`Client::status()`] instead.
    pub fn send_message(
        &self,
        to: impl Into<Jid>,
        message: wa::Message,
    ) -> impl Future<Output = Result<SendResult, SendError>> + '_ {
        self.send(SendRequest::from_owned(to.into(), message))
    }

    /// Plain-text convenience over [`Client::send_message`].
    pub fn send_text(
        &self,
        to: impl Into<Jid>,
        text: impl Into<String>,
    ) -> impl Future<Output = Result<SendResult, SendError>> + '_ {
        use wacore::proto_helpers::MessageBuilderExt;
        self.send(SendRequest::from_owned(to.into(), wa::Message::text(text)))
    }

    /// Forward an existing message to a chat.
    ///
    /// Builds a forward-ready copy of `message` (sets `is_forwarded`, bumps the
    /// forwarding score, strips the reply/quote chain, and drops the source
    /// `message_secret`) via
    /// [`MessageExt::prepare_for_forward`](wacore::proto_helpers::MessageExt::prepare_for_forward),
    /// then sends it.
    /// `message` may be a received body or a wrapper (ephemeral/view-once); the
    /// inner content is unwrapped before forwarding. Existing media is relayed
    /// from the same CDN blob rather than re-uploaded.
    pub fn forward_message(
        &self,
        to: impl Into<Jid>,
        message: &wa::Message,
    ) -> impl Future<Output = Result<SendResult, SendError>> + '_ {
        use wacore::proto_helpers::MessageExt;
        self.send(SendRequest::from_owned(
            to.into(),
            message.get_base_message().prepare_for_forward(),
        ))
    }

    // Fixture adapter for pre-existing directed send controls. Production and
    // external hosts use only the canonical request or the default shortcuts.
    #[cfg(test)]
    fn send_message_with_options(
        &self,
        to: impl Into<Jid>,
        message: wa::Message,
        options: SendOptions,
    ) -> impl Future<Output = Result<SendResult, SendError>> + '_ {
        self.send(SendRequest::from_owned(to.into(), message).with_options(options))
    }

    pub(crate) async fn send_creation_message(
        &self,
        to: &Jid,
        message: wa::Message,
    ) -> Result<(SendResult, Jid), SendError> {
        // These references address E2E creations. Raw newsletter publication
        // remains available through send_message and the newsletter facade.
        if to.is_newsletter() || to.is_broadcast_list() || to.is_status_broadcast() {
            return Err(SendError::InvalidRequest(
                crate::error::InvalidSendRequest::WrongChatKind {
                    operation: "creation",
                    jid: Some(to.clone()),
                    required: crate::error::ChatRequirement::E2eChat,
                },
            ));
        }
        let mut creator = None;
        let result = Box::pin(self.send_encrypted_message_inner(
            to.clone(),
            std::sync::Arc::new(message),
            SendOptions::default(),
            Some(&mut creator),
        ))
        .await?;
        let creator = creator.ok_or_else(|| {
            SendError::InvalidRequest(crate::error::InvalidSendRequest::MissingMaterial(
                crate::error::MissingMaterial::SenderIdentity,
            ))
        })?;
        Ok((result, creator.to_non_ad()))
    }

    fn begin_message_send(
        &self,
        to: &Jid,
        message: &mut std::sync::Arc<wa::Message>,
        options: &mut SendOptions,
    ) -> Result<(wacore::telemetry::Timer, SendInstant, crate::MessageId), SendError> {
        #[cfg(feature = "tracing")]
        self.record_identity_on_span(&tracing::Span::current());

        validate_extra_stanza_nodes(&options.extra_stanza_nodes)?;
        let timer = wacore::telemetry::timer(wacore::telemetry::SEND_DURATION);
        self.stats.record_message_sent();
        wacore::telemetry::send(match to.server {
            Server::Group => "group",
            Server::Broadcast => "status",
            Server::Newsletter => "newsletter",
            _ => "dm",
        });
        if let Some(exp) = options.ephemeral_expiration
            && exp > 0
        {
            use wacore::proto_helpers::MessageExt;
            if !std::sync::Arc::make_mut(message).set_ephemeral_expiration(exp) {
                // Bare `conversation` messages have no contextInfo field.
                log::warn!("Could not set contextInfo.expiration on this message type");
            }
        }

        let sent_at = SendInstant::from_runtime(&self.runtime);
        let request_id = options
            .message_id
            .take()
            .unwrap_or_else(|| self.new_message_id_at(sent_at));
        Ok((timer, sent_at, request_id))
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.send.message",
            level = "debug",
            skip_all,
            fields(
                to = %to.observe(),
                lid = tracing::field::Empty,
                pn = tracing::field::Empty
            ),
            err(Debug)
        )
    )]
    async fn send_newsletter_message_inner(
        &self,
        to: Jid,
        mut message: std::sync::Arc<wa::Message>,
        mut options: SendOptions,
    ) -> Result<SendResult, SendError> {
        let (_timer, _, request_id) = self.begin_message_send(&to, &mut message, &mut options)?;
        let result_to = to.clone();
        // Matches WA Web's OutMessagePublishNewsletterRequest + ContentType mixins.
        let stanza_type = options
            .stanza_type_override
            .map(StanzaType::as_wire)
            .unwrap_or_else(|| wacore::send::stanza_type_from_message(&message));
        let (_, mut meta_node) = infer_stanza_metadata(&message);
        // Newsletter publication adds contenttype to the poll creation meta.
        // E2E metadata does not carry this newsletter-specific attribute.
        if let Some(poll) = message
            .poll_creation_message_v3
            .as_option()
            .or_else(|| message.poll_creation_message.as_option())
            && let Some(meta) = meta_node.as_mut()
        {
            let content_type =
                if poll.poll_content_type == Some(wa::message::PollContentType::IMAGE) {
                    "image"
                } else {
                    "text"
                };
            meta.attrs.insert("contenttype", content_type);
        }
        let mut plaintext_builder = NodeBuilder::new("plaintext");
        if let Some(mt) = wacore::send::media_type_from_message(&message) {
            plaintext_builder = plaintext_builder.attr("mediatype", mt);
        }
        let mut children = vec![
            plaintext_builder
                .bytes(waproto::codec::message_to_vec(&message))
                .build(),
        ];
        children.extend(meta_node);
        children.extend(options.extra_stanza_nodes);
        let stanza = NodeBuilder::new("message")
            .attr("to", to)
            .attr("type", stanza_type)
            .attr("id", request_id.as_str())
            .children(children)
            .build();
        self.send_node(stanza).await?;
        Ok(SendResult {
            message_id: request_id,
            to: result_to,
            recipient_fanout: None,
            message,
        })
    }

    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(
            name = "wa.send.message",
            level = "debug",
            skip_all,
            fields(
                to = %to.observe(),
                lid = tracing::field::Empty,
                pn = tracing::field::Empty
            ),
            err(Debug)
        )
    )]
    async fn send_encrypted_message_inner(
        &self,
        to: Jid,
        mut message: std::sync::Arc<wa::Message>,
        mut options: SendOptions,
        creation_sender: Option<&mut Option<Jid>>,
    ) -> Result<SendResult, SendError> {
        let (_timer, sent_at, request_id) =
            self.begin_message_send(&to, &mut message, &mut options)?;
        let result_to = to.clone();
        let (edit, inferred_meta) = infer_stanza_metadata(&message);
        let biz = infer_biz_node(&message, sent_at.unix_secs_u64());

        let extra_nodes =
            build_extra_stanza_nodes(&to, inferred_meta, biz, options.extra_stanza_nodes)?;
        // The public send already boxes this frame, so it can hold the pipeline.
        let recipient_fanout = {
            let mut pipeline = std::pin::pin!(self.send_message_impl_inner(
                to,
                &message,
                SendPipelineOptions {
                    sent_at: Some(sent_at),
                    request_id: Some(request_id.as_str()),
                    edit,
                    extra_stanza_nodes: extra_nodes,
                    stanza_type: options.stanza_type_override,
                    group_metadata_freshness: options.group_metadata_freshness,
                    device_freshness: options.device_freshness,
                    creation_sender,
                    ..Default::default()
                },
            ));
            std::future::poll_fn(move |cx| poll_send_pipeline(pipeline.as_mut(), cx)).await?
        };
        Ok(SendResult {
            message_id: request_id,
            to: result_to,
            recipient_fanout,
            message,
        })
    }

    /// Send a status/story update using sender-key encryption.
    ///
    /// Status uses LID addressing (matches `WAWebEncryptAndSendStatusMsg`):
    /// LID recipients pass through, PN recipients are resolved to LID via
    /// `Client::get_lid_pn_entry` (cache-aside), and unresolvable recipients
    /// are skipped silently. The resulting `GroupRoutingInfo` carries
    /// `AddressingMode::Lid`; `prepare_group_stanza` signs with `own_lid`
    /// and emits `addressing_mode="lid"` on the stanza. Errors only if no
    /// recipient could be resolved.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.send.status", level = "debug", skip_all, fields(count = recipients.len()), err(Debug)))]
    pub(crate) async fn send_status_message(
        &self,
        message: wa::Message,
        recipients: &[Jid],
        options: crate::features::status::StatusSendOptions,
    ) -> Result<SendResult, SendError> {
        use wacore::client::context::GroupRoutingInfo;
        use wacore_binary::builder::NodeBuilder;
        let topology_generation = self.device_topology.current();

        if recipients.is_empty() {
            return Err(SendError::InvalidRequest(
                crate::error::InvalidSendRequest::EmptyField(
                    crate::error::EmptyField::NoStatusRecipients,
                ),
            ));
        }
        validate_extra_stanza_nodes(&options.extra_stanza_nodes)?;
        let id_override = status_id_override(&message, &options)?.map(str::to_owned);

        // Status posts don't go through send_message_with_options, so count them here.
        let _t = wacore::telemetry::timer(wacore::telemetry::SEND_DURATION);
        self.stats.record_message_sent();
        wacore::telemetry::send("status");

        let to = Jid::status_broadcast();
        let request_id = id_override
            .unwrap_or_else(|| self.generate_message_id_at(self.runtime.wall_time_secs_u64()));

        // Borrow from the held snapshot: no field clones, the Arc keeps it alive.
        let (device_snapshot, revision, sender_revision) = self
            .persistence_manager
            .get_device_snapshot_and_sender_revisions();
        let account_info = &device_snapshot.account;
        let own_jid = device_snapshot.pn.as_ref().ok_or(SendError::NotLoggedIn)?;
        // Status is LID-addressed (matches WA Web post-LID-migration). Without
        // a real device LID we can't sign or fan out correctly; refuse rather
        // than silently emit `addressing_mode="lid"` with a PN sender.
        let own_lid = device_snapshot.lid.as_ref().ok_or_else(|| {
            SendError::InvalidRequest(crate::error::InvalidSendRequest::MissingMaterial(
                crate::error::MissingMaterial::OwnLid,
            ))
        })?;

        let sender = StatusSender {
            phone: own_jid,
            lid: own_lid,
            revision,
        };

        // Fail fast for any JID that isn't a user (PN or LID). Mirrors WA
        // Web's `asUserWidOrThrow` inside `toUserLid`: non-user inputs are a
        // programming bug, not something to silently drop during resolution.
        for jid in recipients {
            if !(jid.is_pn() || jid.is_lid()) {
                return Err(SendError::InvalidRequest(
                    crate::error::InvalidSendRequest::InvalidRecipient {
                        jid: Some(jid.clone()),
                        requirement: crate::error::RecipientRequirement::UserJid,
                    },
                ));
            }
        }

        use futures::StreamExt;
        use std::collections::HashMap;
        // Resolve recipient LIDs concurrently (a status audience can be hundreds of
        // contacts, each a cold-cache DB read). Stream over indices and rebuild
        // `resolved` in order — assemble_status_participants is position-sensitive.
        const STATUS_LID_RESOLVE_CONCURRENCY: usize = 16;
        let resolved_indexed = futures::stream::iter(0..recipients.len())
            .map(|i| async move { (i, self.resolve_recipient_to_lid(&recipients[i]).await) })
            .buffer_unordered(STATUS_LID_RESOLVE_CONCURRENCY);
        futures::pin_mut!(resolved_indexed);
        let mut resolved: Vec<Option<Jid>> = vec![None; recipients.len()];
        let mut lid_to_pn_map: HashMap<wacore_binary::CompactString, Jid> =
            HashMap::with_capacity(recipients.len() + 1);
        while let Some((i, lid)) = resolved_indexed.next().await {
            if let Some(lid_jid) = lid {
                if recipients[i].is_pn() {
                    lid_to_pn_map.insert(lid_jid.user.clone(), recipients[i].to_non_ad());
                }
                resolved[i] = Some(lid_jid);
            }
        }
        lid_to_pn_map.insert(own_lid.user.clone(), own_jid.to_non_ad());

        let participants = wacore::send::assemble_status_participants(resolved, own_lid)?;
        let mut group_info =
            GroupRoutingInfo::with_lid_to_pn_map(participants, AddressingMode::Lid, lid_to_pn_map);

        // One encode feeds retry cache and wire; mci-hoist re-encodes (folded context).
        let shared_content = message
            .message_context_info
            .is_unset()
            .then(|| std::sync::Arc::new(waproto::codec::message_to_vec(&message)));

        let device_store_arc = self.persistence_manager.clone();
        let to_str = to.to_string();
        let distribution_guard = self.group_distribution_lock_bounded(&to).await?;
        sender.ensure_current(self)?;

        let (force_skdm, expected_chain) = {
            use wacore::libsignal::store::sender_key_name::SenderKeyName;
            // Sender key name tracks the addressing mode of the group stanza.
            // Since status now uses LID addressing (see send_status_message
            // header), the key is stored under own_lid, matching the address
            // prepare_group_stanza derives internally.
            let sender_address = own_lid.to_protocol_address();
            let sender_key_name = SenderKeyName::from_parts(&to_str, sender_address.as_str());

            let record = self
                .signal_cache
                .get_sender_key(&sender_key_name, &*device_snapshot.backend)
                .await?;
            let chain_identity = record
                .as_deref()
                .and_then(wacore::send::SenderChainIdentity::from_record);
            if chain_identity.is_none() {
                self.reset_sender_key_device_tracking(&to_str).await?;
            }
            (chain_identity.is_none(), chain_identity)
        };

        let mut store_adapter = self.signal_adapter_from(device_store_arc.clone());
        let mut stores = store_adapter.as_signal_stores();

        // Determine which devices need SKDM using the unified per-device map.
        // Status keeps the prior phash behavior, so we drop the full device set
        // and only use the SKDM-target subset.
        let skdm_target_devices =
            if !force_skdm || options.device_freshness == crate::cache::Freshness::Refresh {
                let scope = crate::usync::ColdFetchScope::capture(self);
                let mut targets = std::pin::pin!(async {
                    let devices = crate::usync::race_scope_shutdown(
                        &scope,
                        self.resolve_status_skdm_targets(
                            &to_str,
                            &group_info,
                            sender,
                            options.device_freshness,
                            force_skdm,
                        ),
                    )
                    .await??;
                    scope.ensure_current(self)?;
                    Ok(devices)
                });
                self.race_group_sender_retirement(sender_revision, targets.as_mut())
                    .await?
            } else {
                None
            };

        sender.ensure_current(self)?;
        // prepare_group_stanza and ensure_status_participants both read the
        // participant list and expect self present. Done after SKDM resolution
        // to preserve the prior ordering (resolve ran without self appended).
        let own_status_base = own_lid.to_non_ad();
        if !includes_sender(&group_info.participants, &own_status_base) {
            group_info.participants.push(own_status_base);
        }

        // `<meta status_setting>` describes the POSTER's privacy on their own
        // status. Reactions go through WA Web's addon path and never visit
        // `WAWebEncryptAndSendStatusMsg`; attaching the meta on a reaction
        // gets the stanza NACK'd with 479 (SmaxInvalid). Revokes also skip it.
        let mut extra_stanza_nodes = options.extra_stanza_nodes;
        if wacore::send::status_carries_privacy_meta(&message) {
            extra_stanza_nodes.push(
                NodeBuilder::new("meta")
                    .attr("status_setting", options.privacy.as_str())
                    .build(),
            );
        }

        let prepared = match wacore::send::prepare_group_stanza_with_expected_chain(
            &*self.runtime,
            &mut stores,
            self,
            wacore::send::GroupStanzaRequest {
                group: &group_info,
                own_jid,
                own_lid,
                account: account_info.as_deref(),
                to: &to,
                message: &message,
                message_id: &request_id,
                force_distribution: force_skdm,
                distribution_targets: skdm_target_devices,
                distribution_policy: wacore::send::SenderKeyDistributionPolicy::PrimaryRequired,
                phash_devices: None,
                edit: None,
                extra_nodes: &extra_stanza_nodes,
                pre_encoded: shared_content.as_deref().map(Vec::as_slice),
            },
            (!force_skdm).then_some(expected_chain).flatten(),
        )
        .await
        {
            Ok(prepared) => prepared,
            Err(e) => {
                if let Some(SignalProtocolError::NoSenderKeyState(_)) = e.signal_error() {
                    log::warn!("No sender key for status broadcast, forcing distribution.");

                    self.reset_sender_key_device_tracking(&to_str).await?;

                    let mut store_adapter_retry =
                        self.signal_adapter_from(device_store_arc.clone());
                    let mut stores_retry = store_adapter_retry.as_signal_stores();

                    match wacore::send::prepare_group_stanza(
                        &*self.runtime,
                        &mut stores_retry,
                        self,
                        wacore::send::GroupStanzaRequest {
                            group: &group_info,
                            own_jid,
                            own_lid,
                            account: account_info.as_deref(),
                            to: &to,
                            message: &message,
                            message_id: &request_id,
                            force_distribution: true,
                            distribution_targets: None,
                            distribution_policy:
                                wacore::send::SenderKeyDistributionPolicy::PrimaryRequired,
                            phash_devices: None,
                            edit: None,
                            extra_nodes: &extra_stanza_nodes,
                            pre_encoded: shared_content.as_deref().map(Vec::as_slice),
                        },
                    )
                    .await
                    {
                        Ok(prepared) => prepared,
                        Err(retry_error) => {
                            drop(distribution_guard);
                            self.invalidate_stale_after_distribution_failure(&retry_error)
                                .await;
                            return Err(retry_error.into());
                        }
                    }
                } else {
                    drop(distribution_guard);
                    self.invalidate_stale_after_distribution_failure(&e).await;
                    return Err(e.into());
                }
            }
        };

        let stanza = self
            .ensure_status_participants(prepared.node, &group_info)
            .await?;

        // Gate the stanza on the sender-key ratchet advance being durable
        // (same rule as the DM/group send path); a failure aborts the send.
        let pending_stanza =
            wacore::session_engine::publication::PreparedSignal::new(stanza).begin_commit();
        let confirmation = self
            .confirm_signal_state_pre_wire_for_group(&to, &prepared.sender_identity)
            .await?;
        let stanza = pending_stanza.confirm(confirmation).into_payload();

        // Status carries no phash; the ack itself settles the SKDM marking.
        // Registered before the write so an ack racing send_node is not
        // missed, and only when this stanza distributes, so a warm send
        // retains no waiter.
        // Read under the distribution guard, so the chain captured here is
        // the one this stanza distributed; without it there is nothing safe
        // to mark later and the recipients simply stay cold.
        let distributed_chain = if prepared.skdm_devices.is_empty() {
            None
        } else {
            self.own_sender_chain(&to_str, own_lid).await
        };
        let awaiting_skdm_ack = distributed_chain.is_some();
        if let Some(chain) = distributed_chain
            && !self.register_status_skdm_waiter(
                &request_id,
                prepared.skdm_devices,
                chain,
                topology_generation,
                std::sync::Arc::new(group_info),
            )
        {
            return Err(SendError::InvalidRequest(
                crate::error::InvalidSendRequest::InvalidArgument(
                    crate::error::InvalidArgument::MessageIdAlreadyPendingAck,
                ),
            ));
        }
        // Published only once the id is reserved: a rejected duplicate must
        // not replace the pending send's retry record.
        self.add_recent_message(&to, &request_id, &message, shared_content.clone())
            .await;

        let sent = match sender.ensure_current(self) {
            Ok(()) => self.send_node(stanza).await.map_err(SendError::from),
            Err(error) => Err(error.into()),
        };
        if let Err(error) = sent {
            if awaiting_skdm_ack {
                self.response_waiters_guard().remove(&request_id);
            }
            return Err(error);
        }
        drop(distribution_guard);

        for user in &prepared.stale_device_users {
            self.invalidate_device_cache(user).await;
        }

        Ok(SendResult {
            message_id: crate::MessageId::try_from(request_id)?,
            to,
            recipient_fanout: None,
            message: std::sync::Arc::new(message),
        })
    }

    /// Resolve the group's device set for a warm/partial send. Returns
    /// `None` when device resolution fails (caller falls back to the full
    /// `force_skdm` path), otherwise `Some((all_devices, needs_skdm))` where
    /// `all_devices` is the complete resolved set (feeds the phash) and
    /// `needs_skdm` is the subset still missing the sender key (feeds SKDM
    /// distribution). `needs_skdm` may be empty (fully warm send).
    ///
    /// For LID mode, uses `group_info.phone_jid_for_lid_user` to query devices
    /// via PN when available (LID usync is unreliable for own JID), then
    /// converts the result back to LID. Same fallback as `prepare_group_stanza`.
    /// Load (or lazily build) the per-group sender-key device map.
    ///
    /// Atomic get-or-init: if another task invalidated the cache during our
    /// DB read, get_or_init's single-flight guarantee means the stale data
    /// won't be inserted — the invalidation wins and the next caller re-inits.
    pub(crate) async fn skdm_device_map(
        &self,
        group_jid: &str,
    ) -> std::sync::Arc<crate::sender_key_device_cache::SenderKeyDeviceMap> {
        use crate::sender_key_device_cache::SenderKeyDeviceMap;
        let pm = self.persistence_manager.clone();
        let map = self
            .sender_key_device_cache
            .get_or_init(group_jid, async {
                let db_rows = pm
                    .get_sender_key_devices(group_jid)
                    .await
                    .unwrap_or_else(|e| {
                        log::warn!(
                            "Failed to read sender key devices for {}: {:?}",
                            ObservedJid::from(group_jid),
                            e
                        );
                        vec![]
                    });
                std::sync::Arc::new(SenderKeyDeviceMap::from_db_rows(&db_rows))
            })
            .await;
        // A pending cold cleanup outranks the rows this map loaded
        // from: storage still calls the failed device warm, and the
        // next send must redistribute to it regardless.
        self.apply_pending_sender_key_cold(group_jid, &map);
        map
    }

    /// Filter the resolved device set down to the subset still needing SKDM.
    ///
    /// No empty-cache early-exit: WA Web iterates an empty `senderKey` Map
    /// as `false` per participant, so the filter must run unconditionally.
    pub(crate) fn filter_skdm_targets(
        &self,
        group_jid: &str,
        all_devices: &[Jid],
        cached_map: &crate::sender_key_device_cache::SenderKeyDeviceMap,
        own_sending_jid: &Jid,
    ) -> Vec<Jid> {
        let mut is_warm = cached_map.consecutive_warm_device_lookup();
        let needs_skdm: Vec<Jid> = all_devices
            .iter()
            .filter(|device| {
                if device.is_hosted() {
                    return false;
                }
                if crate::retry::same_user_device(device, own_sending_jid) {
                    return false;
                }
                // WA Web parity (ParticipantStore.js skDistribList): a device is
                // warm only when it AND its primary (device 0) hold the key, so a
                // forgotten primary redistributes the whole user while a forgotten
                // companion redistributes only itself.
                !is_warm(&device.user, device.device)
            })
            .cloned()
            .collect();

        log::debug!(
            "Resolved {} devices ({} need SKDM) for {}",
            all_devices.len(),
            needs_skdm.len(),
            ObservedJid::from(group_jid)
        );
        needs_skdm
    }

    async fn resolve_status_sender_devices(
        &self,
        sender: StatusSender<'_>,
    ) -> Result<Vec<Jid>, crate::usync::DeviceSyncError> {
        sender.ensure_current(self)?;
        let StatusSender {
            lid,
            phone,
            revision,
        } = sender;
        if self
            .paired_device_registry_keys(&lid.user, Some(lid.server))
            .is_some()
            && let (Some(devices), _) = self.get_devices_from_registry_checked(lid).await?
        {
            return Ok(devices);
        }
        if let Some(devices) = self.get_native_devices_from_registry(lid).await {
            return Ok(devices);
        }
        let require_sender_pair = async || -> Result<(), crate::usync::DeviceSyncError> {
            match self.pair_verdict(&phone.user, &lid.user).await {
                crate::client::PairVerdict::Current | crate::client::PairVerdict::Absent => Ok(()),
                _ => Err(
                    crate::usync::DeviceSyncErrorKind::PrimaryIdentityRetiredBeforePublication
                        .into(),
                ),
            }
        };
        let devices = match self.get_native_devices_from_registry(phone).await {
            Some(devices) => devices,
            None => {
                require_sender_pair().await?;
                self.fetch_status_devices_for_paired_sender(
                    lid,
                    phone,
                    revision,
                    vec![phone.to_non_ad()],
                    crate::cache::Freshness::CachePreferred,
                )
                .await?
            }
        };
        require_sender_pair().await?;
        Ok(devices
            .into_iter()
            .filter(|device| {
                !device.is_hosted()
                    && (device.is_same_chat_as(phone) || device.is_same_chat_as(lid))
            })
            .map(|device| lid.with_device(device.device))
            .collect())
    }

    /// SKDM target resolution for the status path, whose `GroupRoutingInfo` is built
    /// fresh per send (no stable identity to memoize against).
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.send.resolve_skdm_targets", level = "debug", skip_all, fields(group = %ObservedJid::from(group_jid))))]
    async fn resolve_status_skdm_targets(
        &self,
        group_jid: &str,
        group_info: &wacore::client::context::GroupRoutingInfo,
        sender: StatusSender<'_>,
        freshness: crate::cache::Freshness,
        force_distribution: bool,
    ) -> Result<Option<Vec<Jid>>, crate::usync::DeviceSyncError> {
        let own_sending_jid = sender.lid;
        let cached_map = if force_distribution {
            None
        } else {
            Some(self.skdm_device_map(group_jid).await)
        };

        let is_lid_mode = group_info.addressing_mode == AddressingMode::Lid;
        let bound_phone = is_lid_mode
            .then(|| group_info.phone_jid_for_lid_user(&own_sending_jid.user))
            .flatten()
            .map(|_| sender.phone);
        if bound_phone.is_some() {
            sender.ensure_current(self)?;
        }
        let own_phone =
            bound_phone.filter(|_| freshness == crate::cache::Freshness::CachePreferred);
        let jids_to_resolve: Vec<Jid> = group_info
            .participants
            .iter()
            .filter(|jid| own_phone.is_none() || !jid.is_same_chat_as(own_sending_jid))
            .map(|jid| {
                if is_lid_mode
                    && jid.is_lid()
                    && let Some(pn) = group_info.phone_jid_for_lid_user(&jid.user)
                {
                    return pn.to_non_ad();
                }
                jid.to_non_ad()
            })
            .collect();

        let resolved = match freshness {
            crate::cache::Freshness::CachePreferred => {
                self.get_user_devices_owned(jids_to_resolve).await
            }
            crate::cache::Freshness::Refresh => match bound_phone {
                Some(phone) => {
                    self.fetch_status_devices_for_paired_sender(
                        own_sending_jid,
                        phone,
                        sender.revision,
                        jids_to_resolve,
                        freshness,
                    )
                    .await
                }
                None => self.refresh_user_devices(jids_to_resolve).await,
            },
        };
        let targets = match resolved {
            Ok(mut devices) => {
                if own_phone.is_some() {
                    devices.extend(self.resolve_status_sender_devices(sender).await?);
                }
                if is_lid_mode {
                    let (converted, _, unknown) = self
                        .phone_devices_into_current_group_lids(group_info, devices)
                        .await?;
                    devices = self
                        .convert_unknown_status_devices(group_info, converted, unknown)
                        .await?;
                    let audience: std::collections::HashSet<_> = group_info
                        .participants
                        .iter()
                        .filter(|participant| participant.server.is_lid_family())
                        .map(|participant| participant.user.as_str())
                        .collect();
                    if devices
                        .iter()
                        .filter(|device| !device.is_hosted())
                        .any(|device| {
                            !device.server.is_lid_family()
                                || (device.user != own_sending_jid.user
                                    && !audience.contains(device.user.as_str()))
                        })
                    {
                        return Err(crate::usync::DeviceSyncErrorKind::PrimaryIdentityRetiredBeforePublication.into());
                    }
                }
                if force_distribution {
                    wacore::send::retain_skdm_distribution_targets(&mut devices, own_sending_jid);
                } else if let Some(cached_map) = cached_map {
                    devices.retain(|device| {
                        !(device.is_hosted()
                            || crate::retry::same_user_device(device, own_sending_jid)
                            || cached_map.device_and_primary_warm(&device.user, device.device))
                    });
                }
                log::debug!(
                    "Resolved {} status devices needing SKDM for {}",
                    devices.len(),
                    ObservedJid::from(group_jid)
                );
                Ok(Some(devices))
            }
            Err(error) if freshness == crate::cache::Freshness::CachePreferred => {
                log::warn!(
                    "Failed to resolve devices for SKDM check in {}: {:?}",
                    ObservedJid::from(group_jid),
                    error
                );
                Ok(None)
            }
            Err(error) => Err(error),
        };
        if bound_phone.is_some() {
            sender.ensure_current(self)?;
        }
        targets
    }

    /// SKDM target resolution for cached-group sends: the full device set
    /// comes from the per-group memo (`resolve_group_devices_memoized`), so a
    /// warm repeat send skips the per-member registry fan-out entirely.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.send.resolve_skdm_targets_memoized", level = "debug", skip_all, fields(group = %ObservedJid::from(group_jid))))]
    pub(crate) async fn resolve_skdm_targets_memoized(
        &self,
        group: &Jid,
        group_jid: &str,
        group_info: &std::sync::Arc<wacore::client::context::GroupRoutingInfo>,
        own_sending_jid: &Jid,
    ) -> Option<(std::sync::Arc<wacore::send::ResolvedGroupDevices>, Vec<Jid>)> {
        use crate::client::SkdmTargetsMemoOutcome as Outcome;
        let cached_map = self.skdm_device_map(group_jid).await;
        match self
            .resolve_group_devices_memoized(group, group_info, own_sending_jid)
            .await
        {
            Ok(all_devices) => {
                // Load after the resolve await (so a cold flip during it is
                // visible to the hit check below) but BEFORE the filter: a
                // flip racing the filter stamps the inserted memo as already
                // stale (its stored generation lags the map's), so the next
                // read re-runs it. A flip after this load and before the send
                // is the same bounded one-send window the unmemoized filter
                // has, recovered by the retry-receipt resend.
                let cached_map_gen = cached_map.generation();
                // Skip the O(devices) filter_skdm_targets scan when the same
                // (devices, sender-key-map) Arc pair, generation AND sending
                // identity were already warm, reusing the memoized targets
                // (empty, or the own devices that re-receive their SKDM every
                // send). The devices Arc swaps on membership change; the
                // cached-map Arc swaps on a warm-mark invalidation; the
                // generation catches an in-place cold flip that keeps the
                // same Arc; the memoized needs are a pure function of that
                // identity.
                if !self.device_memos_enabled {
                    self.device_memo_counters
                        .record_skdm_targets(Outcome::Bypassed);
                } else {
                    // Recorded on the deciding branch, and the entry is never
                    // moved out of the `Some` arm: it is an owned clone of a
                    // five-field tuple carrying a `Jid` and a `Vec<Jid>`, so
                    // shuffling it around to classify first is not free.
                    match self.skdm_warm_memo.get(group).await {
                        Some(memo) => {
                            match skdm_memo_entry_stale_term(
                                &memo,
                                &all_devices,
                                &cached_map,
                                cached_map_gen,
                                own_sending_jid,
                            ) {
                                None => {
                                    self.device_memo_counters.record_skdm_targets(Outcome::Hit);
                                    // `Cache::get` already cloned the stored
                                    // slice, and that clone is exact, so
                                    // reclaiming it as a `Vec` reuses its
                                    // buffer instead of adding a second one.
                                    // The hit still pays that one clone —
                                    // same as the `Vec` this replaced; what
                                    // the boxed form buys is retention, not a
                                    // cheaper hit.
                                    return Some((all_devices, memo.4.into_vec()));
                                }
                                Some(term) => self.device_memo_counters.record_skdm_targets(term),
                            }
                        }
                        None => self
                            .device_memo_counters
                            .record_skdm_targets(Outcome::MissAbsent),
                    }
                }
                let needs_skdm = self.filter_skdm_targets(
                    group_jid,
                    all_devices.devices(),
                    &cached_map,
                    own_sending_jid,
                );
                // Still inside the `device_memos_enabled` guard, and still
                // short-circuiting: a client with store-backed caches must not
                // pay the snapshot read for a memo it will never write.
                if self.device_memos_enabled {
                    let memoizable = needs_skdm.is_empty() || {
                        let snapshot = self.persistence_manager.get_device_snapshot();
                        skdm_needs_only_own_devices(
                            &needs_skdm,
                            snapshot.pn.as_ref(),
                            snapshot.lid.as_ref(),
                        )
                    };
                    if memoizable {
                        self.skdm_warm_memo
                            .insert(
                                group.clone(),
                                (
                                    std::sync::Arc::downgrade(&all_devices),
                                    std::sync::Arc::downgrade(&cached_map),
                                    cached_map_gen,
                                    own_sending_jid.clone(),
                                    // Frozen only here, on the one path that
                                    // retains it: what the filter returns
                                    // carries the growth capacity of a scan
                                    // over every device, and the entry keeps
                                    // it for the life of the group. Built
                                    // straight from the slice, so storing
                                    // costs the one exact allocation a
                                    // `Vec` clone would have cost anyway —
                                    // and the send keeps its own `Vec`
                                    // untouched.
                                    Box::from(needs_skdm.as_slice()),
                                ),
                            )
                            .await;
                    } else {
                        // Nothing stored, so the next call cannot hit. Any
                        // stale entry is deliberately left in place rather
                        // than cleared: it can never become valid again (the
                        // map generation only moves forward, and the `Weak`
                        // keeps the old device allocation alive so no
                        // `ptr::eq` can spuriously match), so removing it
                        // would buy a cache write and change nothing.
                        self.device_memo_counters.record_skdm_not_stored();
                    }
                }
                Some((all_devices, needs_skdm))
            }
            Err(e) => {
                // Recorded so `SkdmTargetsMemoStats::calls()` really is one
                // per call: a client failing here would otherwise report a
                // healthy hit rate over a denominator that quietly shrank.
                self.device_memo_counters
                    .record_skdm_targets(Outcome::ResolveFailed);
                log::warn!(
                    "Failed to resolve devices for SKDM check in {}: {:?}",
                    ObservedJid::from(group_jid),
                    e
                );
                None
            }
        }
    }

    /// Update sender key device tracking after a successful group/status send.
    ///
    /// Called after `send_node()` writes the stanza, before its ack: a 420/421
    /// nack undoes the marking (WA Web never marks on those acks).
    /// On full distribution, clears old state and marks the provided device list.
    /// On partial, marks only the specific SKDM recipients.
    ///
    /// The `all_resolved_devices` parameter carries the exact device list resolved
    /// for the stanza, avoiding a redundant `resolve_devices` call and preventing
    /// the clear-then-fail race where a transient resolver failure leaves the map empty.
    /// A distribution failure that named stale (406) users must still
    /// invalidate them, or the next send resolves the same dead primary and
    /// fails the same way. The success path does this from
    /// `PreparedGroupStanza::stale_device_users`; the typed failure carries
    /// the same list for exactly this.
    async fn invalidate_stale_after_distribution_failure(
        &self,
        error: &wacore::send::GroupStanzaError,
    ) {
        if let wacore::send::GroupStanzaError::RequiredDistribution(failure) = error {
            for user in failure.stale_device_users() {
                self.invalidate_device_cache(user).await;
            }
        }
    }

    /// Mark devices as `has_key=true` after successful SKDM distribution.
    ///
    /// Excludes our own devices (`exclude_own_devices=true`), mirroring WA Web's
    /// `ParticipantStore` helper, which guards every `markHasSenderKey` mutation
    /// with `!isMeDevice`. Own companions are therefore never memoized as warm, so
    /// `filter_skdm_targets` re-distributes their SKDM on every send — the same
    /// reason WA Web can't orphan its own companions. Marking them here instead
    /// would be one-directional: the retry-receipt forget path also excludes own
    /// devices (to stop an inbound retry tearing down our own session), so an own
    /// companion whose one SKDM encryption failed could never be re-sent one.
    /// One touched-set candidate per recipient user, in first-seen
    /// order, plus the candidate index each device maps to. Every
    /// alias rides along (group-info mappings, then the LID-PN cache)
    /// so a topology touch under either namespace marks the user.
    #[inline(never)]
    async fn marking_candidates(
        &self,
        devices: &[Jid],
        group_info: Option<&wacore::client::context::GroupRoutingInfo>,
    ) -> (Vec<crate::client::member_index::MemberIndex>, Vec<usize>) {
        let mut candidate_users: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        let mut device_candidates: Vec<usize> = Vec::with_capacity(devices.len());
        let mut builders: Vec<crate::client::member_index::MemberIndexBuilder> = Vec::new();
        for device in devices {
            let candidate = *candidate_users
                .entry(device.user.as_str())
                .or_insert_with(|| {
                    builders.push(crate::client::member_index::MemberIndex::builder(3));
                    builders.len() - 1
                });
            device_candidates.push(candidate);
            let members = &mut builders[candidate];
            members.insert(&device.user);
            if let Some(pn) = group_info.and_then(|info| info.phone_jid_for_lid_user(&device.user))
            {
                members.insert(&pn.user);
            }
            if let Some(lid) =
                group_info.and_then(|info| info.lid_user_for_phone_user(&device.user))
            {
                members.insert(lid);
            }
            if device.is_lid()
                && let Some(alias) = self.lid_pn_cache.get_phone_number(&device.user).await
            {
                members.insert(&alias);
            } else if !device.is_lid()
                && let Some(alias) = self.lid_pn_cache.get_current_lid(&device.user).await
            {
                members.insert(&alias);
            }
        }
        let candidates = builders
            .into_iter()
            .map(|builder| builder.build())
            .collect();
        (candidates, device_candidates)
    }

    #[cfg(test)]
    pub(crate) async fn update_sender_key_devices(
        &self,
        group_jid: &str,
        devices: &[Jid],
        topology_generation: u64,
        group_info: Option<std::sync::Arc<wacore::client::context::GroupRoutingInfo>>,
    ) {
        let mut guard = None;
        self.update_sender_key_devices_inner(
            group_jid,
            devices,
            MarkingPassRequest {
                topology_generation,
                group_info,
                record: false,
                sender: None,
                ownership: MarkingOwnership::Inline,
            },
            &mut guard,
        )
        .await;
    }

    /// Marking pass under the caller's distribution guard. The guard
    /// slot is lent to the pass so cancellation transfers the lane
    /// to the detached reconciliation instead of releasing it.
    #[inline(never)]
    pub(crate) async fn update_sender_key_devices_guarded(
        &self,
        group_jid: &str,
        devices: &[Jid],
        topology_generation: u64,
        group_info: Option<std::sync::Arc<wacore::client::context::GroupRoutingInfo>>,
        sender: Option<&Jid>,
        distribution_guard: &mut Option<async_lock::MutexGuardArc<()>>,
    ) {
        self.update_sender_key_devices_inner(
            group_jid,
            devices,
            MarkingPassRequest {
                topology_generation,
                group_info,
                record: false,
                sender,
                ownership: MarkingOwnership::Owned,
            },
            distribution_guard,
        )
        .await;
    }

    /// Settle the pending debts one marking outcome proves gone.
    /// A committed warm mark settles only this pass's reconciling
    /// debt: owed cleanup from an earlier rejection stays until a
    /// cold write or an acked replacement delivery, because this
    /// stanza can still be nacked and un-marked, and firing the
    /// older waiter now would restore a wire whose retry skips the
    /// SKDM that nack removes. The touched subset a corrective
    /// cold write already confirmed settles fully; a rotation
    /// cleared every mark, so it settles fully too. An uncertain
    /// outcome converts the pass's devices to owed cold cleanup.
    #[inline(never)]
    fn settle_marking_outcome(
        &self,
        group_jid: &str,
        devices: &[Jid],
        outcome: &MarkingOutcome,
        chain: Option<wacore::send::SenderChainIdentity>,
    ) {
        match outcome {
            MarkingOutcome::Committed => {
                self.clear_sender_key_reconciling(group_jid, devices);
            }
            MarkingOutcome::CommittedFiltered(marked) => {
                let touched: Vec<Jid> = devices
                    .iter()
                    .filter(|device| !marked.contains(device))
                    .cloned()
                    .collect();
                self.confirm_sender_key_cold(group_jid, &touched);
                self.clear_sender_key_reconciling(group_jid, marked);
            }
            MarkingOutcome::Cleared => {
                self.confirm_sender_key_cold(group_jid, devices);
            }
            MarkingOutcome::Uncertain => {
                self.pend_sender_key_cold(
                    group_jid,
                    devices,
                    self.connection_generation
                        .load(std::sync::atomic::Ordering::Acquire),
                    None,
                    chain,
                );
            }
        }
    }

    /// Phase 3 of a marking pass: reconcile topology changes that
    /// landed while the warm write was in flight. Runs with no
    /// registry guard held across the alias lookup or the corrective
    /// cold write, so a parked corrective write cannot stall other
    /// groups' markings; the caller still holds the per-group
    /// distribution guard throughout. A touch landing after the
    /// touched-set computation below is a post-decision touch (the
    /// same class as one landing after the write in the old
    /// registry-held ordering) and redistributes next send.
    #[inline(never)]
    fn reconcile_sender_key_marking<'a>(
        &'a self,
        group_jid: &'a str,
        devices_to_mark: &'a [Jid],
        snapshot_generation: u64,
        group_info: Option<&'a wacore::client::context::GroupRoutingInfo>,
    ) -> wacore::runtime::BoxFuture<'a, MarkingOutcome> {
        Box::pin(async move {
            if self.device_topology.current() == snapshot_generation {
                return MarkingOutcome::Committed;
            }
            let (candidates, device_candidates) =
                self.marking_candidates(devices_to_mark, group_info).await;
            let touched_devices: Vec<Jid> = match self
                .device_topology
                .touched_since(snapshot_generation, &candidates)
            {
                None => devices_to_mark.to_vec(),
                Some(touched) => {
                    devices_by_touched(devices_to_mark, &device_candidates, &touched, true)
                }
            };
            if touched_devices.is_empty() {
                return MarkingOutcome::Committed;
            }
            match self
                .set_sender_key_status_for_devices(group_jid, &touched_devices, false, true)
                .await
            {
                Ok(()) => MarkingOutcome::CommittedFiltered(
                    devices_to_mark
                        .iter()
                        .filter(|device| !touched_devices.contains(device))
                        .cloned()
                        .collect(),
                ),
                Err(error) => {
                    log::warn!(
                        "Failed to un-mark touched sender key devices for {}: {:?}",
                        ObservedJid::from(group_jid),
                        error
                    );
                    self.sender_key_device_cache.invalidate(group_jid).await;
                    match self.rotate_own_sender_key_state(group_jid).await {
                        Ok(()) => MarkingOutcome::Cleared,
                        Err(rotate_err) => {
                            log::warn!(
                                "Failed to retire group sender keys for {} after delivery-mark failure: {rotate_err}",
                                ObservedJid::from(group_jid)
                            );
                            MarkingOutcome::Uncertain
                        }
                    }
                }
            }
        })
    }

    #[inline(never)]
    async fn update_sender_key_devices_inner(
        &self,
        group_jid: &str,
        devices: &[Jid],
        marking: MarkingPassRequest<'_>,
        distribution_guard: &mut Option<async_lock::MutexGuardArc<()>>,
    ) -> MarkedDevicesState {
        if marking.ownership == MarkingOwnership::Owned
            && !devices.is_empty()
            && let Some(client) = self.self_weak.get().and_then(|weak| weak.upgrade())
        {
            // The pass owns the distribution guard until it
            // settles and hands it back with the outcome; a
            // caller dropped mid-pass leaves both with the
            // detached task, which still observes the warm
            // write's result and retires the key on failure.
            let group_jid = group_jid.to_owned();
            let devices = devices.to_vec();
            let sender = marking.sender.cloned();
            let mut guard = distribution_guard.take();
            let (done_tx, done_rx) = futures::channel::oneshot::channel();
            self.runtime.spawn_detached(Box::pin(async move {
                let state = client
                    .update_sender_key_devices_pass(
                        &group_jid,
                        &devices,
                        MarkingPassRequest {
                            topology_generation: marking.topology_generation,
                            group_info: marking.group_info,
                            record: marking.record,
                            sender: sender.as_ref(),
                            ownership: MarkingOwnership::Inline,
                        },
                        &mut guard,
                    )
                    .await;
                let _ = done_tx.send((state, guard));
            }));
            return match done_rx.await {
                Ok((state, guard)) => {
                    *distribution_guard = guard;
                    state
                }
                Err(_) => MarkedDevicesState::Uncertain(Vec::new()),
            };
        }
        self.update_sender_key_devices_pass(group_jid, devices, marking, distribution_guard)
            .await
    }

    #[inline(never)]
    async fn update_sender_key_devices_pass(
        &self,
        group_jid: &str,
        devices: &[Jid],
        marking: MarkingPassRequest<'_>,
        distribution_guard: &mut Option<async_lock::MutexGuardArc<()>>,
    ) -> MarkedDevicesState {
        let MarkingPassRequest {
            topology_generation,
            group_info,
            record,
            sender,
            ownership: _,
        } = marking;
        if devices.is_empty() {
            return MarkedDevicesState::Marked(Vec::new());
        }

        // Phase 1: choose which devices this write may mark. The
        // registry guard covers only the generation snapshot and the
        // touched-set decision; candidate aliases are built outside
        // it except when the generation moved between the unlocked
        // check and the guard. Phase 3 re-decides after the write, so
        // no registry guard is held across the backend write and a
        // marking parked there cannot stall other groups' sends.
        let mut pre_candidates = if self.device_topology.current() != topology_generation {
            Some(
                self.marking_candidates(devices, group_info.as_deref())
                    .await,
            )
        } else {
            None
        };
        // Alias resolution can reach a host cache whose reads are
        // unbounded, so it never runs under the registry guard: if
        // the generation moved after the precheck, drop the guard,
        // build the candidates, and revalidate under a fresh one.
        let (devices_to_mark, snapshot_generation): (std::borrow::Cow<'_, [Jid]>, u64) = loop {
            let _registry = self.device_topology.lock_registry().await;
            let snapshot_generation = self.device_topology.current();
            if snapshot_generation != topology_generation && pre_candidates.is_none() {
                drop(_registry);
                pre_candidates = Some(
                    self.marking_candidates(devices, group_info.as_deref())
                        .await,
                );
                continue;
            }
            let picked: std::borrow::Cow<'_, [Jid]> = if snapshot_generation != topology_generation
            {
                // One candidate per recipient user, carrying every alias the
                // global check used to union into a single set. A recipient the
                // topology touched since resolution may have gained a device
                // that never received this send's SKDM, so its devices stay
                // unmarked and redistribute next send. Untouched recipients keep
                // their marks, so one busy member no longer discards a whole
                // group's distribution record. An unprovable touched set (log
                // overflow) still skips marking entirely.
                let (candidates, device_candidates) = pre_candidates
                    .as_ref()
                    .expect("candidates built before registry revalidation");
                let Some(touched) = self
                    .device_topology
                    .touched_since(topology_generation, candidates)
                else {
                    return MarkedDevicesState::Marked(Vec::new());
                };
                match touched.iter().filter(|&&is_touched| is_touched).count() {
                    0 => std::borrow::Cow::Borrowed(devices),
                    count if count == touched.len() => {
                        return MarkedDevicesState::Marked(Vec::new());
                    }
                    _ => {
                        let kept_devices: Vec<Jid> =
                            devices_by_touched(devices, device_candidates, &touched, false);
                        log::debug!(
                            "sender-key marking kept {} of {} devices for {} after a topology change",
                            kept_devices.len(),
                            devices.len(),
                            ObservedJid::from(group_jid)
                        );
                        std::borrow::Cow::Owned(kept_devices)
                    }
                }
            } else {
                std::borrow::Cow::Borrowed(devices)
            };
            break (picked, snapshot_generation);
        };

        // The chain this pass marks for, read under the caller's
        // distribution guard so a rotation cannot swap it mid-pass.
        let chain = match sender {
            Some(sender) => self.own_sender_chain(group_jid, sender).await,
            None => None,
        };
        // Register the in-flight mark before the write and flip the
        // cached map cold: a concurrent send must not read these
        // devices warm until reconciliation decides, or a
        // replacement companion at a removed device's id inherits a
        // mark for a key it never received. The warm write below
        // invalidates the map on success, so the flip costs no
        // steady-state re-read.
        // The revalidation guard exists before reconciliation is
        // registered: cancellation in the cache await below then
        // still has an owner that settles the reconciling debt,
        // instead of stranding it with no task responsible.
        let mut revalidate = MarkingRevalidateGuard {
            armed: true,
            client: self.self_weak.get().cloned().unwrap_or_default(),
            runtime: std::sync::Arc::clone(&self.runtime),
            group_jid: std::borrow::Cow::Borrowed(group_jid),
            devices: devices_to_mark.clone(),
            snapshot_generation,
            group_info: group_info.clone(),
            sender: sender.cloned(),
            chain,
            distribution_guard: distribution_guard.take(),
        };
        if !devices_to_mark.is_empty() {
            self.pend_sender_key_reconciling(group_jid, &devices_to_mark, chain);
            self.sender_key_device_cache
                .mark_forgotten(group_jid, devices_to_mark.iter())
                .await;
        }
        // No invalidation on success: set_sender_key_status_for_devices
        // already drops the cached map when it actually writes new warm marks,
        // and an own-devices-only set (never memoized) writes nothing —
        // invalidating for it would force a DB re-read on every warm send.
        // Phase 2: the warm write itself, holding no registry guard.
        let outcome = match self
            .set_sender_key_status_for_devices(group_jid, &devices_to_mark, true, true)
            .await
        {
            Ok(()) => {
                self.reconcile_sender_key_marking(
                    group_jid,
                    &devices_to_mark,
                    snapshot_generation,
                    group_info.as_deref(),
                )
                .await
            }
            Err(e) => {
                log::warn!(
                    "Failed to update sender key devices for {}: {:?}",
                    ObservedJid::from(group_jid),
                    e
                );
                // A failed write may still have partially landed (backend
                // implementations are not required to be atomic), so drop the
                // cached map rather than risk serving pre-write state if rotation
                // below also fails.
                self.sender_key_device_cache.invalidate(group_jid).await;
                // Callers still hold group_distribution_lock. Without a durable
                // delivery mark, a later participant removal would skip rotation.
                match self.rotate_own_sender_key_state(group_jid).await {
                    Ok(()) => MarkingOutcome::Cleared,
                    Err(rotate_err) => {
                        log::warn!(
                            "Failed to retire group sender keys for {} after delivery-mark failure: {rotate_err}",
                            ObservedJid::from(group_jid)
                        );
                        MarkingOutcome::Uncertain
                    }
                }
            }
        };
        revalidate.armed = false;
        *distribution_guard = revalidate.distribution_guard.take();
        self.settle_marking_outcome(group_jid, &devices_to_mark, &outcome, chain);
        match outcome {
            MarkingOutcome::Committed => MarkedDevicesState::Marked(if record {
                devices_to_mark.to_vec()
            } else {
                Vec::new()
            }),
            MarkingOutcome::CommittedFiltered(marked) => {
                MarkedDevicesState::Marked(if record { marked } else { Vec::new() })
            }
            MarkingOutcome::Cleared => MarkedDevicesState::Marked(Vec::new()),
            // The write may have committed before the error surfaced, and
            // retirement failed to clear it. Re-reading the candidate
            // rows under the caller's distribution guard separates the
            // committed subset from the rest. A failed reread keeps the
            // uncertainty explicit for rollback to reconcile again.
            MarkingOutcome::Uncertain if record => {
                match self
                    .warm_marked_candidates(group_jid, &devices_to_mark)
                    .await
                {
                    Some(warm) => MarkedDevicesState::Marked(warm),
                    None => MarkedDevicesState::Uncertain(devices_to_mark.to_vec()),
                }
            }
            MarkingOutcome::Uncertain => MarkedDevicesState::Uncertain(Vec::new()),
        }
    }

    #[inline(never)]
    pub(crate) async fn warm_marked_candidates(
        &self,
        group_jid: &str,
        candidates: &[Jid],
    ) -> Option<Vec<Jid>> {
        // Bounded: callers hold the group lane across this read, so a
        // stalled backend must not park the lane (and every rollback
        // queued behind it) indefinitely. Expiry reads as unknown.
        let rows = wacore::runtime::timeout(
            &*self.runtime,
            OWNED_MARKING_WAIT,
            self.persistence_manager.get_sender_key_devices(group_jid),
        )
        .await
        .ok()?
        .ok()?;
        // Exact rows, namespace included: the merged map reads a
        // user cold when any alias row is cold, which would settle
        // cleanup while the candidate's own LID row stays warm.
        let warm: std::collections::HashSet<Jid> = rows
            .iter()
            .filter(|(_, has_key)| *has_key)
            .filter_map(|(jid, _)| jid.parse::<Jid>().ok())
            .collect();
        Some(
            candidates
                .iter()
                .filter(|jid| warm.contains(jid))
                .cloned()
                .collect(),
        )
    }

    /// Apply one send's SKDM marking and stale-user invalidations.
    /// When a record is supplied it receives the devices actually
    /// marked, while the caller still holds the distribution guard.
    #[inline(never)]
    async fn apply_skdm_update(
        &self,
        update: SkdmUpdate,
        record: Option<&MarkedDevicesRecord>,
        ownership: MarkingOwnership,
        distribution_guard: &mut Option<async_lock::MutexGuardArc<()>>,
    ) {
        let outcome = self
            .update_sender_key_devices_inner(
                &update.to_str,
                &update.devices,
                MarkingPassRequest {
                    topology_generation: update.topology_generation,
                    group_info: Some(std::sync::Arc::clone(&update.group_info)),
                    record: record.is_some(),
                    sender: Some(&update.sender),
                    ownership,
                },
                distribution_guard,
            )
            .await;
        if let Some(record) = record {
            *record.lock().unwrap_or_else(|p| p.into_inner()) = Some(outcome);
        }
        for user in &update.stale_users {
            self.invalidate_device_cache(user).await;
        }
    }

    /// Cold group sends wait for the distribution guard only up to the
    /// owned-marking bound. Past it the send fails closed instead of
    /// hanging behind a stalled marking operation. The holder of the
    /// guard is unaffected and still owns its ordering.
    #[inline(never)]
    pub(crate) async fn group_distribution_lock_bounded(
        &self,
        group: &Jid,
    ) -> Result<async_lock::MutexGuardArc<()>, SendError> {
        match wacore::runtime::timeout(
            &*self.runtime,
            OWNED_MARKING_WAIT,
            self.group_distribution_lock(group),
        )
        .await
        {
            Ok(guard) => Ok(guard),
            Err(_) => Err(SendInternalError::GroupDistributionLockTimeout.into()),
        }
    }

    /// Wait for the distribution lane in bounded attempts until
    /// shutdown fires or the connection generation moves, then
    /// recheck once more under the guard: a rotation during the
    /// wait must not let the stale continuation act under the
    /// replacement connection. `None` means the caller stands
    /// down (its debt stays pended for a later send).
    #[inline(never)]
    pub(crate) async fn wait_distribution_lane_bounded(
        &self,
        group: &Jid,
        shutdown: &wacore::runtime::ShutdownSignal,
        generation: u64,
    ) -> Option<async_lock::MutexGuardArc<()>> {
        loop {
            if shutdown.is_fired()
                || self
                    .connection_generation
                    .load(std::sync::atomic::Ordering::Acquire)
                    != generation
            {
                return None;
            }
            if let Ok(guard) = self.group_distribution_lock_bounded(group).await {
                if shutdown.is_fired()
                    || self
                        .connection_generation
                        .load(std::sync::atomic::Ordering::Acquire)
                        != generation
                {
                    return None;
                }
                return Some(guard);
            }
        }
    }

    /// Kick off a retry of a pended cold cleanup before this send
    /// resolves its SKDM targets. The retry itself runs detached,
    /// owning the per-group guard it managed to take without
    /// blocking, so a stalled retry write can never stall this send:
    /// the pending flip in the device map still forces redistribution
    /// to the affected devices, and either the retry's confirmed
    /// cold write or this send's epilogue marking settles the entry
    /// (whichever lands first; the loser rechecks or no-ops). When
    /// the guard is busy or nothing pends, this send simply proceeds
    /// on the pending flip alone. Sends to groups with nothing
    /// pended pay one empty pending lookup.
    /// One pending-retry cold write and its confirmation. Shared by the
    /// detached retry and the inline teardown retry below.
    #[inline(never)]
    fn retry_pending_write<'a>(
        client: &'a Client,
        group_str: &'a str,
        pending: &'a [Jid],
    ) -> wacore::runtime::BoxFuture<'a, ()> {
        Box::pin(async move {
            match client
                .set_sender_key_status_for_devices(group_str, pending, false, true)
                .await
            {
                Ok(()) => client.confirm_sender_key_cold(group_str, pending),
                Err(error) => {
                    log::warn!(
                        "Failed to retry pending sender-key cold cleanup for {}: {:?}",
                        ObservedJid::from(group_str),
                        error
                    );
                }
            }
        })
    }

    /// Owed devices whose cold retry may still run. A debt stamped
    /// with a chain that is no longer current was superseded by a
    /// rotation (which cleared the marks and redistributed), so it
    /// is dropped instead of clearing the successor chain's
    /// legitimate marks; dropping it fires its waiter, whose retry
    /// then redistributes under the new chain.
    #[inline(never)]
    fn owed_retry_devices<'a>(
        &'a self,
        group_str: &'a str,
        sender: Option<&'a Jid>,
    ) -> wacore::runtime::BoxFuture<'a, Vec<Jid>> {
        Box::pin(async move {
            let owed = self.owed_sender_key_cold(group_str);
            if owed.iter().all(|(_, chain)| chain.is_none()) {
                return owed.into_iter().map(|(device, _)| device).collect();
            }
            let current = match sender {
                Some(sender) => match self.own_sender_chain_checked(group_str, sender).await {
                    Ok(chain) => chain,
                    Err(error) => {
                        // A failed lookup proves nothing about the
                        // chain: stamped debt stays owed, only
                        // unstamped devices retry.
                        log::warn!(
                            "sender-key chain lookup failed for {}: {error:?}",
                            ObservedJid::from(group_str)
                        );
                        return owed
                            .into_iter()
                            .filter(|(_, chain)| chain.is_none())
                            .map(|(device, _)| device)
                            .collect();
                    }
                },
                None => None,
            };
            let (mut retry, superseded): (Vec<Jid>, Vec<Jid>) = owed.into_iter().fold(
                (Vec::new(), Vec::new()),
                |(mut retry, mut superseded), (device, chain)| {
                    if chain.is_none() || chain == current {
                        retry.push(device);
                    } else {
                        superseded.push(device);
                    }
                    (retry, superseded)
                },
            );
            if !superseded.is_empty() {
                // A successor chain (or none) is not proof the marks
                // were cleared: a failed un-mark or durable delete
                // leaves warm rows behind. Only devices whose rows
                // already read cold are settled; warm ones retry the
                // targeted cold write, and an unreadable store keeps
                // the debt owed.
                if let Some(warm) = self.warm_marked_candidates(group_str, &superseded).await {
                    let settled: Vec<Jid> = superseded
                        .iter()
                        .filter(|device| !warm.contains(device))
                        .cloned()
                        .collect();
                    if !settled.is_empty() {
                        self.confirm_sender_key_cold(group_str, &settled);
                    }
                    if current.is_some() && !warm.is_empty() {
                        // Warm rows under a successor chain may be
                        // its confirmed deliveries, not the rejected
                        // chain's failed un-mark; erasing them would
                        // hide a recipient from participant-removal
                        // rotation. Retire the current chain first:
                        // its key stops being usable by anyone, the
                        // tracking reset clears the rows, and the
                        // next send redistributes a fresh chain.
                        // A failed retirement keeps the debt owed.
                        match self.rotate_own_sender_key_state(group_str).await {
                            Ok(()) => self.confirm_sender_key_cold(group_str, &warm),
                            Err(error) => log::warn!(
                                "sender-key retirement for superseded cleanup failed for {}: {error:?}",
                                ObservedJid::from(group_str)
                            ),
                        }
                    } else {
                        retry.extend(warm);
                    }
                }
            }
            retry
        })
    }

    #[inline(never)]
    pub(crate) async fn retry_pending_sender_key_cold(
        &self,
        group: &Jid,
        group_str: &str,
        sender: Option<&Jid>,
    ) -> Result<(), SendError> {
        if !self.has_pending_sender_key_cold(group_str) {
            return Ok(());
        }
        let Some(guard) = self.try_group_distribution_lock(group).await else {
            return Ok(());
        };
        if let Some(client) = self.self_weak.get().and_then(|weak| weak.upgrade()) {
            let group_owned = group_str.to_string();
            let sender = sender.cloned();
            self.runtime.spawn_detached(Box::pin(async move {
                let pending = client
                    .owed_retry_devices(&group_owned, sender.as_ref())
                    .await;
                if pending.is_empty() {
                    drop(guard);
                    return;
                }
                Self::retry_pending_write(&client, &group_owned, &pending).await;
                drop(guard);
            }));
            return Ok(());
        }
        // No upgradeable client (teardown): run the retry inline
        // under the guard already taken rather than dropping the
        // one cleanup chance this send owed.
        let pending = self.owed_retry_devices(group_str, sender).await;
        if pending.is_empty() {
            return Ok(());
        }
        Self::retry_pending_write(self, group_str, &pending).await;
        Ok(())
    }

    /// Run one caller-owned group marking as a detached owned operation
    /// holding `guard` until the marking and record update complete.
    /// The returned receiver resolves when that work is done. Keeping
    /// the spawned future in this helper keeps its state out of the
    /// send pipeline future. The backend write itself is not
    /// cancellable: a stalled store holds the guard until it answers
    /// or the runtime task is torn down, and a committed write may
    /// still land after teardown, so completion here is bounded by
    /// the store rather than by a timeout.
    #[inline(never)]
    fn spawn_owned_skdm_marking(
        &self,
        client: std::sync::Arc<Client>,
        update: SkdmUpdate,
        record: MarkedDevicesRecord,
        guard: Option<async_lock::MutexGuardArc<()>>,
    ) -> futures::channel::oneshot::Receiver<()> {
        let (done_tx, done_rx) = futures::channel::oneshot::channel::<()>();
        self.runtime.spawn_detached(Box::pin(async move {
            let mut guard = guard;
            client
                .apply_skdm_update(update, Some(&record), MarkingOwnership::Inline, &mut guard)
                .await;
            drop(guard);
            let _ = done_tx.send(());
        }));
        done_rx
    }

    /// Cold path of the phash check: the server's phash disagreed with ours, so
    /// re-resolve whatever produced it. Spawned only on a mismatch, which is why
    /// the common path costs a string comparison on the read loop.
    #[inline(never)]
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.send.phash_mismatch", level = "debug", skip_all, fields(jid = %jid.observe())))]
    pub(crate) async fn handle_phash_mismatch(
        self: &std::sync::Arc<Self>,
        jid: &Jid,
        our_phash: &str,
        server_phash: &str,
        invalidate_group_cache: bool,
        resend: Option<DmDeltaResend<'_>>,
    ) {
        // The one signal a bot gets that its participant device set disagrees
        // with the server's, whatever the cause. What follows repairs the
        // participant-level divergence and, for a DM, delivers the message to
        // the devices the divergence hid.
        log::warn!(
            "Phash mismatch for {}: ours={our_phash}, server={server_phash}",
            jid.observe()
        );
        // DM phash covers both recipient + own devices
        // (WA Web: syncDeviceListJob([recipient, me]))
        if !jid.is_group() && !jid.is_status_broadcast() {
            self.invalidate_device_cache(&jid.user).await;
            if let Some(own_pn) = &self.persistence_manager.get_device_snapshot().pn {
                self.invalidate_device_cache(&own_pn.user).await;
            }
        }
        // Group repair preserves sender keys and replaces device rows only after refresh.
        if !jid.is_group() {
            self.sender_key_device_cache
                .invalidate(&jid.to_string())
                .await;
        }
        if invalidate_group_cache && !jid.is_group() {
            self.lock_group_metadata(jid).await.invalidate().await;
        }
        if jid.is_group() {
            let client = std::sync::Arc::clone(self);
            let group = jid.clone();
            let generation = self
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire);
            let shutdown = self.connection_shutdown_signal();
            self.runtime.spawn_detached(Box::pin(async move {
                let refresh = client.refresh_group_for_repair(&group, generation);
                let cancelled = wacore::runtime::wait_for_shutdown(&shutdown);
                futures::pin_mut!(refresh, cancelled);
                let _ = futures::future::select(cancelled, refresh).await;
            }));
        }
        // Last, so the re-resolve below reads through the invalidations above
        // rather than racing them.
        if let Some(resend) = resend {
            self.resend_dm_to_uncovered_devices(jid, resend).await;
        }
    }

    /// Deliver a DM to the devices a refreshed list holds and the sent stanza
    /// did not.
    ///
    /// The mismatch says the server saw a device set we did not, and the caller
    /// already has an `Ok` for this message id, so the repair is a resend to
    /// the difference rather than an error or a full re-send: WA Web answers
    /// the same ack by enqueueing `resendUserMsg` with an `excludeList` of the
    /// devices that already hold a copy. Each device is retransmitted
    /// pairwise, under the original message id, so a device that receives both
    /// copies deduplicates on it.
    #[inline(never)]
    fn resend_dm_to_uncovered_devices<'a>(
        self: &'a std::sync::Arc<Self>,
        chat: &'a Jid,
        resend: DmDeltaResend<'a>,
    ) -> wacore::runtime::BoxFuture<'a, ()> {
        Box::pin(async move {
            let DmDeltaResend {
                message_id,
                addressed,
                unreached,
            } = resend;
            let (device_snapshot, revision) = self
                .persistence_manager
                .get_device_snapshot_and_account_revision();
            let Some(own_jid) = device_snapshot.pn.as_ref() else {
                return;
            };
            let Some(targets) = self
                .resolve_missing_dm_devices(
                    chat,
                    own_jid,
                    device_snapshot.lid.as_ref(),
                    message_id,
                    &addressed,
                    &unreached,
                )
                .await
            else {
                return;
            };
            // Read once, after the refresh: repairing the device list is worth
            // doing even when the plaintext has aged out of the retry cache.
            let Some(bytes) = self.recent_message_bytes(chat, message_id).await else {
                log::debug!(
                    "phash mismatch for {}: message {message_id} is no longer held; \
                 the device list is refreshed, so the next send reaches everyone",
                    chat.observe(),
                    message_id = ObservedId::new(message_id)
                );
                return;
            };

            let scope = self.cold_lid_scope_from_snapshot(&device_snapshot, revision);
            let DmRepairTargets {
                recipient,
                uncovered,
                cold_outcome,
                original_peer,
                upgrade,
            } = targets;
            let Ok(DmRepairAddressing {
                devices,
                encryption,
                has_peer,
            }) = self
                .filter_dm_repair_addressing(
                    &recipient,
                    uncovered,
                    cold_outcome.as_ref(),
                    original_peer.as_ref(),
                    upgrade.as_ref(),
                    &scope,
                )
                .await
            else {
                return;
            };
            if has_peer
                && chat.server.is_pn_family()
                && self
                    .confirm_dm_phone_route(
                        chat,
                        &recipient,
                        cold_outcome.as_ref(),
                        &devices,
                        &encryption,
                        &scope,
                    )
                    .await
                    .is_err()
            {
                return;
            }
            for (device, encryption_jid) in devices.into_iter().zip(encryption) {
                // Decoded per device rather than cloned: a `wa::Message` clone is
                // its own ~66 KiB of instantiated code, while the decode is code
                // the retry cache already instantiates, and this runs only on a
                // mismatch.
                let owned = match waproto::codec::message_decode(bytes.as_slice()) {
                    Ok(message) => message,
                    Err(e) => {
                        log::warn!(
                            "phash mismatch for {}: cached {message_id} does not decode: {e}",
                            chat.observe(),
                            message_id = ObservedId::new(message_id)
                        );
                        return;
                    }
                };
                // Our own companion needs the chat named as the recipient, or the
                // copy it receives has no destination to file itself under; a peer
                // device is its own routing identity.
                let is_own = crate::retry::is_own_account_jid(
                    &device,
                    Some(own_jid),
                    device_snapshot.lid.as_ref(),
                );
                // Straight to the prepared form rather than through
                // `retransmit_message`: its validation guards a caller-supplied
                // request, and every jid here was built from our own resolved
                // device list. The route is known to be `Direct`, so its
                // group-metadata query would answer a question this cannot ask.
                let fence = upgrade
                    .as_ref()
                    .filter(|upgrade| !is_own && upgrade.authorizes(&encryption_jid));
                let outcome = self
                    .retransmit_dm_repair_prepared(
                        crate::retry::PreparedRetransmission {
                            session_policy: crate::retry::RetrySessionPolicy::AllowPq,
                            scheduled: None,
                            route: crate::retry::RetransmissionRoute::Direct,
                            chat: chat.clone(),
                            wire_requester: device.clone(),
                            // The session address, which is LID wherever a mapping is
                            // known: the same rule `retransmit_message` applies for
                            // this route, and the one the fan-out encrypted under.
                            encryption_jid,
                            message: std::sync::Arc::new(owned),
                            message_id: message_id.to_string(),
                            retry_count: 1,
                            recipient: is_own.then(|| chat.clone()),
                            group_info: None,
                            pre_encoded: Some(std::sync::Arc::clone(&bytes)),
                            audience_envelope: None,
                        },
                        fence,
                    )
                    .await;
                if let Err(e) = outcome {
                    log::warn!(
                        "phash mismatch for {}: resend of {message_id} to {} failed: {e}",
                        chat.observe(),
                        device.observe(),
                        message_id = ObservedId::new(message_id)
                    );
                }
            }
        })
    }

    #[inline(never)]
    fn resolve_missing_dm_devices<'a>(
        &'a self,
        chat: &'a Jid,
        own_jid: &'a Jid,
        own_lid: Option<&'a Jid>,
        message_id: &'a str,
        addressed: &'a DmSentFanout,
        unreached: &'a [Jid],
    ) -> wacore::runtime::BoxFuture<'a, Option<DmRepairTargets>> {
        Box::pin(async move {
            let (snapshot, revision) = self
                .persistence_manager
                .get_device_snapshot_and_account_revision();
            let scope = self.cold_lid_scope_from_snapshot(&snapshot, revision);
            let mut cold_outcome = if chat.server.is_pn_family() {
                match self.scoped_dm_forward_lid(chat, &scope).await.ok()? {
                    Ok(Some(lid)) => match Box::pin(self.resolve_cached_dm_lid(chat, &lid, &scope))
                        .await
                        .ok()?
                    {
                        Some(ColdLidOutcome::AnsweredNoLid | ColdLidOutcome::Failed) => {
                            return None;
                        }
                        evidence => evidence,
                    },
                    Ok(None) => None,
                    Err(_) => {
                        return self
                            .resolve_own_dm_repair_devices(
                                chat, own_jid, own_lid, addressed, unreached, &scope,
                            )
                            .await;
                    }
                }
            } else {
                None
            };
            let mut recipient_bare = self.scoped_dm_wire_jid(chat, &scope).await.ok()?;
            let mut refreshes = 0;
            let fresh = loop {
                refreshes += 1;
                let devices = match self
                    .race_cold_lid_read(
                        &scope,
                        self.resolve_devices_for_dm_route(
                            chat,
                            &recipient_bare,
                            own_jid,
                            own_lid,
                            crate::cache::Freshness::Refresh,
                            cold_outcome.as_ref(),
                        ),
                    )
                    .await
                    .ok()?
                {
                    Ok(devices) => devices,
                    Err(e) => {
                        log::warn!(
                            "phash mismatch for {}: could not re-resolve devices: {e:?}",
                            chat.observe()
                        );
                        return None;
                    }
                };
                let replacement = match &cold_outcome {
                    Some(ColdLidOutcome::NativePhone(retired_lid)) => self
                        .recheck_native_phone_route(chat, retired_lid, &scope)
                        .await
                        .ok()?,
                    _ => None,
                };
                let refreshed_bare = self.scoped_dm_wire_jid(chat, &scope).await.ok()?;
                if replacement.is_none() && refreshed_bare == recipient_bare {
                    break devices;
                }
                if refreshes == 2 {
                    return None;
                }
                if let Some(replacement) = replacement {
                    cold_outcome = Some(replacement);
                }
                recipient_bare = refreshed_bare;
            };
            let original_peer = dm_repair_peer(addressed);
            let upgrade = if !matches!(cold_outcome, Some(ColdLidOutcome::NativePhone(_)))
                && let Some(original) = &original_peer
                && original.address.server.is_pn_family()
                && same_dm_peer(&original.address, chat)
                && let Some((key, epoch)) = original.primary
            {
                self.dm_repair_lid_upgrade(chat, &recipient_bare, &key, epoch, &scope)
                    .await
                    .ok()?
            } else {
                None
            };
            let mut uncovered = devices_missed_by_send(
                addressed.devices.devices(),
                unreached,
                fresh.devices(),
                upgrade.as_ref(),
            );
            if matches!(cold_outcome, Some(ColdLidOutcome::NativePhone(_))) {
                uncovered = self
                    .race_cold_lid_read(&scope, async {
                        let mut devices = Vec::with_capacity(uncovered.len());
                        for device in uncovered {
                            // Sender companions stay eligible for ordinary discovery.
                            if !device.server.is_pn_family()
                                || device.user != chat.user
                                || ((same_dm_peer(&device, own_jid)
                                    || original_peer
                                        .as_ref()
                                        .is_some_and(|peer| same_dm_peer(&device, &peer.address)))
                                    && matches!(
                                        self.signal_cache
                                            .has_session(
                                                &device.to_protocol_address(),
                                                &*snapshot.backend
                                            )
                                            .await,
                                        Ok(true)
                                    ))
                            {
                                devices.push(device);
                            }
                        }
                        devices
                    })
                    .await
                    .ok()?;
            }
            if uncovered.is_empty() {
                // The set disagreed with the server's without gaining a device:
                // the divergence was a device we sent to and the server no longer
                // counts, which the refresh above has already fixed.
                log::debug!(
                    "phash mismatch for {}: refreshed list holds no device the send missed",
                    chat.observe()
                );
                return None;
            }

            log::info!(
                "phash mismatch for {}: resending {message_id} to {} device(s) the send missed",
                chat.observe(),
                uncovered.len(),
                message_id = ObservedId::new(message_id)
            );
            Some(DmRepairTargets {
                recipient: recipient_bare,
                uncovered,
                cold_outcome,
                original_peer,
                upgrade,
            })
        })
    }

    async fn resolve_own_dm_repair_devices(
        &self,
        chat: &Jid,
        own: &Jid,
        own_lid: Option<&Jid>,
        addressed: &DmSentFanout,
        unreached: &[Jid],
        scope: &ColdLidScopeRef<'_>,
    ) -> Option<DmRepairTargets> {
        let (devices, _) = self
            .race_cold_lid_read(scope, async {
                self.refresh_user_devices(vec![own.to_non_ad()]).await?;
                self.get_devices_from_registry_checked(own).await
            })
            .await
            .ok()?
            .ok()?;
        let recipient = addressed
            .devices
            .recipient_devices()
            .first()
            .map_or_else(|| chat.to_non_ad(), Jid::to_non_ad);
        let mut devices = devices?;
        if recipient.is_lid() {
            let own_lid = own_lid?;
            for device in &mut devices {
                *device = own_lid.with_device_hosting(device.device, device.is_hosted());
            }
        }
        let fresh = wacore::send::ResolvedDmDevices::new(devices, own, own_lid);
        let uncovered = devices_missed_by_send(
            addressed.devices.devices(),
            unreached,
            fresh.own_other_devices(),
            None,
        );
        (!uncovered.is_empty()).then_some(DmRepairTargets {
            recipient,
            uncovered,
            cold_outcome: None,
            original_peer: None,
            upgrade: None,
        })
    }

    pub(crate) fn spawn_scheduled_dm_repair(
        self: &std::sync::Arc<Self>,
        waiter: crate::client::PhashWaiter,
        dm_primary: Option<Box<DmSentPrimary>>,
        message_id: String,
        phash: String,
        scheduled: ScheduledDmRepair,
    ) {
        let Some(devices) = waiter.dm_devices else {
            return;
        };
        let addressed = DmSentFanout {
            devices,
            primary: dm_primary.map(|value| *value),
        };
        let generation = scheduled.generation;
        let (abort, reservation) =
            self.pending_group_device_resync
                .start_message(generation, &waiter.jid, &message_id);
        let client = std::sync::Arc::clone(self);
        let shutdown = self.connection_shutdown_signal();

        self.runtime.spawn_detached(Box::pin(async move {
            let _release = scopeguard::guard((), |()| {
                client.pending_group_device_resync.finish_message(
                    generation,
                    &waiter.jid,
                    &message_id,
                    &reservation,
                );
            });
            let work = async {
                if client
                    .connection_generation
                    .load(std::sync::atomic::Ordering::Acquire)
                    != generation
                {
                    return;
                }
                client
                    .handle_phash_mismatch(&waiter.jid, &waiter.expected, &phash, false, None)
                    .await;
                let device = client.persistence_manager.get_device_snapshot();
                let Some(own) = device.pn.as_ref() else {
                    return;
                };
                let Some(targets) = client
                    .resolve_missing_dm_devices(
                        &waiter.jid,
                        own,
                        device.lid.as_ref(),
                        &message_id,
                        &addressed,
                        &waiter.ack_devices,
                    )
                    .await
                else {
                    return;
                };
                if let Err(error) = client
                    .resend_scheduled_dm(
                        &waiter.jid,
                        &message_id,
                        targets,
                        scheduled,
                        reservation.clone(),
                    )
                    .await
                {
                    log::warn!("Scheduled DM phash repair failed: {error}");
                }
            };
            let cancelled = wacore::runtime::wait_for_shutdown(&shutdown);
            futures::pin_mut!(work, cancelled);
            let _ =
                futures::future::Abortable::new(futures::future::select(cancelled, work), abort)
                    .await;
        }));
    }

    /// Ensure the status stanza has a <participants> node listing all recipient
    /// user JIDs. WhatsApp Web's `participantList` uses bare USER JIDs (not
    /// device JIDs) — `<to jid="user@s.whatsapp.net"/>` — to tell the server
    /// which users should receive the skmsg. The SKDM distribution list
    /// (already in <participants>) uses device JIDs with <enc> children.
    async fn ensure_status_participants(
        &self,
        stanza: Node,
        group_info: &wacore::client::context::GroupRoutingInfo,
    ) -> Result<Node, SendError> {
        Ok(wacore::send::ensure_status_participants(stanza, group_info))
    }

    /// Pairwise-encrypt a group-history message for an explicit group-member
    /// audience and await its correlated server ACK. The audience is rechecked
    /// against fresh group routing data by the send branch; ordinary group
    /// messages continue through sender-key fanout.
    pub(crate) async fn send_group_direct_message(
        &self,
        to: &Jid,
        recipients: &[Jid],
        message: &wa::Message,
        message_id: &str,
        mode: crate::features::GroupHistoryShareKind,
    ) -> Result<GroupDirectSendOutcome, GroupDirectSendError> {
        self.send_group_history_message(to, Some(recipients), message, message_id, mode)
            .await
    }

    /// Notices contain no media key and must use the normal group sender-key
    /// path so existing members see the announcement too.
    pub(crate) async fn send_group_history_notice(
        &self,
        to: &Jid,
        message: &wa::Message,
        message_id: &str,
        mode: crate::features::GroupHistoryShareKind,
    ) -> Result<GroupDirectSendOutcome, GroupDirectSendError> {
        self.send_group_history_message(to, None, message, message_id, mode)
            .await
    }

    async fn resend_scheduled_dm(
        &self,
        chat: &Jid,
        message_id: &str,
        targets: DmRepairTargets,
        scheduled: ScheduledDmRepair,
        reservation: std::sync::Arc<futures::future::AbortHandle>,
    ) -> Result<(), SendError> {
        use std::sync::atomic::Ordering;
        if self.connection_generation.load(Ordering::Acquire) != scheduled.generation {
            return Ok(());
        }
        let socket = self.get_noise_socket()?;
        let (device, revision) = self
            .persistence_manager
            .get_device_snapshot_and_account_revision();
        let own = device.pn.as_ref().ok_or(SendError::NotLoggedIn)?;
        let DmRepairTargets {
            recipient,
            uncovered,
            cold_outcome,
            original_peer,
            upgrade,
        } = targets;
        let scope = self.cold_lid_scope_from_snapshot(&device, revision);
        let to = dm_stanza_to(&recipient, chat);
        let mut eligible = Vec::with_capacity(uncovered.len());
        for target in uncovered {
            if self
                .scheduled_dm_repair_target_is_current(
                    &target,
                    upgrade.as_ref(),
                    &scheduled.identity,
                    &scope,
                )
                .await
            {
                eligible.push(target);
            }
        }
        if eligible.is_empty() {
            return Ok(());
        }
        let resolved = wacore::send::ResolvedDmDevices::new(eligible, own, device.lid.as_ref());
        let DmRepairAddressing {
            devices,
            encryption,
            has_peer,
        } = self
            .filter_dm_repair_addressing(
                &recipient,
                resolved.devices().to_vec(),
                cold_outcome.as_ref(),
                original_peer.as_ref(),
                upgrade.as_ref(),
                &scope,
            )
            .await?;
        if devices.is_empty() {
            return Ok(());
        }
        let devices = wacore::send::ResolvedDmDevices::new(devices, own, device.lid.as_ref());
        let peer_recipient_pn = if chat.server.is_pn_family() && (has_peer || recipient.is_lid()) {
            match self
                .confirm_dm_phone_route(
                    chat,
                    &recipient,
                    cold_outcome.as_ref(),
                    devices.devices(),
                    &encryption,
                    &scope,
                )
                .await
            {
                Ok(phone) => phone,
                Err(SendError::Preparation(error))
                    if !has_peer
                        && matches!(*error, SendInternalError::DmRecipientIdentityConflict) =>
                {
                    None
                }
                Err(error) => return Err(error),
            }
        } else {
            self.resolve_current_peer_recipient_pn(&to).await?
        };
        // The repair reaches devices the original fan-out missed, so it
        // decides PQ the same way a fresh 1:1 send does.
        let pq_fanout = wacore::send::PqFanout::from_allowed(
            !chat.is_status_broadcast()
                && crate::pq_signal::pq_destination_allows(chat, &to)
                && self.pq_gates().await.one_to_one,
        );
        if pq_fanout.allows_pq() {
            let classic = Box::pin(self.ensure_pq_sessions(&encryption)).await;
            self.ensure_e2e_sessions_resolved(&classic).await?;
        } else {
            self.ensure_e2e_sessions_resolved(&encryption).await?;
        }
        let built = self.dm_signal_addressing(encryption).await;
        let local;
        let addressing = match devices.signal_addressing_or_init(built) {
            Ok(memoized) => memoized,
            Err(refused) => {
                local = refused;
                &local
            }
        };
        let (meta, edit) = match &scheduled.meta {
            ScheduledDmRepairMeta::Publish { wire, key } => {
                (wire.repair_meta(&scheduled.message, key)?, None)
            }
            ScheduledDmRepairMeta::Cancel { reveal_key_id } => (
                wacore::scheduled::unschedule_meta(reveal_key_id),
                Some(EditAttribute::SenderRevoke),
            ),
        };
        let mut prepared = {
            let (mut guards, anchor_guard) = self.dm_session_guards(addressing).await;
            if pq_fanout.allows_pq() {
                // After every classic lock, as in the 1:1 send.
                guards.extend(self.pq_session_guards_for(addressing.lock_keys()).await);
            }
            for target in devices.devices().iter().chain(addressing.encryption()) {
                if !self
                    .scheduled_dm_repair_target_is_current(
                        target,
                        upgrade.as_ref(),
                        &scheduled.identity,
                        &scope,
                    )
                    .await
                {
                    return Ok(());
                }
            }
            let mut adapter = self.signal_adapter().with_session_fence(guards);
            wacore::send::prepare_dm_resend_stanza(
                &*self.runtime,
                &mut adapter.as_signal_stores(),
                self,
                wacore::send::DmStanzaRequest {
                    own_jid: own,
                    own_lid: device.lid.as_ref(),
                    account: device.account.as_deref(),
                    to: &to,
                    peer_recipient_pn: peer_recipient_pn.as_ref(),
                    message: &scheduled.message,
                    message_id,
                    edit: edit.as_ref(),
                    extra_nodes: &[meta],
                    devices: &devices,
                    pre_encoded: None,
                    pq_fanout,
                    session_guard: anchor_guard,
                },
            )
            .await?
        };
        if let ScheduledDmRepairMeta::Publish { wire, .. } = &scheduled.meta {
            wire.apply(&mut prepared.node, message_id, None, Some(own));
            prepared
                .node
                .attrs
                .insert("type", wire.stanza_type().as_wire());
        }
        prepared.node.attrs.insert("device_fanout", "false");
        let pending =
            wacore::session_engine::publication::PreparedSignal::new(prepared.node).begin_commit();
        let confirmation = self.confirm_signal_state_pre_wire(None).await?;
        for target in devices.devices().iter().chain(addressing.encryption()) {
            if !self
                .scheduled_dm_repair_target_is_current(
                    target,
                    upgrade.as_ref(),
                    &scheduled.identity,
                    &scope,
                )
                .await
            {
                return Ok(());
            }
        }
        self.send_node_observed_in_scope(
            pending.confirm(confirmation).into_payload(),
            Some(Box::new(
                crate::send_observer::InternalSendObserver::Repair(
                    group_repair::RepairPublication(reservation),
                ),
            )),
            scheduled.generation,
            socket,
        )
        .await?;
        Ok(())
    }

    async fn scheduled_dm_repair_target_is_current(
        &self,
        target: &Jid,
        upgrade: Option<&DmRepairUpgrade>,
        identity: &group_repair::GroupIdentitySnapshot,
        scope: &ColdLidScopeRef<'_>,
    ) -> bool {
        if self.ensure_cold_lid_scope_ref_current(scope).is_err() {
            return false;
        }
        let own = scope.account_pn.into_iter().chain(scope.account_lid);
        // The paired account snapshot identifies our companions even when the
        // contact directory has no continuity proof for the recipient.
        if own.clone().any(|own| same_dm_peer(target, own)) {
            return identity.unchanged_signal_for(self, own.map(|own| own.user.as_str()));
        }
        if let Some(proof) =
            upgrade.filter(|proof| proof.authorizes(target) || same_dm_peer(target, &proof.phone))
        {
            return proof.identity_is_current(self);
        }
        identity.unchanged_for(self, &target.user).await
    }

    async fn send_group_history_message(
        &self,
        to: &Jid,
        recipients: Option<&[Jid]>,
        message: &wa::Message,
        message_id: &str,
        mode: crate::features::GroupHistoryShareKind,
    ) -> Result<GroupDirectSendOutcome, GroupDirectSendError> {
        if !to.is_group() {
            return Err(GroupDirectSendError::Send(SendError::InvalidRequest(
                crate::error::InvalidSendRequest::WrongChatKind {
                    operation: "group-direct send",
                    jid: Some(to.clone()),
                    required: crate::error::ChatRequirement::GroupChat,
                },
            )));
        }
        if recipients.is_some_and(|recipients| recipients.is_empty()) {
            return Err(GroupDirectSendError::Send(SendError::InvalidRequest(
                crate::error::InvalidSendRequest::EmptyField(
                    crate::error::EmptyField::NoGroupDirectRecipients,
                ),
            )));
        }
        let sent_at = SendInstant::from_runtime(&self.runtime);
        let request_id = message_id.to_owned();
        let Some((ack_receiver, ack_generation)) = self.try_register_ack_waiter(&request_id) else {
            return Err(GroupDirectSendError::AckAlreadyPending);
        };
        let _ack_guard = crate::request::ResponseWaiterGuard::new(
            self.response_waiters.clone(),
            request_id.clone(),
            ack_generation,
        );
        let mut ack_context = SendAckContext {
            expected_phash: None,
            scheduled: None,
            scheduled_cancel_rkid: None,
            repair: None,
            ack_waiter_guard: None,
            handoff: None,
            shutdown: None,
            detach: None,
        };
        let (send_observer, _, retry_publication) = self
            .prepare_history_retry_observer(to, message_id, message, mode)
            .await
            .map_err(GroupDirectSendError::Send)?;
        let history = GroupHistorySend {
            recipients,
            mode,
            prepare_bundle: Self::prepare_history_bundle,
            authorize_publication: Self::authorize_history_publication,
        };
        let sent = self
            .send_message_impl(
                to.clone(),
                message,
                SendPipelineOptions {
                    sent_at: Some(sent_at),
                    request_id: Some(&request_id),
                    group_history: Some(&history),
                    caller_ack: Some(&mut ack_context),
                    send_observer: Some(send_observer),
                    group_metadata_freshness: crate::cache::Freshness::Refresh,
                    device_freshness: crate::cache::Freshness::Refresh,
                    ..Default::default()
                },
            )
            .await;
        let recipient_fanout = sent.map_err(GroupDirectSendError::Send)?;

        let ack_result = wacore::runtime::timeout(
            &*self.runtime,
            std::time::Duration::from_secs(30),
            ack_receiver,
        )
        .await;
        let acknowledgement = match ack_result {
            Ok(Ok(ack)) => {
                parse_group_direct_ack(&ack, &request_id, to, ack_context.expected_phash.as_deref())
            }
            Ok(Err(_)) | Err(_) => GroupDirectAcknowledgement::Indeterminate,
        };
        Ok(GroupDirectSendOutcome {
            recipient_fanout,
            acknowledgement,
            retry_publication,
        })
    }

    /// Send a message built by this crate with an explicit stanza `edit`
    /// attribute and return the message in its [`SendResult`].
    ///
    /// `borrowed_stanza_id` names the outer stanza after another message, so
    /// the pipeline binds no ID-keyed state to it. `None` uses a fresh ID.
    pub(crate) fn send_built_message(
        &self,
        to: Jid,
        message: wa::Message,
        edit: EditAttribute,
        borrowed_stanza_id: Option<String>,
    ) -> impl Future<Output = Result<SendResult, SendError>> + '_ {
        // Own the protobuf outside the coroutine. Edit/revoke callers otherwise
        // retain its inline tree in every enclosing send future.
        let message = std::sync::Arc::new(message);
        self.send_shared_built_message(to, message, edit, borrowed_stanza_id)
    }

    async fn send_shared_built_message(
        &self,
        to: Jid,
        message: std::sync::Arc<wa::Message>,
        edit: EditAttribute,
        borrowed_stanza_id: Option<String>,
    ) -> Result<SendResult, SendError> {
        // Sampled here and lent down, the way `send_message_with_options_inner`
        // does it, so the send still names its message and stamps its instant
        // exactly once.
        let sent_at = SendInstant::from_runtime(&self.runtime);
        let borrowed_message_id = borrowed_stanza_id.is_some();
        let request_id = borrowed_stanza_id
            .unwrap_or_else(|| self.generate_message_id_at(sent_at.unix_secs_u64()));
        let result_to = to.clone();
        let recipient_fanout = self
            .send_message_impl(
                to,
                &message,
                SendPipelineOptions {
                    sent_at: Some(sent_at),
                    request_id: Some(&request_id),
                    edit: Some(edit),
                    extra_stanza_nodes: match wacore::send::message_meta_from_message(&message) {
                        Some(node) => vec![node],
                        None => Vec::new(),
                    },
                    borrowed_message_id,
                    ..Default::default()
                },
            )
            .await?;
        Ok(SendResult {
            message_id: crate::MessageId::try_from(request_id)?,
            to: result_to,
            recipient_fanout,
            message,
        })
    }

    fn prepare_history_bundle<'a>(
        &'a self,
        request: GroupDirectBranchRequest<'a>,
    ) -> wacore::runtime::BoxFuture<'a, Result<SendBranchOutput, SendError>> {
        box_send_branch(self.send_group_direct_branch(request))
    }

    fn authorize_history_publication<'a>(
        &'a self,
        group: &'a Jid,
        message: &'a wa::Message,
        history: &'a GroupHistorySend<'_>,
    ) -> wacore::runtime::BoxFuture<'a, Result<Option<u64>, SendError>> {
        Box::pin(self.validate_history_publication(
            group,
            message,
            history.recipients,
            history.mode,
        ))
    }

    async fn validate_history_publication(
        &self,
        group: &Jid,
        message: &wa::Message,
        recipients: Option<&[Jid]>,
        mode: crate::features::GroupHistoryShareKind,
    ) -> Result<Option<u64>, SendError> {
        let groups = crate::features::Groups::new(self);
        let crate::features::GroupHistorySendContext {
            metadata,
            limits,
            post_join_window,
        } = groups
            .group_history_send_context(group, mode)
            .await
            .map_err(|reason| {
                SendError::InvalidRequest(crate::error::InvalidSendRequest::StaleGroupHistory(
                    crate::error::GroupHistoryStale::LookupFailed(reason),
                ))
            })?;
        let now = self.runtime.wall_time_secs_u64();
        if !message.message_history_bundle.is_unset() {
            let recipients = recipients.unwrap_or_default();
            let deadline = match post_join_window {
                None if crate::features::group_history_audience_is_current(
                    &metadata.participants,
                    recipients,
                ) =>
                {
                    None
                }
                Some((threshold, newest)) => {
                    let own = self.persistence_manager.get_device_snapshot();
                    Some(
                        crate::features::group_history_post_join_deadline(
                            &metadata.participants,
                            recipients,
                            own.pn.as_ref(),
                            own.lid.as_ref(),
                            now,
                            threshold,
                            newest,
                        )
                        .ok_or(SendInternalError::GroupDirectRecipientNotMember)?,
                    )
                }
                None => return Err(SendInternalError::GroupDirectRecipientNotMember.into()),
            };
            let history_deadline = crate::features::group_history_bundle_deadline(
                message, limits, now,
            )
            .ok_or_else(|| {
                SendError::InvalidRequest(crate::error::InvalidSendRequest::StaleGroupHistory(
                    crate::error::GroupHistoryStale::AuthorizationExpired,
                ))
            })?;
            return Ok(Some(history_deadline.min(deadline.unwrap_or(u64::MAX))));
        } else if !crate::features::notice_receivers_are_current(message, &metadata.participants) {
            return Err(SendError::InvalidRequest(
                crate::error::InvalidSendRequest::StaleGroupHistory(
                    crate::error::GroupHistoryStale::NoticeRecipientLeftGroup,
                ),
            ));
        }
        Ok(None)
    }

    /// Serialize the retry payload and reserve its base audience
    /// charge atomically. Pure computation and one registry lock;
    /// no routing or discovery I/O. Synchronous: its temporaries
    /// stay on the call stack with no per-send allocation.
    /// Never inlined, so its frame stays out of the send future
    /// layout under every feature set.
    #[inline(never)]
    fn prepare_group_audience_reservation(
        &self,
        to: &Jid,
        request_id: &str,
        message: &wa::Message,
        borrowed_message_id: bool,
        is_scheduled: bool,
    ) -> Result<GroupAudienceReservation, SendError> {
        // One encode feeds retry cache and wire; mci-hoist re-encodes (folded context).
        let shared_content = message
            .message_context_info
            .is_unset()
            .then(|| std::sync::Arc::new(waproto::codec::message_to_vec(message)));
        // The retry record is written once, by the accepted ack,
        // reusing these already serialized bytes. A borrowed id
        // (edit) keeps the original send's record untouched and
        // reserves nothing.
        let retry_payload =
            if borrowed_message_id && !is_scheduled {
                None
            } else {
                Some(shared_content.clone().unwrap_or_else(|| {
                    std::sync::Arc::new(waproto::codec::message_to_vec(message))
                }))
            };
        // Reserve count plus the base charge atomically before
        // routing, discovery, and every send effect (pending cold
        // retry, rotation, preparation). The exact charge is topped
        // up from the addressed snapshot the send already resolves,
        // so no second resolver runs here and one permit covers
        // admission through the write.
        let audience_permit = match &retry_payload {
            Some(payload) if !wacore::send::contains_group_history_payload(message) => {
                Some(self.reserve_audience_permit(
                    to,
                    request_id,
                    crate::retry::audience_charge(payload.len(), std::iter::empty(), is_scheduled),
                )?)
            }
            _ => None,
        };
        Ok(GroupAudienceReservation {
            shared_content,
            retry_payload,
            audience_permit,
        })
    }

    pub(crate) async fn send_message_impl(
        &self,
        to: Jid,
        message: &wa::Message,
        options: SendPipelineOptions<'_>,
    ) -> Result<Option<RecipientFanout>, SendError> {
        let mut pipeline = Box::pin(self.send_message_impl_inner(to, message, options));
        std::future::poll_fn(move |cx| poll_send_pipeline(pipeline.as_mut(), cx)).await
    }

    #[cfg_attr(feature = "tracing", tracing::instrument(name = "wa.send.impl", level = "debug", skip_all, fields(to = %to.observe()), err(Debug)))]
    async fn send_message_impl_inner(
        &self,
        to: Jid,
        message: &wa::Message,
        options: SendPipelineOptions<'_>,
    ) -> Result<Option<RecipientFanout>, SendError> {
        let SendPipelineOptions {
            sent_at,
            request_id: request_id_override,
            peer,
            expected_peer_identity,
            send_scope,
            mut send_observer,
            edit,
            extra_stanza_nodes,
            stanza_type: stanza_type_override,
            group_metadata_freshness,
            device_freshness,
            borrowed_message_id,
            group_history,
            mut caller_ack,
            mut creation_sender,
        } = options;
        // Callers that already stamped their message hand the instant down; the
        // rest sample here so the pipeline below still has exactly one.
        let sent_at = sent_at.unwrap_or_else(|| SendInstant::from_runtime(&self.runtime));
        let send_generation = send_scope.as_ref().map_or_else(
            || {
                self.connection_generation
                    .load(std::sync::atomic::Ordering::Acquire)
            },
            |scope| scope.generation,
        );
        // Sampled with the generation, and only for caller-owned attempts:
        // the live marking wait and the detached settler share this handle
        // instead of subscribing after the write, when a reconnect may
        // already have swapped in a successor signal. It rides in the
        // context from here, so the pipeline future does not carry it as
        // a separate local across every await.
        if let Some(context) = caller_ack.as_deref_mut() {
            context.shutdown = Some(
                send_scope
                    .as_ref()
                    .and_then(|scope| scope.shutdown.clone())
                    .unwrap_or_else(|| self.connection_shutdown_signal()),
            );
        }
        let is_scheduled = caller_ack
            .as_ref()
            .is_some_and(|context| context.has_scheduled_wire());
        // A DM cancel carries no publish wire, but its phash repair still
        // gates the resend on identity continuity, so it needs the same
        // captured snapshot a publish gets; the default's absent tokens
        // would make the repair exit before sending.
        let is_scheduled_cancel = caller_ack
            .as_ref()
            .is_some_and(|context| context.scheduled_cancel_rkid.is_some());
        let group_identity = if to.is_group() || is_scheduled || is_scheduled_cancel {
            group_repair::GroupIdentitySnapshot::capture(self)
        } else {
            group_repair::GroupIdentitySnapshot::default()
        };
        validate_extra_stanza_nodes(&extra_stanza_nodes)?;
        if expected_peer_identity.is_some() && (!peer || to.is_group()) {
            return Err(SendError::InvalidRequest(
                crate::error::InvalidSendRequest::WrongChatKind {
                    operation: "send with expected identity",
                    jid: Some(to.clone()),
                    required: crate::error::ChatRequirement::PeerSend,
                },
            ));
        }
        if request_id_override.is_some_and(str::is_empty) {
            return Err(SendError::InvalidRequest(
                crate::error::InvalidSendRequest::EmptyField(crate::error::EmptyField::MessageId),
            ));
        }
        let group_history_notice =
            group_history.is_some_and(|history| history.recipients.is_none());
        if (wacore::send::contains_group_history_payload(message)
            && message.message_history_bundle.is_unset()
            && message.message_history_notice.is_unset())
            || (!message.message_history_bundle.is_unset()
                && group_history
                    .and_then(|history| history.recipients)
                    .is_none())
            || (!message.message_history_notice.is_unset() && !group_history_notice)
        {
            return Err(SendError::InvalidRequest(
                crate::error::InvalidSendRequest::StaleGroupHistory(
                    crate::error::GroupHistoryStale::RequiresAddWithHistoryApi,
                ),
            ));
        }
        if to.is_group()
            && let Some(protocol) = message.protocol_message.as_option()
            && protocol.r#type == Some(wa::message::protocol_message::Type::REVOKE)
            && let Some(key) = protocol.key.as_option()
            && key.from_me == Some(true)
            && let Some(id) = key.id.as_deref()
        {
            self.cancel_group_message_repair(&to, id);
        }
        // Newsletters are plaintext channels and never use the E2E path. Text
        // sends go through the <plaintext> branch in send_message_with_options;
        // edit/revoke have dedicated plaintext methods (newsletter().edit_message
        // / revoke_message). A newsletter JID here is a mis-routed pin/edit/revoke
        // (pin is not a channel op), so reject it.
        if to.is_newsletter() {
            return Err(SendError::InvalidRequest(
                crate::error::InvalidSendRequest::WrongChatKind {
                    operation: "send",
                    jid: Some(to.clone()),
                    required: crate::error::ChatRequirement::NotNewsletter,
                },
            ));
        }
        // Broadcast list JIDs have no sender in this client. Without this
        // guard a list JID falls into the DM branch and spends
        // device-resolution IQs on a destination nothing can encrypt for.
        // status@broadcast is a different JID class and stays on its own
        // paths below.
        if to.is_broadcast_list() {
            return Err(SendError::InvalidRequest(
                crate::error::InvalidSendRequest::WrongChatKind {
                    operation: "send",
                    jid: Some(to.clone()),
                    required: crate::error::ChatRequirement::NotBroadcastList,
                },
            ));
        }

        // status@broadcast reactions fan out pairwise to the author's devices;
        // status posts keep going through send_status_message (owns recipients).
        let (to, is_status_addon) = if to.is_status_broadcast() {
            let author = message
                .reaction_message
                .as_option()
                .and_then(|rm| rm.key.as_option())
                .and_then(|k| k.participant.as_ref())
                .and_then(|p| p.parse::<Jid>().ok())
                .filter(|jid| jid.is_pn() || jid.is_lid())
                .ok_or_else(|| {
                    SendError::InvalidRequest(crate::error::InvalidSendRequest::MissingMaterial(
                        crate::error::MissingMaterial::StatusReactionAuthor,
                    ))
                })?;
            (author, true)
        } else {
            (to, false)
        };

        // Generate request ID early (doesn't need lock). This frame owns the
        // only copy for the whole send: the branch builders, the phash waiter
        // and the messageSecret persistence all borrow it, so a send names its
        // message exactly once no matter how many stages read that name.
        let generated_request_id;
        let request_id: &str = match request_id_override {
            Some(id) => id,
            None => {
                generated_request_id = self.generate_message_id_at(sent_at.unix_secs_u64());
                &generated_request_id
            }
        };

        // Dispatch to a concrete boxed future per branch: this function's own
        // frame stays small (prologue + epilogue), and a DM send never
        // allocates the group branch's state machine, which dominated the old
        // single-future layout.
        let skip_retry_cache = borrowed_message_id || is_scheduled || group_history_notice;
        let SendBranchOutput {
            node: stanza_to_send,
            msg_secret: mut outbound_msg_secret,
            group_sender_identity: outbound_group_sender_identity,
            skdm_update,
            mut distribution_guard,
            issue_tc_token_after_send: should_issue_tc_token_after_send,
            ack_phash,
            recipient_fanout,
            dm_devices: covered_dm_devices,
            group_devices,
            requires_connection_generation_check,
            dm_unreached,
            retry_payload,
            audience_permit,
        } = if peer && !to.is_group() {
            box_send_branch(self.send_peer_branch(&to, message, request_id, expected_peer_identity))
                .await?
        } else if let Some(history) = group_history
            && let Some(recipients) = history.recipients
        {
            if !to.is_group() {
                return Err(SendError::InvalidRequest(
                    crate::error::InvalidSendRequest::WrongChatKind {
                        operation: "group-direct fanout",
                        jid: Some(to.clone()),
                        required: crate::error::ChatRequirement::GroupChat,
                    },
                ));
            }
            (history.prepare_bundle)(
                self,
                GroupDirectBranchRequest {
                    to: &to,
                    message,
                    request_id,
                    recipients,
                },
            )
            .await?
        } else if to.is_group() {
            box_send_branch(self.send_group_branch(GroupBranchRequest {
                observer: &mut send_observer,
                to: &to,
                message,
                request_id,
                edit,
                extra_stanza_nodes: &extra_stanza_nodes,
                group_metadata_freshness,
                device_freshness,
                borrowed_message_id: skip_retry_cache,
                is_scheduled,
            }))
            .await?
        } else {
            box_send_branch(self.send_dm_branch(DmBranchRequest {
                to: &to,
                message,
                request_id,
                sent_at,
                edit,
                extra_stanza_nodes,
                is_status_addon,
                device_freshness,
                borrowed_message_id: skip_retry_cache,
                creation_sender: creation_sender.as_deref_mut(),
            }))
            .await?
        };

        if let Some(capture) = creation_sender
            && let Some(sender) = outbound_group_sender_identity.as_ref()
        {
            *capture = Some(sender.clone());
        }

        // The outbound advance must be durable BEFORE the stanza hits the wire:
        // reusing an outbound counter reuses its message key + IV. Counters are
        // leased in batches (see `SessionRecord::reserve_sender_chain_counters`),
        // so most sends are already covered by a durable lease and only
        // schedule the coalesced write-behind; a send that raised either lease
        // flushes synchronously, and a persistence failure must abort the send
        // rather than transmit an advance we couldn't save.
        let pending_stanza = stanza_to_send.begin_commit();
        let confirmation = if let Some(devices) = covered_dm_devices
            .as_ref()
            .map(|fanout| fanout.devices.as_ref())
        {
            self.confirm_signal_state_pre_wire(Some(devices)).await?
        } else if let Some(group_sender) = outbound_group_sender_identity.as_ref() {
            self.confirm_signal_state_pre_wire_for_group(&to, group_sender)
                .await?
        } else {
            self.confirm_signal_state_pre_wire(None).await?
        };
        let mut stanza_to_send = pending_stanza.confirm(confirmation).into_payload();

        // A borrowed id must not register a phash ack-waiter: the waiter map is
        // keyed by outer stanza id, so it would overwrite the original send's
        // waiter (either ack could resolve the wrong send, and the older timeout
        // could remove the replacement). The edit's own ack is best-effort.
        // Registered before the stanza goes out: the ack can arrive while
        // send_node is still returning, and a waiter installed afterwards would
        // miss it.
        // Keying the waiter off `request_id` rather than re-reading the stanza
        // is only sound while every branch stamps the id it was handed; assert
        // that instead of paying an owned copy of an attribute we already have.
        debug_assert_eq!(
            stanza_to_send.attrs().optional_string("id").as_deref(),
            Some(request_id),
            "branch stanza must carry the id this send was named with"
        );
        if (!message.message_history_bundle.is_unset()
            || !message.message_history_notice.is_unset())
            && let Some(history) = group_history
            && let Some(deadline) =
                (history.authorize_publication)(self, &to, message, history).await?
        {
            send_observer = Some(Box::new(
                crate::send_observer::InternalSendObserver::HistoryDeadline(
                    HistoryDeadlineObserver {
                        runtime: self.runtime.clone(),
                        deadline,
                        inner: send_observer,
                    },
                ),
            ));
        }
        if (group_devices.is_some() || requires_connection_generation_check)
            && self
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire)
                != send_generation
        {
            return Err(SendInternalError::ConnectionChangedDuringGroupPrepare.into());
        }
        // The chain a rollback debt will be stamped with, read while
        // the distribution guard still serializes rotation. Only a
        // distributing group send can owe that debt.
        let distributed_chain = match (
            to.is_group(),
            skdm_update
                .as_ref()
                .is_some_and(|update| !update.devices.is_empty()),
            outbound_group_sender_identity.as_ref(),
        ) {
            (true, true, Some(sender)) => {
                Box::pin(self.own_sender_chain(&to.to_string(), sender)).await
            }
            _ => None,
        };
        let caller_handles_ack = caller_ack.is_some();
        // Capture a scheduled publish's exact stored bytes before
        // publication; the accepted ack registers the write handoff
        // and transfers ownership to its detached writer.
        let snapshot_payload = if to.is_group()
            && ack_phash.is_some()
            && retry_payload.is_some()
            && !wacore::send::contains_group_history_payload(message)
        {
            let has_scheduled_wire = caller_ack
                .as_deref()
                .is_some_and(|context| context.has_scheduled_wire());
            // A scheduled publish binds only its exact captured
            // stored bytes; falling back to plain bytes would strip
            // the scheduled wrapper from the unit the evidence
            // belongs to, so a failed capture binds nothing.
            if has_scheduled_wire {
                self.recent_message_bytes(&to, request_id).await
            } else {
                retry_payload.clone()
            }
        } else {
            retry_payload.clone()
        };
        let mut ack_marking_record: Option<MarkedDevicesRecord> = None;
        if let Some(context) = caller_ack.as_deref_mut() {
            context.expected_phash = ack_phash.clone();
            if let Some(scheduled) = context.scheduled_wire() {
                let device = self.persistence_manager.get_device_snapshot();
                outbound_msg_secret = scheduled.apply(
                    &mut stanza_to_send,
                    request_id,
                    to.is_group().then_some(&to),
                    device.pn.as_ref(),
                );
            }
            // A cancel carries no `ScheduledWire` but is still a group stanza
            // that can distribute an SKDM, so a 420/421 must roll it back too,
            // and a DM cancel still needs its repair context for a mismatch.
            // The caller decides whether a phash mismatch also repairs:
            // group sends resend on mismatch, unschedule included.
            if (context.has_scheduled_wire()
                || to.is_group()
                || context.scheduled_cancel_rkid.is_some())
                && let Some(expected) = &ack_phash
            {
                // A non-publish caller-owned send (an unschedule) retains its
                // payload for the repair: with a DB-only retry cache a failed
                // store still lets the stanza out, and the repair would
                // otherwise find no row to resend from.
                let resend_payload = (!context.has_scheduled_wire() && to.is_group())
                    .then(|| std::sync::Arc::new(waproto::codec::message_to_vec(message)));
                let group = group_devices
                    .clone()
                    .map(|devices| group_repair::GroupSendSnapshot {
                        connection_generation: send_generation,
                        identity: group_identity,
                        devices,
                        message_secret: outbound_msg_secret,
                        addressing_mode: if outbound_group_sender_identity
                            .as_ref()
                            .is_some_and(Jid::is_lid)
                        {
                            AddressingMode::Lid
                        } else {
                            AddressingMode::Pn
                        },
                        chain: distributed_chain,
                        pending_seq: self.sender_key_pending_seq(),
                        retry_payload: snapshot_payload.clone(),
                        audience_permit: audience_permit.clone(),
                    });
                let (dm_devices, dm_primary) = covered_dm_devices
                    .clone()
                    .map(|send| (send.devices, send.primary.map(Box::new)))
                    .unzip();
                context.repair = Some(ScheduledAckRepair {
                    generation: send_generation,
                    dm_primary: dm_primary.flatten(),
                    identity: group_identity,
                    waiter: crate::client::PhashWaiter {
                        expected: expected.clone(),
                        jid: to.clone(),
                        invalidate_group_cache: to.is_group(),
                        dm_devices,
                        // Group rollbacks un-mark from the marked record,
                        // and group mismatch repair uses the send
                        // snapshot, so the planned list is not cloned
                        // here. DM mismatch repair still needs it.
                        ack_devices: if to.is_group() {
                            Vec::new()
                        } else {
                            dm_unreached.clone()
                        },
                        registered_epoch: 0,
                    },
                    group,
                    resend_payload,
                    marked_devices: {
                        // Only a group attempt that can mark sender-key
                        // devices allocates tracking. DM repairs never
                        // read the record, and a group attempt with no
                        // SKDM devices to mark has nothing to record.
                        let marked = (to.is_group()
                            && skdm_update
                                .as_ref()
                                .is_some_and(|update| !update.devices.is_empty()))
                        .then(|| std::sync::Arc::new(std::sync::Mutex::new(None)));
                        ack_marking_record = marked.clone();
                        marked
                    },
                });
            }
        }
        let ack_message_id = if !borrowed_message_id
            && !caller_handles_ack
            && let Some(phash) = ack_phash
        {
            // Group refresh and message resend have separate lifetimes.
            let invalidate_group = to.is_group();
            if let Some(devices) = group_devices {
                let mut waiters = self.response_waiters_guard();
                let registered_epoch = waiters.current_epoch();
                waiters.insert(
                    request_id.to_string(),
                    crate::client::ResponseWaiter::GroupPhash(
                        crate::client::PhashWaiter {
                            expected: phash,
                            jid: to.clone(),
                            invalidate_group_cache: true,
                            dm_devices: None,
                            ack_devices: skdm_update
                                .as_ref()
                                .map(|update| update.devices.clone())
                                .unwrap_or_default(),
                            registered_epoch,
                        },
                        Box::new(group_repair::GroupSendSnapshot {
                            connection_generation: send_generation,
                            identity: group_identity,
                            devices,
                            message_secret: outbound_msg_secret,
                            addressing_mode: if outbound_group_sender_identity
                                .as_ref()
                                .is_some_and(Jid::is_lid)
                            {
                                AddressingMode::Lid
                            } else {
                                AddressingMode::Pn
                            },
                            chain: distributed_chain,
                            pending_seq: self.sender_key_pending_seq(),
                            retry_payload: snapshot_payload.clone(),
                            audience_permit: audience_permit.clone(),
                        }),
                    ),
                );
            } else {
                self.register_phash_waiter(
                    request_id,
                    phash,
                    to.clone(),
                    invalidate_group,
                    covered_dm_devices,
                    dm_unreached,
                );
            }
            Some(request_id)
        } else {
            None
        };

        // Server expects the outer `to` as the broadcast chat even though
        // encryption targeted the author's devices (mirrors incoming `from`).
        if is_status_addon {
            stanza_to_send.attrs.insert("to", Jid::status_broadcast());
        }
        if let Some(t) = stanza_type_override {
            stanza_to_send.attrs.insert("type", t.as_wire());
        }

        let send = match send_scope {
            Some(scope) => {
                Box::pin(self.send_node_observed_in_scope(
                    stanza_to_send,
                    send_observer,
                    scope.generation,
                    scope.socket,
                ))
                .await
            }
            None => Box::pin(self.send_node_observed(stanza_to_send, send_observer)).await,
        };
        if let Err(e) = send {
            if let Some(msg_id) = ack_message_id {
                self.response_waiters_guard().remove(msg_id);
            }
            return Err(e.into());
        }
        // The stanza is on the wire: hand caller-owned ack state to its
        // settler now, before the post-write awaits below can be cancelled
        // with this future. Sender-key marking still runs here, ahead of
        // any rollback the settler starts on the ack. The live marking
        // wait keeps its own clone of the pre-write handle; the context
        // copy moves to the settler.
        let mut live_shutdown = None;
        if let Some(context) = caller_ack
            && let Some(detach) = context.detach.take()
        {
            live_shutdown = context.shutdown.clone();
            detach(std::mem::take(context));
        }
        // Skip when the stanza id is borrowed from another message: binding the
        // outbound secret under the borrowed id would overwrite the original
        // message's secret (breaking later reactions/poll votes on it).
        if !borrowed_message_id && let Some(secret) = outbound_msg_secret.as_ref() {
            let sender = match outbound_group_sender_identity {
                Some(s) => Some(s),
                None => self.dm_sender_identity_for(&to).await,
            };
            if let Some(sender) = sender {
                let is_bot_chat = to.is_bot();
                let class = wacore::msg_secret::classify(message, is_bot_chat);
                Box::pin(
                    self.persist_outbound_msg_secret(
                        &to, &sender, request_id, secret, class, sent_at,
                    ),
                )
                .await;
            }
        }

        if let Some(update) = skdm_update {
            // Caller-owned group marking runs as a small owned operation
            // holding the distribution guard until the durable write,
            // the cache invalidation inside it, and the record update
            // all complete. Dropping this caller future mid-marking
            // cannot strand a committed warm write with an empty record
            // for the rollback to miss. Other paths apply inline below.
            if let Some(record) = &ack_marking_record
                && let Some(client) = self.self_weak.get().and_then(|weak| weak.upgrade())
            {
                let done_rx = self.spawn_owned_skdm_marking(
                    client,
                    *update,
                    std::sync::Arc::clone(record),
                    distribution_guard.take(),
                );
                // The caller stops waiting here on shutdown or the
                // bounded deadline. The owned operation keeps the
                // guard and finishes the admitted write regardless.
                let bounded = wacore::runtime::timeout(&*self.runtime, OWNED_MARKING_WAIT, done_rx);
                let shutdown_signal = live_shutdown
                    .clone()
                    .unwrap_or_else(|| self.connection_shutdown_signal());
                let shutdown = wacore::runtime::wait_for_shutdown(&shutdown_signal);
                futures::pin_mut!(bounded, shutdown);
                let _ = futures::future::select(bounded, shutdown).await;
            } else {
                Box::pin(self.apply_skdm_update(
                    *update,
                    ack_marking_record.as_ref(),
                    MarkingOwnership::Owned,
                    &mut distribution_guard,
                ))
                .await;
            }
        }
        // Warm marking is visible; a waiting cold send may now re-resolve.
        drop(distribution_guard);

        // Issue new tc token after send if a bucket boundary was crossed.
        // Fire-and-forget so send_message returns without waiting for the IQ
        if should_issue_tc_token_after_send {
            if let Some(client) = self.self_weak.get().and_then(|w| w.upgrade()) {
                let target = to;
                self.runtime
                    .spawn(Box::pin(async move {
                        client.issue_tc_token_after_send(&target).await;
                    }))
                    .detach();
            } else {
                log::debug!(target: "Client/TcToken", "Skipping fire-and-forget issuance: client dropped");
            }
        }

        Ok(recipient_fanout)
    }

    /// Peer branch of [`Self::send_message_impl`]: own-device sync messages,
    /// never groups.
    async fn send_peer_branch(
        &self,
        to: &Jid,
        message: &wa::Message,
        request_id: &str,
        expected_identity: Option<IdentityKeyBytes>,
    ) -> Result<SendBranchOutput, SendError> {
        let node = {
            // Peer messages are only valid for individual users, not groups
            // Resolve encryption JID and acquire lock ONLY for encryption
            let encryption_jid = self.resolve_encryption_jid(to).await;
            let signal_addr = encryption_jid.to_protocol_address();

            let _account_guard = self.lock_companion_account(&encryption_jid).await;

            let session_mutex = self.session_lock_for(signal_addr.as_str()).await;
            let _session_guard = session_mutex.lock().await;

            let mut store_adapter = self.signal_adapter();

            let device_snapshot = self.persistence_manager.get_device_snapshot();
            if let Some(expected) = expected_identity {
                use wacore::libsignal::protocol::SessionStore as _;
                let cached = self
                    .signal_cache
                    .get_identity(&signal_addr, device_snapshot.backend.as_ref())
                    .await?
                    .ok_or(SendInternalError::ProvenPeerIdentityMissing)?;
                let record = store_adapter
                    .session_store
                    .load_session(&signal_addr)
                    .await?
                    .ok_or(SendInternalError::ProvenPeerSessionMissing)?;
                let remote = record
                    .session_state()
                    .ok_or(SendInternalError::ProvenPeerSessionMissingState)?
                    .remote_identity_key()
                    .map_err(|_| SendInternalError::ProvenPeerSessionInvalidIdentity)?
                    .ok_or(SendInternalError::ProvenPeerSessionMissingRemoteIdentity)?;
                // Both comparisons bind public identity keys to the confirmed peer.
                if cached.as_ref() != expected.as_bytes() as &[u8]
                    || remote.public_key().public_key_bytes() != expected.as_bytes()
                {
                    return Err(SendInternalError::PeerIdentityChangedAfterProof.into());
                }
            }
            wacore::send::prepare_peer_stanza_for_role(
                &mut store_adapter.session_store,
                &mut store_adapter.identity_store,
                to.clone(),
                &signal_addr,
                message,
                request_id,
                device_snapshot.account.as_deref(),
                self.sending_identity_role(),
            )
            .await?
        };
        Ok(SendBranchOutput::stanza_only(node))
    }

    /// Group branch of [`Self::send_message_impl`]: sender-key encryption,
    /// SKDM distribution and the cold/rotation single-flight.
    async fn send_group_branch(
        &self,
        request: GroupBranchRequest<'_>,
    ) -> Result<SendBranchOutput, SendError> {
        let GroupBranchRequest {
            observer,
            to,
            message,
            request_id,
            edit,
            extra_stanza_nodes,
            group_metadata_freshness,
            device_freshness,
            borrowed_message_id,
            is_scheduled,
        } = request;
        let topology_generation = self.device_topology.current();
        // Every arm of the prepare match below assigns these four.
        let outbound_msg_secret: Option<wacore::types::message_secret::MessageSecret>;
        let outbound_group_sender_identity: Option<Jid>;
        let skdm_update: Option<Box<SkdmUpdate>>;
        // A group stanza carries a phash on every send, and the server answers
        // with its own. `WAWebSendGroupSkmsgJob` compares them and, on a
        // mismatch, re-queries the group and resends to the devices it missed;
        // this is the only signal a bot gets that its participant device set is
        // stale without a member sending something first.
        let group_ack_phash: Option<wacore_binary::CompactString>;
        let group_devices;
        let retry_payload: Option<std::sync::Arc<Vec<u8>>>;
        let audience_permit: Option<crate::retry::AudiencePermit>;
        let mut distribution_guard: Option<async_lock::MutexGuardArc<()>> = None;
        let sender_revision;
        let node = {
            // Serializing the payload is pure computation, so it
            // and the atomic base reservation run before any
            // routing or discovery I/O of this send.
            let reservation = self.prepare_group_audience_reservation(
                to,
                request_id,
                message,
                borrowed_message_id,
                is_scheduled,
            )?;
            let shared_content = reservation.shared_content;
            retry_payload = reservation.retry_payload;
            audience_permit = reservation.audience_permit;

            // No send-level lock: encrypt_group_message serializes the
            // sender-key chain advance per (group, sender) at the cipher.
            let routing = self
                .groups()
                .routing_for_send(to, group_metadata_freshness)
                .await?;
            if routing.info.is_restricted_chat()
                && restricted_for_role(self.sending_identity_role())
            {
                return Err(SendInternalError::RestrictedChat.into());
            }
            if !routing.roster_is_current() {
                return Err(SendInternalError::GroupMembershipChanged.into());
            }
            let group_info = std::sync::Arc::clone(&routing.info);

            // Borrow from the held snapshot: no field clones, the Arc keeps it alive.
            let (device_snapshot, _, revision) = self
                .persistence_manager
                .get_device_snapshot_and_sender_revisions();
            sender_revision = revision;
            let account_info = &device_snapshot.account;
            let own_jid = device_snapshot
                .pn
                .as_ref()
                .ok_or(ClientError::NotLoggedIn)?;
            let own_lid = device_snapshot
                .lid
                .as_ref()
                .ok_or(SendInternalError::MissingOwnLidForGroup)?;

            let to_str = to.to_string();
            let (own_sending_jid, _) = match group_info.addressing_mode {
                AddressingMode::Lid => (own_lid.clone(), "lid"),
                AddressingMode::Pn => (own_jid.clone(), "pn"),
            };
            self.retry_pending_sender_key_cold(to, &to_str, Some(&own_sending_jid))
                .await?;
            if sender_revision != self.persistence_manager.group_sender_revision() {
                return Err(crate::usync::DeviceSyncError::from(
                    crate::usync::DeviceSyncErrorKind::StaleDeviceResponse,
                )
                .into());
            }

            // Keep retries on the sender snapshot that supplied the account
            // and addressing, even when its PN stayed the same.
            let resolve_roster = async |info: &wacore::client::context::GroupRoutingInfo,
                                        freshness| {
                let mut lookup = std::pin::pin!(self.resolve_group_devices_uncached(
                    info,
                    &own_sending_jid,
                    freshness,
                ));
                self.race_group_sender_retirement(sender_revision, lookup.as_mut())
                    .await
            };
            let resolve_targets = async || {
                let mut lookup = std::pin::pin!(async {
                    Ok(self
                        .resolve_skdm_targets_memoized(to, &to_str, &routing.info, &own_sending_jid)
                        .await)
                });
                self.race_group_sender_retirement(sender_revision, lookup.as_mut())
                    .await
            };

            // Memo identity must be the CACHED Arc: ensure_self_in_group clones
            // a fresh GroupRoutingInfo whenever self is absent from the snapshot, which
            // would make the memo miss on every send to such groups. The memoized
            // resolver applies the same self-append internally.
            let refreshed_devices = if device_freshness == crate::cache::Freshness::Refresh {
                Some(resolve_roster(&routing.info, crate::cache::Freshness::Refresh).await?)
            } else {
                None
            };
            // resolve_skdm_targets and prepare_group_stanza both read the
            // participant list and expect self to be present.
            let group_info = ensure_self_in_group(group_info, &own_sending_jid);

            // Side-effect-free cold check: does the sender key record exist,
            // and has its chain advanced past the rotation threshold? Reads
            // the record without deleting anything, so a false positive (a
            // concurrent send already rotating/recreating) costs only the
            // re-check under the lock below.
            use wacore::libsignal::store::sender_key_name::SenderKeyName;
            let sender_address = own_sending_jid.to_protocol_address();
            let sender_key_name = SenderKeyName::from_parts(&to_str, sender_address.as_str());
            // WA Web posts SenderKeyExpired with `PERIODIC_ROTATION` after
            // a chain advances past a threshold. Captured-js doesn't show
            // the value; 1000 mirrors common Signal hygiene defaults.
            const SENDER_KEY_ROTATION_THRESHOLD: u32 = 1000;
            let read_sender_key_state = || async {
                let record = self
                    .signal_cache
                    .get_sender_key(&sender_key_name, &*device_snapshot.backend)
                    .await?;
                let chain_identity = record
                    .as_deref()
                    .and_then(wacore::send::SenderChainIdentity::from_record);
                let key_exists = chain_identity.is_some();
                // Read the chain iteration through the shared `Arc` without cloning
                // the record: borrow the current state instead of `*_mut().cloned()`.
                let needs_rotation = key_exists
                    && record
                        .as_ref()
                        .and_then(|record| record.sender_key_state().ok())
                        .and_then(|state| state.sender_chain_key())
                        .is_some_and(|chain| chain.iteration() >= SENDER_KEY_ROTATION_THRESHOLD);
                Ok::<
                    (bool, bool, Option<wacore::send::SenderChainIdentity>),
                    wacore::store::signal_cache::SenderKeyCacheError,
                >((key_exists, needs_rotation, chain_identity))
            };

            let (key_exists, needs_rotation, mut expected_chain) = read_sender_key_state().await?;
            let mut force_skdm = !key_exists || needs_rotation;
            if force_skdm {
                // Serialize the whole rotation/redistribution under the
                // per-group guard and RE-CHECK once inside it: a send that
                // merely raced the winner's delete->recreate window sees the
                // fresh record here and downgrades to a warm send instead of
                // redistributing to every member again.
                distribution_guard = Some(self.group_distribution_lock_bounded(to).await?);
                let (key_exists, needs_rotation, chain_identity) = read_sender_key_state().await?;
                expected_chain = chain_identity;
                force_skdm = !key_exists || needs_rotation;
                if force_skdm {
                    if !routing.can_distribute(self, to) {
                        return Err(SendInternalError::GroupMembershipChanged.into());
                    }
                    self.reset_sender_key_device_tracking(&to_str).await?;
                    if needs_rotation {
                        log::info!(
                            "Periodic sender-key rotation for {} (chain iteration >= {SENDER_KEY_ROTATION_THRESHOLD})",
                            to.observe()
                        );
                        self.signal_cache
                            .delete_sender_key(sender_key_name.cache_key())
                            .await;
                    }
                } else {
                    distribution_guard = None;
                }
            }

            // Determine which devices need SKDM distribution using the unified
            // per-device sender key map (matches WA Web's participant.senderKey Map).
            // `all_devices_for_phash` carries the FULL resolved set so the phash
            // covers every device + self even on a warm send (WA Web sends a
            // phash on every group send); `skdm_target_devices` is the subset
            // still missing the key. Cold sends derive both from the same snapshot.
            let (all_devices_for_phash, skdm_target_devices): (
                Option<GroupDeviceSnapshot>,
                Option<Vec<Jid>>,
            ) = if force_skdm {
                (refreshed_devices.map(GroupDeviceSnapshot::Owned), None)
            } else {
                let initial_targets = match refreshed_devices {
                    Some(all) => {
                        let all = GroupDeviceSnapshot::Owned(all);
                        let cached_map = self.skdm_device_map(&to_str).await;
                        let needs = self.filter_skdm_targets(
                            &to_str,
                            all.as_ref().devices(),
                            &cached_map,
                            &own_sending_jid,
                        );
                        Some((all, needs))
                    }
                    None => resolve_targets()
                        .await?
                        .map(|(all, needs)| (GroupDeviceSnapshot::Shared(all), needs)),
                };
                match initial_targets {
                    Some((all, needs)) if needs.is_empty() => (Some(all), Some(needs)),
                    // Own devices are never memoized warm, so they re-receive
                    // their SKDM on every send by design — own-only needs IS
                    // the warm steady state, not a cold group: no distribution
                    // guard, no cache invalidation, no re-resolve.
                    Some((all, needs))
                        if skdm_needs_only_own_devices(&needs, Some(own_jid), Some(own_lid)) =>
                    {
                        (Some(all), Some(needs))
                    }
                    Some((first_all, first_needs)) => {
                        // Cold: wait for any in-flight distribution, then
                        // re-resolve. The loser usually finds every device
                        // already marked warm by the winner and downgrades to a
                        // plain skmsg send; if the winner failed, the targets
                        // are still cold and this send distributes normally.
                        distribution_guard = Some(self.group_distribution_lock_bounded(to).await?);
                        // Force a DB re-read: a concurrent warm send may have
                        // started the cache init before the winner's marking
                        // landed and then published that stale (empty) map,
                        // which would otherwise turn this into a full
                        // re-distribution to every member.
                        self.sender_key_device_cache.invalidate(&to_str).await;
                        match resolve_targets().await? {
                            Some((all, needs)) => {
                                // Fully warm OR down to the own-only steady
                                // state: nothing left that needs the
                                // single-flight, release it before the send.
                                if needs.is_empty()
                                    || skdm_needs_only_own_devices(
                                        &needs,
                                        Some(own_jid),
                                        Some(own_lid),
                                    )
                                {
                                    distribution_guard = None;
                                }
                                (Some(GroupDeviceSnapshot::Shared(all)), Some(needs))
                            }
                            // Transient re-resolve failure: keep the first
                            // resolve's targets rather than silently sending
                            // without the distribution it already knew was
                            // needed.
                            None => (Some(first_all), Some(first_needs)),
                        }
                    }
                    None => (None, None),
                }
            };

            let addressed = match all_devices_for_phash {
                Some(GroupDeviceSnapshot::Shared(all)) => all,
                Some(GroupDeviceSnapshot::Owned(all)) => std::sync::Arc::new(all),
                None => std::sync::Arc::new(
                    resolve_roster(&group_info, crate::cache::Freshness::CachePreferred).await?,
                ),
            };
            let skdm_target_devices = match skdm_target_devices {
                Some(targets) => targets,
                None if force_skdm => group_distribution_targets(&addressed, &own_sending_jid),
                None => {
                    // Same single-flight as the cold path: a 420/421 rollback
                    // takes this guard, so it must wait for this send's marking.
                    if distribution_guard.is_none() {
                        distribution_guard = Some(self.group_distribution_lock_bounded(to).await?);
                    }
                    let cached_map = self.skdm_device_map(&to_str).await;
                    let targets = self.filter_skdm_targets(
                        &to_str,
                        addressed.devices(),
                        &cached_map,
                        &own_sending_jid,
                    );
                    if targets.is_empty()
                        || skdm_needs_only_own_devices(&targets, Some(own_jid), Some(own_lid))
                    {
                        distribution_guard = None;
                    }
                    targets
                }
            };
            let can_prepare = if skdm_target_devices.is_empty() {
                routing.roster_is_current()
            } else {
                routing.can_distribute(self, to)
            };
            if !can_prepare {
                return Err(SendInternalError::GroupMembershipChanged.into());
            }
            // Top up the reservation to the final addressed set
            // before preparation. The set may have changed since
            // admission; growing is the only permitted direction.
            if let (Some(permit), Some(payload)) = (&audience_permit, &retry_payload) {
                let final_charge =
                    crate::retry::audience_charge_for(payload.len(), &addressed, is_scheduled);
                permit.grow_to(final_charge)?;
            }
            let mut store_adapter = self.signal_adapter();
            let mut stores = store_adapter.as_signal_stores();
            let node = match wacore::send::prepare_group_stanza_with_expected_chain(
                &*self.runtime,
                &mut stores,
                self,
                wacore::send::GroupStanzaRequest {
                    group: &group_info,
                    own_jid,
                    own_lid,
                    account: account_info.as_deref(),
                    to,
                    message,
                    message_id: request_id,
                    force_distribution: force_skdm,
                    distribution_targets: Some(skdm_target_devices),
                    distribution_policy: wacore::send::SenderKeyDistributionPolicy::PrimaryRequired,
                    phash_devices: Some(&addressed),
                    edit: edit.as_ref(),
                    extra_nodes: extra_stanza_nodes,
                    pre_encoded: shared_content.as_deref().map(Vec::as_slice),
                },
                // A warm send's targets assume the chain read above; a forced
                // send creates or replaces it for the full addressed set.
                (!force_skdm).then_some(expected_chain).flatten(),
            )
            .await
            {
                Ok(prepared) => {
                    // Own devices are never marked warm (see
                    // `update_sender_key_devices`), so an own-only SKDM set —
                    // every warm send — would only be filtered back to nothing
                    // after a device snapshot; skip building the update for it.
                    let devices = if skdm_needs_only_own_devices(
                        &prepared.skdm_devices,
                        Some(own_jid),
                        Some(own_lid),
                    ) {
                        Vec::new()
                    } else {
                        prepared.skdm_devices
                    };
                    skdm_update = (!devices.is_empty() || !prepared.stale_device_users.is_empty())
                        .then(|| {
                            Box::new(SkdmUpdate {
                                topology_generation,
                                group_info: std::sync::Arc::clone(&routing.info),
                                to_str,
                                devices,
                                stale_users: prepared.stale_device_users,
                                sender: own_sending_jid.clone(),
                            })
                        });
                    outbound_msg_secret = prepared.message_secret;
                    outbound_group_sender_identity = Some(prepared.sender_identity);
                    group_ack_phash = prepared.phash;
                    group_devices = Some(addressed);
                    prepared.node
                }
                Err(e) => {
                    if let Some(SignalProtocolError::NoSenderKeyState(_)) = e.signal_error() {
                        log::warn!(
                            "No sender key for group {}, forcing distribution.",
                            to.observe()
                        );

                        // This retry redistributes, so it needs the same
                        // single-flight guard as a cold send (a warm send that
                        // lost its sender key arrives here without one).
                        if distribution_guard.is_none() {
                            distribution_guard =
                                Some(self.group_distribution_lock_bounded(to).await?);
                        }

                        // Re-check under the guard: a concurrent retry may have
                        // already recreated the key and marked the devices, in
                        // which case this send retries warm instead of clearing
                        // the tracking and redistributing to every member again.
                        let (key_recreated, _, recreated_chain) = read_sender_key_state().await?;
                        let warm_targets = if key_recreated {
                            self.sender_key_device_cache.invalidate(&to_str).await;
                            resolve_targets().await?
                        } else {
                            None
                        };
                        let (retry_force, retry_targets, retry_addressed) = match warm_targets {
                            Some((all, needs)) => (false, needs, all),
                            None => {
                                if !routing.can_distribute(self, to) {
                                    return Err(SendInternalError::GroupMembershipChanged.into());
                                }
                                self.reset_sender_key_device_tracking(&to_str).await?;
                                let targets =
                                    group_distribution_targets(&addressed, &own_sending_jid);
                                (true, targets, addressed)
                            }
                        };
                        if !retry_targets.is_empty() && !routing.can_distribute(self, to) {
                            return Err(SendInternalError::GroupMembershipChanged.into());
                        }
                        // The recovery snapshot can charge more than
                        // the admission snapshot; top up before the
                        // recovery preparation encrypts anything.
                        if let (Some(permit), Some(payload)) = (&audience_permit, &retry_payload) {
                            let final_charge = crate::retry::audience_charge_for(
                                payload.len(),
                                &retry_addressed,
                                is_scheduled,
                            );
                            permit.grow_to(final_charge)?;
                        }

                        let retry_prepared =
                            wacore::send::prepare_group_stanza_with_expected_chain(
                                &*self.runtime,
                                &mut stores,
                                self,
                                wacore::send::GroupStanzaRequest {
                                    group: &group_info,
                                    own_jid,
                                    own_lid,
                                    account: account_info.as_deref(),
                                    to,
                                    message,
                                    message_id: request_id,
                                    force_distribution: retry_force,
                                    distribution_targets: Some(retry_targets),
                                    distribution_policy:
                                        wacore::send::SenderKeyDistributionPolicy::PrimaryRequired,
                                    phash_devices: Some(&retry_addressed),
                                    edit: edit.as_ref(),
                                    extra_nodes: extra_stanza_nodes,
                                    pre_encoded: shared_content.as_deref().map(Vec::as_slice),
                                },
                                // A warm retry encrypts only under the recreated
                                // chain read under the guard above; a forced retry
                                // distributes to the full addressed set.
                                (!retry_force).then_some(recreated_chain).flatten(),
                            )
                            .await;
                        let retry_prepared = match retry_prepared {
                            Ok(prepared) => prepared,
                            Err(retry_error) => {
                                drop(distribution_guard);
                                self.invalidate_stale_after_distribution_failure(&retry_error)
                                    .await;
                                return Err(retry_error.into());
                            }
                        };

                        skdm_update = Some(Box::new(SkdmUpdate {
                            topology_generation,
                            group_info: std::sync::Arc::clone(&routing.info),
                            to_str,
                            devices: retry_prepared.skdm_devices,
                            stale_users: retry_prepared.stale_device_users,
                            sender: own_sending_jid.clone(),
                        }));
                        outbound_msg_secret = retry_prepared.message_secret;
                        outbound_group_sender_identity = Some(retry_prepared.sender_identity);
                        group_ack_phash = retry_prepared.phash;
                        group_devices = Some(retry_addressed);
                        retry_prepared.node
                    } else {
                        drop(distribution_guard);
                        self.invalidate_stale_after_distribution_failure(&e).await;
                        return Err(e.into());
                    }
                }
            };
            if !routing.roster_is_current() {
                return Err(SendInternalError::GroupMembershipChanged.into());
            }
            // A settings notice can arrive while the frame waits for a
            // durable commit or a socket slot. The writer checks before sealing.
            *observer = Some(Box::new(
                crate::send_observer::InternalSendObserver::Group {
                    routing,
                    inner: observer.take(),
                },
            ));
            node
        };
        if sender_revision != self.persistence_manager.group_sender_revision() {
            return Err(crate::usync::DeviceSyncError::from(
                crate::usync::DeviceSyncErrorKind::StaleDeviceResponse,
            )
            .into());
        }
        Ok(SendBranchOutput {
            node: wacore::session_engine::publication::PreparedSignal::new(node),
            msg_secret: outbound_msg_secret,
            group_sender_identity: outbound_group_sender_identity,
            skdm_update,
            distribution_guard,
            issue_tc_token_after_send: false,
            ack_phash: group_ack_phash,
            group_devices,
            requires_connection_generation_check: false,
            recipient_fanout: None,
            dm_devices: None,
            dm_unreached: Vec::new(),
            retry_payload,
            audience_permit,
        })
    }

    #[cfg(test)]
    fn cold_lid_scope(&self) -> ColdLidScope {
        let (device, account_revision) = self
            .persistence_manager
            .get_device_snapshot_and_account_revision();
        self.cold_lid_scope_from_snapshot(&device, account_revision)
            .to_owned()
    }

    /// Scope bound to one published snapshot, so a DM send's fanout
    /// identity and its LID lookup always describe the same account even
    /// if the live device changes during the cache await. Borrows the
    /// snapshot fields and copies only the revision; clones no Jids.
    fn cold_lid_scope_from_snapshot<'a>(
        &self,
        device: &'a crate::store::Device,
        account_revision: u64,
    ) -> ColdLidScopeRef<'a> {
        ColdLidScopeRef {
            generation: self
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire),
            account_revision,
            account_pn: device.pn.as_ref(),
            account_lid: device.lid.as_ref(),
            shutdown: self.connection_shutdown_signal(),
        }
    }

    /// The one scope validity check: generation and account revision
    /// unchanged, identity fields unchanged against the live snapshot,
    /// and the captured connection signal not fired. Reads the live
    /// published snapshot once.
    #[inline(never)]
    fn cold_lid_scope_is_current(
        &self,
        generation: u64,
        account_revision: u64,
        account_pn: Option<&Jid>,
        account_lid: Option<&Jid>,
        shutdown: &wacore::runtime::ShutdownSignal,
    ) -> bool {
        if shutdown.is_fired() {
            return false;
        }
        let published = self.persistence_manager.lock_published_snapshot();
        let device = published.device();
        self.connection_generation
            .load(std::sync::atomic::Ordering::Acquire)
            == generation
            && published.account_revision() == account_revision
            && crate::store::persistence_manager::paired_identity_matches(
                account_pn,
                account_lid,
                device.pn.as_ref(),
                device.lid.as_ref(),
            )
    }

    fn ensure_cold_lid_scope_ref_current(
        &self,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<(), SendError> {
        if self.cold_lid_scope_is_current(
            scope.generation,
            scope.account_revision,
            scope.account_pn,
            scope.account_lid,
            &scope.shutdown,
        ) {
            Ok(())
        } else {
            Err(ClientError::StaleConnectionGeneration.into())
        }
    }

    /// Claim the live flight for this scope and peer, or register a new
    /// one as its leader. The registry lock covers only the map lookup
    /// and insert. Keying by generation and account means a reconnect
    /// or an account replacement makes flights under the old scope
    /// unjoinable, and their lease drops remove them for good.
    fn claim_cold_lid_query(&self, scope: &ColdLidScopeRef<'_>, to: &Jid) -> ColdLidClaim {
        let registry = std::sync::Arc::clone(self.adv_bootstrap());
        let key = crate::prekeys::LidFlightKey {
            generation: scope.generation,
            account_revision: scope.account_revision,
            account_pn: scope.account_pn.map(|jid| jid.to_non_ad()),
            account_lid: scope.account_lid.map(|jid| jid.to_non_ad()),
            peer: to.to_non_ad(),
        };
        let (flight, release) = {
            let mut flights = registry
                .lid_flights
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(flight) = flights.get(&key) {
                #[cfg(test)]
                flight
                    .joined
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                return ColdLidClaim::Joined(std::sync::Arc::clone(flight));
            }
            let (release, released) = async_channel::bounded(1);
            let flight = std::sync::Arc::new(LidQueryFlight {
                #[cfg(test)]
                joined: std::sync::atomic::AtomicBool::new(false),
                result: std::sync::Mutex::new(None),
                released,
            });
            flights.insert(key.clone(), std::sync::Arc::clone(&flight));
            (flight, release)
        };
        ColdLidClaim::Leader(LidQueryLease {
            registry,
            key,
            flight,
            _release: release,
        })
    }

    /// Admission for a synchronous cache mutation: validates the scope
    /// against the published snapshot and returns the snapshot guard,
    /// which the mutation holds until it lands so a paired-identity
    /// publication cannot straddle check and mutation. An absent scope
    /// (unrelated learning callers) admits unguarded. Generation and
    /// shutdown are point checks: a same-account reconnect landing
    /// during the synchronous mutation does not change which account
    /// the entries belong to.
    #[inline(never)]
    pub(crate) fn cold_lid_scope_admission<'a>(
        &'a self,
        scope: Option<&ColdLidScope>,
    ) -> Option<ColdLidAdmission<'a>> {
        let Some(scope) = scope else {
            return Some(ColdLidAdmission::Unscoped);
        };
        if scope.shutdown.is_fired()
            || self
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire)
                != scope.generation
        {
            return None;
        }
        let published = self.persistence_manager.lock_published_snapshot();
        (published.account_revision() == scope.account_revision
            && crate::store::persistence_manager::paired_identity_matches(
                scope.account_pn.as_ref(),
                scope.account_lid.as_ref(),
                published.device().pn.as_ref(),
                published.device().lid.as_ref(),
            ))
        .then_some(ColdLidAdmission::Scoped {
            _snapshot: published,
        })
    }

    /// Validity predicate for migration mutation points. An absent
    /// scope (unrelated learning callers) is always valid.
    #[inline(never)]
    pub(crate) fn cold_lid_scope_valid(&self, scope: Option<&ColdLidScope>) -> bool {
        match scope {
            None => true,
            Some(scope) => self.cold_lid_scope_is_current(
                scope.generation,
                scope.account_revision,
                scope.account_pn.as_ref(),
                scope.account_lid.as_ref(),
                &scope.shutdown,
            ),
        }
    }

    /// The stop every scope check shares: generation or account moved,
    /// or the captured connection signal fired. The original send must
    /// not restart under a successor scope or fall back on a verdict
    /// from the retired connection.
    pub(crate) fn ensure_cold_lid_scope_current(
        &self,
        scope: &ColdLidScope,
    ) -> Result<(), SendError> {
        if self.cold_lid_scope_is_current(
            scope.generation,
            scope.account_revision,
            scope.account_pn.as_ref(),
            scope.account_lid.as_ref(),
            &scope.shutdown,
        ) {
            Ok(())
        } else {
            Err(ClientError::StaleConnectionGeneration.into())
        }
    }

    /// Completes with the stale error when this scope retires. Each round
    /// registers on the shared save notification before checking scope,
    /// so a publish landing in between is seen by that check. A wakeup
    /// only prompts the next check: fresh work that captured the new
    /// revision after the snapshot swap keeps waiting even if the notify
    /// call lands later, unrelated publishes rearm and keep waiting,
    /// and a round trip back to the same identity still fails on the
    /// revision.
    async fn wait_cold_lid_scope_retired(&self, scope: &ColdLidScopeRef<'_>) -> SendError {
        use futures::FutureExt as _;
        loop {
            let changed = self.persistence_manager.save_notification().listen();
            if let Err(error) = self.ensure_cold_lid_scope_ref_current(scope) {
                return error;
            }
            futures::select_biased! {
                _ = wacore::runtime::wait_for_shutdown(&scope.shutdown).fuse() => {}
                _ = changed.fuse() => {}
            }
        }
    }

    async fn race_cold_lid_read<T>(
        &self,
        scope: &ColdLidScopeRef<'_>,
        future: impl Future<Output = T> + wacore::sync_marker::MaybeSend,
    ) -> Result<T, SendError> {
        let mut future = std::pin::pin!(future);
        self.race_cold_lid_read_erased(scope, future.as_mut()).await
    }

    #[inline(never)]
    async fn race_cold_lid_read_erased<T>(
        &self,
        scope: &ColdLidScopeRef<'_>,
        mut future: crate::PinnedFuture<'_, T>,
    ) -> Result<T, SendError> {
        let mut retired = std::pin::pin!(self.wait_cold_lid_scope_retired(scope));
        let value = std::future::poll_fn(|cx| {
            if let std::task::Poll::Ready(error) = retired.as_mut().poll(cx) {
                return std::task::Poll::Ready(Err(error));
            }
            future.as_mut().poll(cx).map(Ok)
        })
        .await?;
        self.ensure_cold_lid_scope_ref_current(scope)?;
        Ok(value)
    }

    /// PN-to-LID resolution for one DM send. Outlined from
    /// `send_dm_branch` so the cold path's locals do not live across
    /// the whole send state machine.
    #[inline(never)]
    async fn resolve_cold_lid_for_dm_send(
        &self,
        to: &Jid,
        device_snapshot: &crate::store::Device,
        account_revision: u64,
    ) -> Result<Option<ColdLidOutcome>, SendError> {
        // The scope is bound to the snapshot the send branch already
        // read, before the cache await, and revalidated after it: a
        // stale cache hit must not proceed with this sender after a
        // move.
        let scope = self.cold_lid_scope_from_snapshot(device_snapshot, account_revision);
        // Race the cache read against retirement like the cold
        // query: a host-supplied remote cache can stall, and a
        // retired scope must not wait on it. The post-read
        // check still runs on both hits and misses.
        let cached = self
            .race_cold_lid_read(
                &scope,
                self.lid_pn_cache.get_current_lid_and_persisted(&to.user),
            )
            .await?;
        // A storage-only pair (cache eviction, retired caller number)
        // resumes here, under the send scope: the owned resume worker
        // records, persists and migrates it, so wire resolution never
        // addresses the LID slot ahead of discovery migration and a
        // retired send cannot leave a half-written cache pair behind.
        let cached = match cached {
            Some(cached) => Some(cached),
            None => {
                let backend = self.persistence_manager.backend();
                let entry = self
                    .race_cold_lid_read(&scope, backend.get_pn_mapping(&to.user))
                    .await?;
                match entry {
                    Ok(Some(entry)) => Some((entry.lid.into(), false, true)),
                    Ok(None) => None,
                    Err(e) => {
                        // Not absence: the cold query below re-resolves
                        // from the server instead of trusting a failed
                        // durable read as an unmapped peer.
                        log::warn!("Durable LID lookup for {} failed: {e:?}", to.observe());
                        None
                    }
                }
            }
        };
        match cached {
            None => Box::pin(self.cold_query_lid_for_pn(to, &scope))
                .await
                .map(Some),
            Some((lid, persisted, migration_pending)) => {
                if !persisted || migration_pending {
                    // Mapping landed but its discovery migration
                    // is still pending (skipped or interrupted
                    // under a retired scope, or failed
                    // transiently), or the mapping itself is not
                    // durable yet. Resume under this send's scope
                    // instead of treating the hit as fully
                    // learned. Admission is nonblocking and the
                    // worker revalidates that the pair is still
                    // current and reciprocal, so a send never
                    // queues behind another learn and a stale
                    // alias is never replayed over a newer
                    // mapping; unfinished work stays pending for
                    // the next send. The wait races retirement
                    // like the cold query; the detached worker
                    // keeps running.
                    let outcome = self
                        .race_cold_lid_read(
                            &scope,
                            self.resume_lid_pn_migration_scoped(&lid, &to.user, scope.to_owned()),
                        )
                        .await?;
                    match outcome {
                        Ok(()) => {}
                        Err(crate::client::ScopedLearnError::Stale) => {
                            return Err(ClientError::StaleConnectionGeneration.into());
                        }
                        Err(crate::client::ScopedLearnError::Learn(e)) => {
                            log::warn!(
                                "Failed to resume LID migration for {}: {e:?}",
                                to.observe()
                            );
                        }
                    }
                }
                Box::pin(self.resolve_cached_dm_lid(to, &lid, &scope)).await
            }
        }
    }

    /// Cold PN-to-LID lookup with live sharing: concurrent sends to the
    /// same PN peer under the same scope join one fetch instead of each
    /// spending their own identical usync IQ. The caller captures the
    /// scope once and every response is checked against it before anything
    /// is learned, published or returned. A moved or retired scope
    /// stops this send with `StaleConnectionGeneration`. The loop
    /// retries only on same-scope leader cancellation, where the
    /// leader died without publishing and this scope still stands. A
    /// genuinely new send captures its own fresh scope and proceeds
    /// independently. Nothing outlives the fetch itself.
    async fn cold_query_lid_for_pn(
        &self,
        to: &Jid,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<ColdLidOutcome, SendError> {
        loop {
            // Before any flight admission, including takeover claims.
            self.ensure_cold_lid_scope_ref_current(scope)?;
            match self.claim_cold_lid_query(scope, to) {
                ColdLidClaim::Leader(lease) => {
                    // Race the fetch against scope retirement, biased to
                    // retirement. Dropping the fetch future here never
                    // cancels the detached learn worker if it was already
                    // spawned; the lease drop on return wakes joiners
                    // unpublished.
                    let outcome = self
                        .race_cold_lid_read(scope, Box::pin(self.fetch_cold_lid_for_pn(to, scope)))
                        .await??;
                    *lease
                        .flight
                        .result
                        .lock()
                        .unwrap_or_else(|p| p.into_inner()) = Some(outcome.clone());
                    return Ok(outcome);
                }
                ColdLidClaim::Joined(flight) => {
                    let published = self
                        .race_cold_lid_read(scope, async {
                            let _ = flight.released.recv().await;
                            flight
                                .result
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .clone()
                        })
                        .await?;
                    if let Some(outcome) = published {
                        return Ok(outcome);
                    }
                    // Same-scope leader died without publishing. Its
                    // lease has already retired the entry, so the next
                    // claim under this unchanged scope leads a fresh
                    // fetch instead of spinning on this flight.
                }
            }
        }
    }

    async fn fetch_cold_lid_for_pn(
        &self,
        to: &Jid,
        scope: &ColdLidScopeRef<'_>,
    ) -> Result<ColdLidOutcome, SendError> {
        let sid = self.generate_request_id();
        let spec = wacore::iq::usync::LidQuerySpec::new(vec![to.to_non_ad()], sid);
        // Best-effort: WA Web also catches and warns on failure
        match self.execute(spec).await {
            Ok(resp) => {
                // Recheck on receiving the IQ, before learning anything
                // from it. An answer that arrives after the scope moved
                // belongs to a connection and account this send no
                // longer runs under.
                self.ensure_cold_lid_scope_ref_current(scope)?;
                // A per-user `<lid>` error is a failed lookup for this
                // number, not an answered-empty mapping: the parser returns
                // it as an empty success unless the caller checks.
                if resp.errored_jids.iter().any(|j| j.user == to.user) {
                    return Ok(ColdLidOutcome::Failed);
                }
                let resolved = resp
                    .lid_mappings
                    .iter()
                    .find(|mapping| mapping.phone_number == to.user)
                    .map(|mapping| wacore_binary::CompactString::from(mapping.lid.as_str()));
                for mapping in &resp.lid_mappings {
                    // Scoped admission inside the worker revalidates
                    // after its lock queue wait, before recording.
                    match self
                        .add_lid_pn_mapping_scoped(
                            &mapping.lid,
                            &mapping.phone_number,
                            crate::lid_pn_cache::LearningSource::Usync,
                            scope.to_owned(),
                        )
                        .await
                    {
                        Ok(()) => {}
                        Err(crate::client::ScopedLearnError::Stale) => {
                            return Err(ClientError::StaleConnectionGeneration.into());
                        }
                        Err(crate::client::ScopedLearnError::Learn(e)) => {
                            log::warn!(
                                "Failed to persist LID mapping {} -> {}: {e:?}",
                                ObservedJid::from(&mapping.phone_number),
                                ObservedJid::from(&mapping.lid)
                            );
                        }
                    }
                    // Recheck before each next mapping. A scope move
                    // during one mapping write stops the rest instead
                    // of learning on under the new account or connection.
                    self.ensure_cold_lid_scope_ref_current(scope)?;
                }
                Ok(resolved.map_or(ColdLidOutcome::AnsweredNoLid, ColdLidOutcome::Resolved))
            }
            Err(e) => {
                log::warn!(
                    "LID query failed for {}, falling back to PN: {e:?}",
                    to.observe()
                );
                Ok(ColdLidOutcome::Failed)
            }
        }
    }

    /// DM branch of [`Self::send_message_impl`]: pairwise Signal encryption
    /// with device fan-out (also used by status-reaction add-ons).
    async fn send_dm_branch(
        &self,
        request: DmBranchRequest<'_>,
    ) -> Result<SendBranchOutput, SendError> {
        let DmBranchRequest {
            to,
            message,
            request_id,
            sent_at,
            edit,
            extra_stanza_nodes,
            is_status_addon,
            device_freshness,
            borrowed_message_id,
            creation_sender,
        } = request;
        let mut should_issue_tc_token_after_send = false;
        let (prepared, dm_devices) = {
            // Per-device locking to match decrypt path (message.rs:684),
            // preventing ratchet desync on concurrent send/receive.

            let is_muse = crate::client::is_muse_bot(to);
            let muse_message = is_muse.then(|| {
                let mut owned = Box::new(message.clone());
                let mci = owned.message_context_info.get_or_insert_default();
                if mci
                    .message_secret
                    .as_deref()
                    .is_none_or(|s| s.len() != wacore::reporting_token::MESSAGE_SECRET_SIZE)
                {
                    mci.message_secret = Some(
                        wacore::reporting_token::generate_message_secret()
                            .as_bytes()
                            .to_vec(),
                    );
                }
                if mci.bot_metadata.is_unset() {
                    let mut meta = wa::BotMetadata::default();
                    meta.persona_id = Some("1807055946647697$1".to_owned());
                    meta.capability_metadata =
                        waproto::protobuf::MessageField::some(wa::BotCapabilityMetadata::default());
                    mci.bot_metadata = waproto::protobuf::MessageField::some(meta);
                }
                owned
            });
            let effective_message = muse_message.as_deref().unwrap_or(message);

            // One encode feeds retry cache and wire; mci-hoist re-encodes (folded context).
            let shared_content = effective_message
                .message_context_info
                .is_unset()
                .then(|| std::sync::Arc::new(waproto::codec::message_to_vec(effective_message)));
            // Status reaction retries arrive with `from=status@broadcast`;
            // cache under the broadcast chat so take_recent_message hits. Skip
            // for a borrowed id: it would replace the original message's
            // retry-cache entry (a retry receipt for it would return this edit).
            if !borrowed_message_id {
                if is_status_addon {
                    self.add_recent_message(
                        &Jid::status_broadcast(),
                        request_id,
                        effective_message,
                        shared_content.clone(),
                    )
                    .await;
                } else {
                    self.add_recent_message(
                        to,
                        request_id,
                        effective_message,
                        shared_content.clone(),
                    )
                    .await;
                }
            }

            let (device_snapshot_owned, account_revision) = self
                .persistence_manager
                .get_device_snapshot_and_account_revision();
            let device_snapshot = &device_snapshot_owned;
            let own_jid = device_snapshot
                .pn
                .as_ref()
                .ok_or(ClientError::NotLoggedIn)?;

            if let Some(capture) = creation_sender {
                *capture = Some(if to.is_bot() {
                    device_snapshot
                        .lid
                        .as_ref()
                        .ok_or(ClientError::NotLoggedIn)?
                        .clone()
                } else {
                    own_jid.clone()
                });
            }

            let mapping_generation = self.lid_pn_cache.mutation_generation();
            let mut cold_lid_outcome = if to.server.is_pn_family() {
                self.resolve_cold_lid_for_dm_send(to, device_snapshot, account_revision)
                    .await?
            } else {
                None
            };

            let scope = self.cold_lid_scope_from_snapshot(device_snapshot, account_revision);
            let (recipient_bare, dm_devices) = loop {
                // Unmigrated accounts keep their PN wire namespace (issue #941).
                let wire = self.scoped_dm_wire_jid(to, &scope).await?;
                let devices = self
                    .race_cold_lid_read(
                        &scope,
                        self.resolve_devices_for_dm_route(
                            to,
                            &wire,
                            own_jid,
                            device_snapshot.lid.as_ref(),
                            device_freshness,
                            cold_lid_outcome.as_ref(),
                        ),
                    )
                    .await??;
                // Status addons borrow this branch and exclude hosted devices.
                let devices = if is_status_addon && devices.devices().iter().any(|d| d.is_hosted())
                {
                    let filtered = devices
                        .devices()
                        .iter()
                        .filter(|d| !d.is_hosted())
                        .cloned()
                        .collect();
                    std::sync::Arc::new(wacore::send::ResolvedDmDevices::new(
                        filtered,
                        own_jid,
                        device_snapshot.lid.as_ref(),
                    ))
                } else {
                    devices
                };
                if devices.signal_addressing().is_none() {
                    let encryption = self
                        .resolve_dm_route_encryption_jids(
                            &wire,
                            devices.devices(),
                            cold_lid_outcome.as_ref(),
                        )
                        .await;
                    let built = self.dm_signal_addressing(encryption).await;
                    devices
                        .signal_addressing_or_init(built)
                        .map_err(|_| SendInternalError::DmRecipientIdentityConflict)?;
                }
                if let Some(ColdLidOutcome::NativePhone(retired_lid)) = &cold_lid_outcome
                    && let Some(replacement) = self
                        .recheck_native_phone_route(to, retired_lid, &scope)
                        .await?
                {
                    // A new pair exits the native route, so this can repeat only once.
                    cold_lid_outcome = Some(replacement);
                    continue;
                }
                break (wire, devices);
            };
            let native_phone = matches!(cold_lid_outcome, Some(ColdLidOutcome::NativePhone(_)));
            let stanza_to = dm_stanza_to(&recipient_bare, to);
            let addressing = dm_devices
                .signal_addressing()
                .ok_or(SendInternalError::DmRecipientIdentityConflict)?;
            let peer_recipient_pn = if to.server.is_pn_family()
                && (cold_lid_outcome.is_some()
                    || !mapping_generation.is_multiple_of(2)
                    || self.lid_pn_cache.mutation_generation() != mapping_generation
                    || self.lid_pn_cache.has_custom_store())
            {
                let phone = self
                    .confirm_dm_phone_route(
                        to,
                        &recipient_bare,
                        cold_lid_outcome.as_ref(),
                        dm_devices.devices(),
                        addressing.encryption(),
                        &scope,
                    )
                    .await?;
                if is_status_addon { None } else { phone }
            } else if !is_status_addon {
                self.resolve_peer_recipient_pn(&stanza_to).await
            } else {
                None
            };
            drop(recipient_bare);
            // Answered no-LID leaves only a PN session, whose prekey fetch
            // the server refuses: fail typed instead of spending that IQ.
            // Recheck the cache (a mapping may have been learned since) and
            // count only recipient devices: own companions resolving to LID
            // say nothing about the recipient namespace.
            let check_pn_sessions = native_phone
                || (cold_lid_outcome == Some(ColdLidOutcome::AnsweredNoLid)
                    && self.lid_pn_cache.get_current_lid(&to.user).await.is_none());
            drop(cold_lid_outcome);
            if check_pn_sessions {
                for device in addressing.encryption() {
                    if device.user == to.user
                        && !device.is_lid()
                        && !self
                            .signal_cache
                            .has_session(&device.to_protocol_address(), &*device_snapshot.backend)
                            .await?
                    {
                        return Err(SendError::RecipientNoLid(to.to_non_ad()));
                    }
                }
            }
            // Only 1:1 fan-outs use PQ sessions; status stays classic.
            let pq_fanout = wacore::send::PqFanout::from_allowed(
                !is_status_addon
                    && crate::pq_signal::pq_destination_allows(to, &stanza_to)
                    && self.pq_gates().await.one_to_one,
            );
            if pq_fanout.allows_pq() {
                // Boxed: its fetch and install state would otherwise sit in
                // every send future, PQ or not.
                let classic = Box::pin(self.ensure_pq_sessions(addressing.encryption())).await;
                self.ensure_e2e_sessions_resolved(&classic).await?;
            } else {
                self.ensure_e2e_sessions_resolved(addressing.encryption())
                    .await?;
            }

            let mut extra_stanza_nodes = extra_stanza_nodes;
            // Native PN fallback cannot reuse privacy state from a retired LID.
            // Status reactions also bypass the DM token path.
            if !native_phone && !to.is_group() && !to.is_newsletter() && !is_status_addon {
                should_issue_tc_token_after_send = self
                    .maybe_include_tc_token(to, &mut extra_stanza_nodes, sent_at)
                    .await;
            }
            if should_issue_tc_token_after_send {
                debug!(target: "Client/TcToken", "Scheduled tc token issuance after send for {}", to.observe());
            }

            let wasa_recipient_plaintext =
                if is_muse && !wacore::send::is_bot_request_welcome_message(effective_message) {
                    Some(
                        self.encrypt_wasa_message_recovering(
                            to,
                            request_id,
                            effective_message,
                            shared_content.as_deref().map(Vec::as_slice),
                        )
                        .await?,
                    )
                } else {
                    None
                };

            let primary = if to.server.is_pn_family()
                && addressing
                    .encryption()
                    .first()
                    .is_some_and(|signal| same_dm_peer(signal, to))
                && !dm_devices.recipient_devices().is_empty()
                && let Some(epoch) = self.signal_cache.identity_continuity.primary_snapshot()
            {
                // Retain the exact key while acquiring the session guards.
                self.scoped_dm_primary_identity(to, &scope)
                    .await?
                    .map(|key| DmSentPrimary { key, epoch })
            } else {
                None
            };
            let (mut session_guards, anchor_guard) = self.dm_session_guards(addressing).await;
            let primary = primary.filter(|proof| {
                self.signal_cache
                    .identity_continuity
                    .unchanged_primary_for(Some(proof.epoch), [to.user.as_str()])
            });
            if pq_fanout.allows_pq() {
                // PQ sessions are locked after every classic one; no path
                // holds a PQ lock while it waits for a classic lock.
                session_guards.extend(self.pq_session_guards_for(addressing.lock_keys()).await);
            }

            let mut store_adapter = self.signal_adapter().with_session_fence(session_guards);

            let mut stores = store_adapter.as_signal_stores();

            let dm_request = wacore::send::DmStanzaRequest {
                own_jid,
                own_lid: device_snapshot.lid.as_ref(),
                account: device_snapshot.account.as_deref(),
                to: &stanza_to,
                peer_recipient_pn: peer_recipient_pn.as_ref(),
                message: effective_message,
                message_id: request_id,
                edit: edit.as_ref(),
                extra_nodes: &extra_stanza_nodes,
                devices: &dm_devices,
                pre_encoded: shared_content.as_deref().map(Vec::as_slice),
                pq_fanout,
                session_guard: anchor_guard,
            };
            let prepared = Box::pin(wacore::send::prepare_dm_stanza_with_recipient_plaintext(
                &*self.runtime,
                &mut stores,
                self,
                dm_request,
                wasa_recipient_plaintext,
            ))
            .await
            .map_err(SendError::from)?;
            (
                prepared,
                DmSentFanout {
                    devices: dm_devices,
                    primary,
                },
            )
        };
        Ok(SendBranchOutput {
            node: wacore::session_engine::publication::PreparedSignal::new(prepared.node),
            msg_secret: prepared.message_secret,
            group_sender_identity: None,
            skdm_update: None,
            distribution_guard: None,
            issue_tc_token_after_send: should_issue_tc_token_after_send,
            ack_phash: prepared.phash,
            // A status reaction borrows this branch but keeps `status@broadcast`
            // as the result's `to`, and the devices below are the status
            // author's. Reporting either would describe a status send in a DM's
            // terms, and the delta resend would route the retransmission as a
            // status message rather than to the device it names.
            recipient_fanout: (!is_status_addon).then_some(prepared.recipient_fanout),
            dm_devices: (!is_status_addon).then_some(dm_devices),
            group_devices: None,
            requires_connection_generation_check: false,
            dm_unreached: if is_status_addon {
                Vec::new()
            } else {
                prepared.unreached_devices
            },
            retry_payload: None,
            audience_permit: None,
        })
    }

    /// Pairwise fanout for group-history bundles. This never advances a sender
    /// key. It refreshes devices only for the supplied, current group members
    /// and our own account, then uses the DM Signal path inside a
    /// group-addressed stanza. Notices use [`Self::send_group_history_notice`].
    async fn send_group_direct_branch(
        &self,
        request: GroupDirectBranchRequest<'_>,
    ) -> Result<SendBranchOutput, SendError> {
        let GroupDirectBranchRequest {
            to,
            message,
            request_id,
            recipients,
        } = request;
        if recipients.is_empty()
            || recipients
                .iter()
                .any(|jid| !matches!(jid.server, Server::Pn | Server::Lid))
        {
            return Err(SendInternalError::InvalidGroupDirectAudience.into());
        }

        let group_info = self
            .groups()
            .routing_info_with_freshness_bounded(to, crate::cache::Freshness::Refresh)
            .await?;
        let device_snapshot = self.persistence_manager.get_device_snapshot();
        let own_jid = device_snapshot
            .pn
            .as_ref()
            .ok_or(ClientError::NotLoggedIn)?;
        let own_lid = device_snapshot
            .lid
            .as_ref()
            .ok_or(SendInternalError::MissingOwnLidForGroup)?;

        let mut group_recipients = Vec::with_capacity(recipients.len());
        for requested in recipients {
            let find_member = |jid: &Jid| {
                group_info
                    .participants
                    .iter()
                    .find(|member| crate::features::same_participant_jid(member, jid))
            };
            let member = match find_member(requested) {
                Some(member) => Some(member),
                None => self
                    .known_history_recipient_alias(requested)
                    .await
                    .as_ref()
                    .and_then(find_member),
            }
            .ok_or(SendInternalError::GroupDirectRecipientNotMember)?;
            let member = member.to_non_ad();
            if !group_recipients
                .iter()
                .any(|entry| crate::features::same_exact_jid(entry, &member))
            {
                group_recipients.push(member);
            }
        }
        if group_recipients.is_empty() {
            return Err(SendInternalError::EmptyGroupDirectAudience.into());
        }

        let mut device_queries = Vec::with_capacity(group_recipients.len() + 1);
        let mut current_lids = std::collections::HashMap::new();
        for recipient in group_recipients {
            if recipient.is_lid()
                && let Some(phone) = self.known_history_recipient_alias(&recipient).await
            {
                if current_lids.insert(phone.user.clone(), recipient).is_some() {
                    return Err(SendInternalError::GroupDirectRecipientNotMember.into());
                }
                device_queries.push(phone);
            } else {
                device_queries.push(recipient);
            }
        }
        device_queries.push(own_jid.to_non_ad());
        wacore::types::jid::sort_dedup_by_user(&mut device_queries);

        let mut devices = self.refresh_user_devices(device_queries.clone()).await?;
        require_history_device_coverage(&device_queries, &devices)?;
        if group_info.addressing_mode == AddressingMode::Lid {
            devices = devices
                .into_iter()
                .map(|device| {
                    if device.is_pn() && device.user == own_jid.user {
                        own_lid.with_device(device.device)
                    } else if device.is_pn()
                        && let Some(lid) = current_lids.get(&device.user)
                    {
                        lid.with_device_hosting(device.device(), device.is_hosted())
                    } else {
                        device
                    }
                })
                .collect();
        }
        devices.retain(|device| !device.is_hosted());
        wacore::types::jid::sort_dedup_by_device(&mut devices);
        let dm_devices = std::sync::Arc::new(wacore::send::ResolvedDmDevices::new(
            devices,
            own_jid,
            Some(own_lid),
        ));

        let resolved_here;
        let addressing = match dm_devices.signal_addressing() {
            Some(addressing) => addressing,
            None => {
                let encryption = self.resolve_encryption_jids(dm_devices.devices()).await;
                let built = self.dm_signal_addressing(encryption).await;
                match dm_devices.signal_addressing_or_init(built) {
                    Ok(addressing) => addressing,
                    Err(refused) => {
                        resolved_here = refused;
                        &resolved_here
                    }
                }
            }
        };
        self.ensure_e2e_sessions_resolved(addressing.encryption())
            .await?;
        let (session_guards, anchor_guard) = self.dm_session_guards(addressing).await;

        let shared_content = message
            .message_context_info
            .is_unset()
            .then(|| std::sync::Arc::new(waproto::codec::message_to_vec(message)));
        let mut store_adapter = self.signal_adapter().with_session_fence(session_guards);
        let mut stores = store_adapter.as_signal_stores();
        let mut prepared = wacore::send::prepare_dm_stanza(
            &*self.runtime,
            &mut stores,
            self,
            wacore::send::DmStanzaRequest {
                own_jid,
                own_lid: Some(own_lid),
                account: device_snapshot.account.as_deref(),
                to,
                peer_recipient_pn: None,
                message,
                message_id: request_id,
                edit: None,
                extra_nodes: &[],
                devices: &dm_devices,
                pre_encoded: shared_content.as_deref().map(Vec::as_slice),
                pq_fanout: wacore::send::PqFanout::ClassicOnly,
                session_guard: anchor_guard,
            },
        )
        .await
        .map_err(SendError::from)?;

        prepared
            .node
            .attrs
            .insert("addressing_mode", group_info.addressing_mode.as_str());
        let mut marker = NodeBuilder::new("enc").attr("v", "2").attr("type", "skmsg");
        if let Some(media_type) = wacore::send::media_type_from_message(message) {
            marker = marker.attr("mediatype", media_type);
        }
        match prepared.node.content.as_mut() {
            Some(NodeContent::Nodes(children)) => children.push(marker.build()),
            _ => return Err(SendInternalError::MissingGroupDirectFanout.into()),
        }

        let sender_identity = match group_info.addressing_mode {
            AddressingMode::Lid => own_lid.clone(),
            AddressingMode::Pn => own_jid.clone(),
        };
        let mut direct_fanout = prepared.recipient_fanout;
        direct_fanout.addressed = dm_devices.devices().len();
        direct_fanout.encrypted = direct_fanout
            .addressed
            .saturating_sub(prepared.unreached_devices.len());
        Ok(SendBranchOutput {
            node: wacore::session_engine::publication::PreparedSignal::new(prepared.node),
            msg_secret: prepared.message_secret,
            group_sender_identity: Some(sender_identity),
            skdm_update: None,
            distribution_guard: None,
            issue_tc_token_after_send: false,
            // Group-direct ACKs are awaited by this operation. The ordinary
            // group phash repair path is sender-key-specific and must not run.
            ack_phash: prepared.phash,
            recipient_fanout: Some(direct_fanout),
            dm_devices: None,
            group_devices: None,
            requires_connection_generation_check: true,
            dm_unreached: prepared.unreached_devices,
            retry_payload: None,
            audience_permit: None,
        })
    }

    /// Persist a generated `MessageContextInfo.message_secret` keyed by
    /// `(chat_non_ad, sender_non_ad, msg_id)`. The sender identity must
    /// match what `<meta target_sender_jid>` echoes back at GET time —
    /// LID for bot chats and LID-mode groups, PN otherwise.
    pub(crate) async fn persist_outbound_msg_secret(
        &self,
        chat: &Jid,
        sender: &Jid,
        msg_id: &str,
        secret: &wacore::types::message_secret::MessageSecret,
        class: wacore::msg_secret::RetentionClass,
        sent_at: SendInstant,
    ) {
        let policy = self.cache_config.msg_secret_policy;
        if !policy.persists() {
            return;
        }
        // BotOnly keeps only bot-context secrets; a group message that invokes a
        // bot classifies as Bot, so its reply can still be decrypted.
        if policy.bot_only() && class != wacore::msg_secret::RetentionClass::Bot {
            return;
        }
        // Outbound secrets are minted with the parent event, so the send's own
        // instant IS the parent event time.
        let now = sent_at.unix_secs();
        let expires_at = wacore::msg_secret::expires_at(
            policy,
            &self.cache_config.msg_secret_retention,
            class,
            u64::try_from(now).ok(),
            now,
        );
        let entry = wacore::store::traits::MsgSecretEntry::new(
            chat, sender, msg_id, *secret, expires_at, now,
        );
        // Same write-behind buffer as inbound captures: visible immediately,
        // flushed off the send path (msmsg replies read buffer-first).
        self.msg_secret_buffer.queue_one(entry).await;
    }

    /// Decide the identity (LID vs PN) under which an outbound DM's
    /// `messageSecret` should be persisted. Group sends should use
    /// `PreparedGroupStanza.sender_identity` directly instead of this.
    pub(crate) async fn dm_sender_identity_for(&self, to: &Jid) -> Option<Jid> {
        if to.server == Server::Bot {
            self.lid()
        } else {
            self.pn()
        }
    }

    /// [`Self::encrypt_wasa_message`], replaying `regular_high` once when no
    /// root state was ever synced for the bot.
    ///
    /// The root arrives only as a `wasa_root_secret` AppState mutation. A store
    /// that consumed that mutation before it persisted roots (or lost the row)
    /// is already past its version, so an incremental sync never repeats it and
    /// every send would fail. Only absent state triggers this: a revoked root
    /// keeps its row and stays a plain failure.
    pub(crate) async fn encrypt_wasa_message_recovering(
        &self,
        bot: &Jid,
        msg_id: &str,
        message: &wa::Message,
        pre_encoded: Option<&[u8]>,
    ) -> Result<wacore::types::byte_roles::RecipientPlaintext, SendError> {
        let first = self
            .encrypt_wasa_message(bot, msg_id, message, pre_encoded)
            .await;
        let Err(error) = first else {
            return first;
        };
        let not_synced = matches!(
            &error,
            SendError::Preparation(inner)
                if matches!(inner.as_ref(), SendInternalError::WasaRootNotSynced(_))
        );
        if !not_synced || !self.wasa().claim_resync() {
            return Err(error);
        }
        log::warn!(
            "No WASA root state for {}; replaying regular_high to recover it",
            bot.observe()
        );
        match self
            .resync_app_state_collection(crate::WAPatchName::RegularHigh)
            .await
        {
            Ok(report) if report.all_synced() => {}
            Ok(report) if !report.fatal.is_empty() => {
                // Permanent refusal: repeating the snapshot would only
                // re-ask. Keep the claim spent.
                log::warn!("regular_high replay refused; WASA root still missing");
                return Err(error);
            }
            Ok(_) => {
                // Incomplete but retryable (offline, partial): the snapshot
                // proved nothing, so release the claim for the next send
                // instead of disabling recovery for this client's life.
                self.wasa().release_resync();
                log::warn!("regular_high replay did not complete; WASA root still missing");
                return Err(error);
            }
            Err(resync_error) => {
                self.wasa().release_resync();
                log::warn!("regular_high replay failed: {resync_error}");
                return Err(error);
            }
        }
        self.encrypt_wasa_message(bot, msg_id, message, pre_encoded)
            .await
    }

    pub(crate) async fn encrypt_wasa_message(
        &self,
        bot: &Jid,
        msg_id: &str,
        message: &wa::Message,
        pre_encoded: Option<&[u8]>,
    ) -> Result<wacore::types::byte_roles::RecipientPlaintext, SendError> {
        let bot_non_ad = bot.to_non_ad();
        let bot_str = bot_non_ad.to_string();
        let own_lid = self.lid().ok_or(ClientError::NotLoggedIn)?.to_non_ad();
        let own_lid_str = own_lid.to_string();
        let (_root_guard, active, secret) = self
            .wasa()
            .resolve_active_for_send(
                self.persistence_manager.backend().as_ref(),
                &bot_non_ad,
                &bot_str,
            )
            .await?;
        let owned_plaintext;
        let plaintext = match pre_encoded {
            Some(bytes) => bytes,
            None => {
                owned_plaintext = waproto::codec::message_to_vec(message);
                &owned_plaintext
            }
        };
        let (enc_payload, enc_iv) = wacore::bot_message::encrypt_wasa_message(
            plaintext,
            &secret,
            msg_id,
            &own_lid_str,
            &bot_str,
        )?;

        let mut target_key = wa::MessageKey::default();
        target_key.remote_jid = Some(bot_str);
        target_key.from_me = Some(true);
        target_key.id = Some(active.root_id);

        let mut secret_msg = wa::message::SecretEncryptedMessage::default();
        secret_msg.target_message_key = waproto::protobuf::MessageField::some(target_key);
        secret_msg.enc_payload = Some(enc_payload);
        secret_msg.enc_iv = Some(enc_iv.to_vec());

        let mut out = wa::Message::default();
        out.secret_encrypted_message = waproto::protobuf::MessageField::some(secret_msg);
        Ok(wacore::types::byte_roles::RecipientPlaintext::from_vec(
            waproto::codec::message_to_vec(&out),
        ))
    }

    /// Sorted, deduplicated session lock keys (deadlock-free order).
    #[allow(dead_code)]
    pub(crate) async fn build_session_lock_keys(&self, device_jids: &[Jid]) -> Vec<Jid> {
        self.session_lock_keys_and_anchors(device_jids).await.0
    }

    pub(crate) async fn session_lock_keys_and_anchors(&self, device_jids: &[Jid]) -> LockKeys {
        // Planning upgrades a PN device only through a reciprocal mapping,
        // while resolution follows the forward row alone; locking both
        // namespaces covers whichever session planning actually uses.
        let mut keys = self.resolve_encryption_jids(device_jids).await;
        keys.extend(device_jids.iter().cloned());
        self.selected_lock_keys_and_anchors(keys).await
    }

    /// [`Self::session_lock_keys_and_anchors`] taken, retrying while a
    /// mapping write lands during acquisition so the anchor bindings name
    /// the aliases the held locks fence.
    pub(crate) async fn lock_device_session_guards(&self, device_jids: &[Jid]) -> DmGuards {
        loop {
            let generation = self.lid_pn_cache.mutation_generation();
            let resolved = self.resolve_encryption_jids(device_jids).await;
            if let Some(guards) = self
                .lock_selected_once(&resolved, device_jids, generation)
                .await
            {
                return guards;
            }
            crate::lid_pn_cache::yield_once().await;
        }
    }

    /// Lock keys for already-selected encryption addresses, preserved
    /// as-is: re-resolving could upgrade a PN address whose session the
    /// send still uses, dropping its lock. Alias primaries are added.
    async fn selected_lock_keys_and_anchors(&self, mut keys: Vec<Jid>) -> LockKeys {
        let companions: Vec<Jid> = keys.iter().filter(|j| j.device != 0).cloned().collect();
        let mut anchors = Vec::new();
        for companion in &companions {
            let account = wacore::types::jid::adv_account_jid(companion);
            if anchors.iter().any(|(bound, _)| *bound == account) {
                continue;
            }
            let alias = self.reciprocal_identity_alias(&account).await;
            if let Some(alias) = &alias {
                keys.push(alias.clone());
            }
            anchors.push((account, alias));
        }
        sort_session_lock_keys(&mut keys);
        (keys, anchors)
    }

    async fn dm_signal_addressing(&self, encryption: Vec<Jid>) -> wacore::send::DmSignalAddressing {
        let keys = self
            .selected_lock_keys_and_anchors(encryption.clone())
            .await
            .0;
        wacore::send::DmSignalAddressing::new(encryption, keys)
    }

    /// Guards for memoized DM addressing, re-expanding alias primaries
    /// live so a later-learned mapping fences its PN slot.
    async fn dm_session_guards(&self, addressing: &wacore::send::DmSignalAddressing) -> DmGuards {
        self.lock_selected_addresses(addressing.encryption(), addressing.lock_keys())
            .await
    }

    pub(crate) async fn lock_selected_addresses(
        &self,
        addresses: &[Jid],
        extra: &[Jid],
    ) -> DmGuards {
        loop {
            let generation = self.lid_pn_cache.mutation_generation();
            if let Some(guards) = self.lock_selected_once(addresses, extra, generation).await {
                return guards;
            }
            crate::lid_pn_cache::yield_once().await;
        }
    }

    /// One lock attempt over `addresses` plus wire-only `extra`
    /// addresses; bindings cover companions in both, so a PN companion
    /// planning keeps is bound like a selected one. `None` when a
    /// mapping write landed during acquisition.
    async fn lock_selected_once(
        &self,
        addresses: &[Jid],
        extra: &[Jid],
        generation: u64,
    ) -> Option<DmGuards> {
        let mut keys = addresses.to_vec();
        keys.extend(extra.iter().cloned());
        let (keys, anchors) = self.selected_lock_keys_and_anchors(keys).await;
        let guards = self.session_guards_for(&keys).await;
        if generation.is_multiple_of(2) && self.lid_pn_cache.mutation_generation() == generation {
            let bound = wacore::client::context::SessionLockGuard::with_anchors(anchors);
            return Some((guards, bound));
        }
        drop(guards);
        None
    }

    pub(crate) async fn resolve_peer_recipient_pn(&self, chat: &Jid) -> Option<Jid> {
        if !chat.server.is_lid_family() {
            return None;
        }
        let own = self.persistence_manager.get_device_snapshot();
        if own
            .lid
            .as_ref()
            .is_some_and(|lid| lid.is_same_chat_as(chat))
        {
            return own.pn.as_ref().map(Jid::to_non_ad);
        }
        // Resolve from the final LID's reverse mapping, not a stale PN alias.
        match self.get_lid_pn_entry(chat).await {
            Ok(entry) => entry.map(|entry| Jid::pn(&*entry.phone_number)),
            Err(error) => {
                log::warn!(
                    "LID-PN lookup failed for {}, sending without peer_recipient_pn: {error:?}",
                    chat.observe()
                );
                None
            }
        }
    }

    #[inline(never)]
    pub(crate) async fn resolve_current_peer_recipient_pn(
        &self,
        chat: &Jid,
    ) -> Result<Option<Jid>, SendError> {
        if !chat.server.is_lid_family() {
            return Ok(None);
        }
        let (own, revision) = self
            .persistence_manager
            .get_device_snapshot_and_account_revision();
        let scope = self.cold_lid_scope_from_snapshot(&own, revision);
        let Some(phone) = self
            .race_cold_lid_read(&scope, self.resolve_peer_recipient_pn(chat))
            .await?
        else {
            return Ok(None);
        };
        if own
            .lid
            .as_ref()
            .is_some_and(|lid| lid.is_same_chat_as(chat))
            && own.pn.as_ref().is_some_and(|pn| pn.is_same_chat_as(&phone))
        {
            return Ok(Some(phone));
        }
        let verdict = self
            .scoped_pair_verdict(&phone.user, &chat.user, &scope)
            .await?;
        Ok((verdict == crate::client::PairVerdict::Current).then_some(phone))
    }

    /// [`Self::resolve_encryption_jid`] over a device list, in order.
    pub(crate) async fn resolve_encryption_jids(&self, device_jids: &[Jid]) -> Vec<Jid> {
        let mut keys: Vec<Jid> = Vec::with_capacity(device_jids.len());
        for jid in device_jids {
            keys.push(self.resolve_encryption_jid(jid).await);
        }
        keys
    }

    /// Take every per-device session lock in `jids` order; callers pass
    /// [`Self::build_session_lock_keys`] output, whose single sorted order
    /// keeps overlapping sends from deadlocking.
    pub(crate) async fn session_guards_for(
        &self,
        jids: &[Jid],
    ) -> Vec<async_lock::MutexGuardArc<()>> {
        // A duplicate key would self-deadlock this loop silently.
        debug_assert!(
            jids.windows(2).all(|pair| pair[0] != pair[1]),
            "session lock keys must be deduped before acquisition, or the loop deadlocks on itself"
        );

        let mut guards = Vec::with_capacity(jids.len());
        // Reusable inline address: no formatting buffer per key.
        let mut addr = wacore::types::jid::make_reusable_protocol_address();
        for jid in jids {
            jid.reset_protocol_address(&mut addr);
            let mutex = self.session_lock_for(addr.as_str()).await;
            guards.push(mutex.lock_arc().await);
        }
        guards
    }

    /// The mutexes [`Self::session_guards_for`] would take (tests only).
    #[cfg(test)]
    pub(crate) async fn session_mutexes_for(
        &self,
        jids: &[Jid],
    ) -> Vec<std::sync::Arc<async_lock::Mutex<()>>> {
        let mut mutexes = Vec::with_capacity(jids.len());
        let mut addr = wacore::types::jid::make_reusable_protocol_address();
        for jid in jids {
            jid.reset_protocol_address(&mut addr);
            mutexes.push(self.session_lock_for(addr.as_str()).await);
        }
        mutexes
    }
}

/// Self-DM detection: appending an own-device lookup on top of the
/// recipient's list would address each physical device twice (LID + PN),
/// which the server rejects with `ack error="400"`.
/// WAWebDBDeviceListFanout never re-fetches the own list for the same account.
pub(crate) fn is_self_dm_recipient(
    recipient_bare: &Jid,
    own_pn: &Jid,
    own_lid: Option<&Jid>,
) -> bool {
    match recipient_bare.server {
        Server::Lid | Server::HostedLid => {
            own_lid.is_some_and(|lid| recipient_bare.user == lid.user)
        }
        Server::Pn | Server::Hosted => recipient_bare.user == own_pn.user,
        _ => false,
    }
}

/// The outer `<message to>`, the DeviceSentMessage destinationJid, and the
/// reporting-token remote jid must share the participants' namespace.
/// WAWebSendMsgCreateFanoutStanza builds the whole stanza from one CHAT_JID
/// (always a bare user wid), so the `to` is the resolved wire jid whenever
/// the caller's namespace differs from it (LID upgrade, or PN downgrade on
/// an unmigrated account), and a device-qualified caller jid is normalized
/// to the bare chat jid. A `to` mixing namespaces with the participants is
/// rejected wholesale by the server with `ack error="400"`.
pub(crate) fn dm_stanza_to(recipient_bare: &Jid, to: &Jid) -> Jid {
    if recipient_bare.server.is_lid_family() || to.server.is_lid_family() {
        recipient_bare.clone()
    } else {
        to.to_non_ad()
    }
}

// This suite shares native Tokio/SQLite fixtures and blocking Signal-session setup.
#[cfg(all(test, not(target_arch = "wasm32")))]
#[allow(clippy::disallowed_methods)]
mod tests {
    mod action_identity_tests;
    mod creation_tests;
    mod dm_peer_identity_tests;
    mod message_reference_tests;
    mod pn_no_lid_tests;
    mod privacy_tokens;
    mod request_tests;
    mod restricted_chat;

    use super::*;
    use crate::test_utils::wait_for_lock_waiter;
    use std::mem::size_of_val;
    use std::str::FromStr;
    use wacore::proto_helpers::MessageBuilderExt;

    #[tokio::test]
    async fn boxed_send_future_layout_is_bounded() {
        let client = crate::test_utils::create_test_client().await;
        let message = wa::Message::default();
        let future = client.send_message_impl_inner(
            "559900000001@s.whatsapp.net".parse().unwrap(),
            &message,
            SendPipelineOptions::default(),
        );
        let size = size_of_val(&future);
        // Measured on stable CI: 2360 B under all-features and
        // 1800 B under default features. The instrumented send
        // future only exists with feature = "tracing", so the
        // higher bound applies only to that configuration; every
        // other configuration keeps the original 2048 B bound.
        let limit = if cfg!(feature = "tracing") {
            2360
        } else {
            2048
        };
        assert!(
            size <= limit,
            "boxed send phase grew to {size} B (limit {limit} B)"
        );
    }

    #[test]
    fn group_history_device_coverage_rejects_omitted_users_and_own_account() {
        let a: Jid = "10001@s.whatsapp.net".parse().unwrap();
        let b: Jid = "10002@s.whatsapp.net".parse().unwrap();
        let own: Jid = "10003@s.whatsapp.net".parse().unwrap();
        let requested = vec![a.clone(), b.clone(), own.clone()];
        assert!(
            require_history_device_coverage(&requested, &[a.clone(), b.clone(), own.clone()])
                .is_ok()
        );
        assert!(require_history_device_coverage(&requested, &[a.clone(), own]).is_err());
        assert!(require_history_device_coverage(&requested, &[a, b]).is_err());
        assert!(require_history_device_coverage(&requested, &[]).is_err());
    }

    #[tokio::test]
    async fn group_history_ack_waiter_is_removed_on_cancellation() {
        let client =
            crate::test_utils::create_test_client_with_failing_http("history_cancel").await;
        let (receiver, generation) = client.try_register_ack_waiter("history-id").unwrap();
        let guard = crate::request::ResponseWaiterGuard::new(
            client.response_waiters.clone(),
            "history-id".into(),
            generation,
        );
        let pending = async move {
            let _guard = guard;
            let _ = receiver.await;
        };
        let mut pending = Box::pin(pending);
        assert!(futures::poll!(pending.as_mut()).is_pending());
        drop(pending);
        assert!(client.try_register_ack_waiter("history-id").is_some());
    }

    #[test]
    fn status_revoke_requires_a_distinct_outer_stanza_id() {
        let target_id = "3EB0REVOKETARGET";
        let revoke = {
            let mut proto_ = wa::Message::default();
            proto_.protocol_message = waproto::protobuf::MessageField::some({
                let mut proto_ = wa::message::ProtocolMessage::default();
                proto_.r#type = Some(wa::message::protocol_message::Type::Revoke);
                proto_.key = waproto::protobuf::MessageField::some({
                    let mut proto = wa::MessageKey::default();
                    proto.id = Some(target_id.into());
                    proto
                });
                proto_
            });
            proto_
        };

        assert!(matches!(
            validate_status_message_id(&revoke, Some(target_id)),
            Err(SendError::InvalidRequest(_))
        ));
        assert!(validate_status_message_id(&revoke, Some("3EB0NEWSTANZAID")).is_ok());
        assert!(validate_status_message_id(&revoke, None).is_ok());
        assert!(matches!(
            validate_status_message_id(&revoke, Some("")),
            Err(SendError::InvalidRequest(_))
        ));

        let collision = crate::StatusSendOptions::default()
            .with_stanza_id(crate::StanzaId::new(target_id).unwrap());
        assert!(matches!(
            status_id_override(&revoke, &collision),
            Err(SendError::InvalidRequest(_))
        ));
    }

    #[test]
    fn status_overrides_keep_content_and_operation_domains_distinct() {
        use crate::{MessageId, StanzaId, StatusSendOptions};
        let post = wa::Message::default();
        let revoke = {
            let mut proto_ = wa::Message::default();
            proto_.protocol_message = waproto::protobuf::MessageField::some({
                let mut proto_ = wa::message::ProtocolMessage::default();
                proto_.r#type = Some(wa::message::protocol_message::Type::Revoke);
                proto_.key = waproto::protobuf::MessageField::some({
                    let mut proto = wa::MessageKey::default();
                    proto.id = Some("TARGET".into());
                    proto
                });
                proto_
            });
            proto_
        };
        let reaction = {
            let mut proto = wa::Message::default();
            proto.reaction_message =
                waproto::protobuf::MessageField::some(wa::message::ReactionMessage::default());
            proto
        };
        let content =
            StatusSendOptions::default().with_message_id(MessageId::new("CONTENT").unwrap());
        let operation =
            StatusSendOptions::default().with_stanza_id(StanzaId::new("OPERATION").unwrap());
        assert_eq!(
            status_id_override(&post, &content).unwrap(),
            Some("CONTENT")
        );
        for message in [&revoke, &reaction] {
            assert_eq!(
                status_id_override(message, &operation).unwrap(),
                Some("OPERATION")
            );
            assert!(matches!(
                status_id_override(message, &content),
                Err(SendError::InvalidRequest(_))
            ));
        }
        assert!(matches!(
            status_id_override(&post, &operation),
            Err(SendError::InvalidRequest(_))
        ));
        let both = content.with_stanza_id(StanzaId::new("OPERATION").unwrap());
        for message in [&post, &revoke, &reaction] {
            assert!(
                status_id_override(message, &StatusSendOptions::default())
                    .unwrap()
                    .is_none()
            );
            assert!(matches!(
                status_id_override(message, &both),
                Err(SendError::InvalidRequest(_))
            ));
            assert!(matches!(
                validate_status_message_id(message, Some("")),
                Err(SendError::InvalidRequest(_))
            ));
        }
        assert!(MessageId::new("").is_err());
        assert!(StanzaId::new("").is_err());
    }

    /// A DM that reached none of the recipient's devices must arrive at the
    /// caller as its own variant. Folded into `Internal`, a gateway can only
    /// tell it from a protobuf bug by matching on a message string.
    #[test]
    fn a_dm_with_no_recipient_device_stays_typed_through_the_send_path() {
        use wacore::send::NoRecipientDeviceError;

        let failed =
            wacore::send::DmStanzaError::NoRecipient(NoRecipientDeviceError::EncryptionFailed {
                attempted: 2,
                source: wacore::error::BoxedErrorSource::new(
                    wacore::send::DeviceEncryptionError::NoCiphertext,
                ),
            });
        let mapped = SendError::from(failed);
        let SendError::NoRecipientDevice(NoRecipientDeviceError::EncryptionFailed {
            attempted,
            ..
        }) = &mapped
        else {
            panic!("expected NoRecipientDevice, got {mapped:?}");
        };
        assert_eq!(*attempted, 2);

        let typed = SendError::from(wacore::send::DmStanzaError::NoRecipient(
            NoRecipientDeviceError::Unresolved,
        ));
        assert!(matches!(
            typed,
            SendError::NoRecipientDevice(NoRecipientDeviceError::Unresolved)
        ));
        assert!(
            std::error::Error::source(&typed).is_some(),
            "the typed cause must stay in the source chain"
        );

        let primary = SendError::from(crate::client::SessionEnsureError::PrimaryRejected(
            wacore::send::PrimaryDeviceRejected::new(406),
        ));
        assert!(matches!(primary, SendError::PrimaryDeviceRejected(_)));
    }

    #[test]
    fn prekey_fetch_iq_failures_remain_matchable() {
        let error = crate::client::SessionEnsureError::PreKeyFetch(
            crate::prekeys::PreKeyFetchError::Iq(IqError::Timeout),
        );
        assert!(matches!(
            SendError::from(error),
            SendError::Iq(IqError::Timeout)
        ));

        let response = crate::test_utils::node_to_owned_ref(
            &NodeBuilder::new("iq").attr("type", "error").build(),
        );
        let rejected = IqError::ServerError {
            code: 429,
            text: "rate limited".into(),
            error_type: None,
            backoff: Some(5),
            response: crate::request::RejectionStanza::from(response),
        };
        let error = crate::client::SessionEnsureError::PreKeyFetch(
            crate::prekeys::PreKeyFetchError::Iq(rejected),
        );
        assert!(matches!(
            SendError::from(error),
            SendError::Iq(IqError::ServerError {
                code: 429,
                backoff: Some(5),
                ..
            })
        ));

        let error = crate::client::SessionEnsureError::PreKeyFetch(
            crate::prekeys::PreKeyFetchError::PrimaryIdentityChanged,
        );
        let mapped = SendError::from(error);
        assert!(matches!(mapped, SendError::SessionEnsure(_)));
        assert!(
            crate::ErrorChainExt::sources(&mapped)
                .any(|source| source.is::<crate::prekeys::PreKeyFetchError>())
        );
    }

    #[test]
    fn dm_stanza_to_follows_resolved_wire_namespace() {
        let pn: Jid = "5511987650001@s.whatsapp.net".parse().unwrap();
        let lid: Jid = "111000011112222@lid".parse().unwrap();

        // PN caller, PN wire (unmigrated or unmapped): caller jid preserved.
        assert_eq!(dm_stanza_to(&pn, &pn), pn);
        // PN caller upgraded to LID wire: `to` must be the LID.
        assert_eq!(dm_stanza_to(&lid, &pn), lid);
        // LID caller kept on LID wire: unchanged.
        assert_eq!(dm_stanza_to(&lid, &lid), lid);
        // LID caller downgraded to PN wire (unmigrated account): `to` must be
        // the PN — reusing the caller's LID would mix namespaces.
        assert_eq!(dm_stanza_to(&pn, &lid), pn);
        // Hosted namespaces follow the same family rule.
        let hosted: Jid = "5511987650001@hosted".parse().unwrap();
        let hosted_lid: Jid = "111000011112222@hosted.lid".parse().unwrap();
        assert_eq!(dm_stanza_to(&hosted_lid, &hosted), hosted_lid);
        assert_eq!(dm_stanza_to(&hosted, &hosted_lid), hosted);
        // Device-qualified caller jid is normalized to the bare chat jid.
        let pn_device: Jid = "5511987650001:5@s.whatsapp.net".parse().unwrap();
        assert_eq!(dm_stanza_to(&pn, &pn_device), pn);
    }

    #[test]
    fn ensure_self_in_group_shares_when_present_and_appends_when_absent() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let own: Jid = "999999999999@s.whatsapp.net".parse().unwrap();
        let other: Jid = "111111111111@s.whatsapp.net".parse().unwrap();

        // Self already a member (the common case): the shared Arc passes through
        // untouched, with no deep clone of the participant list.
        let with_self = Arc::new(GroupRoutingInfo::new(
            vec![other.to_non_ad(), own.to_non_ad()],
            AddressingMode::Pn,
        ));
        let out = ensure_self_in_group(with_self.clone(), &own);
        assert!(Arc::ptr_eq(&with_self, &out));

        // Self missing: a fresh GroupRoutingInfo is built with self appended.
        let without_self = Arc::new(GroupRoutingInfo::new(
            vec![other.to_non_ad()],
            AddressingMode::Pn,
        ));
        let out = ensure_self_in_group(without_self.clone(), &own);
        assert!(!Arc::ptr_eq(&without_self, &out));
        assert_eq!(out.participants.len(), 2);
        assert!(out.participants.iter().any(|p| p.is_same_user_as(&own)));
    }

    /// The resync exists to run once per divergence, not once per message: a
    /// group whose phash keeps disagreeing would otherwise ask the server for
    /// every member's device list on every send.
    #[tokio::test]
    async fn a_group_device_resync_in_flight_is_not_scheduled_again() {
        let client = crate::test_utils::create_test_client().await;
        let group: Jid = "120363000000000001@g.us".parse().unwrap();

        client.refresh_group_for_repair(&group, 0).await;
        client.refresh_group_for_repair(&group, 0).await;
        assert_eq!(client.pending_group_device_resync.len(), 1);
    }

    #[tokio::test]
    async fn a_group_resync_holds_its_mark_until_disconnect() {
        let client = crate::test_utils::create_test_client().await;
        let group: Jid = "120363000000000003@g.us".parse().unwrap();

        client.refresh_group_for_repair(&group, 0).await;
        // No socket here, so the work ends at once: what holds the mark now is
        // the cooldown, not a query still running.
        tokio::task::yield_now().await;
        assert_eq!(client.pending_group_device_resync.len(), 1);
        let _ = client.shutdown().await;
        assert_eq!(client.pending_group_device_resync.len(), 0);
    }

    /// The two queues are separate on purpose: the offline drain resolves every
    /// entry of `pending_device_sync` with a usync for a contact, and a group
    /// JID there would be queried as if it were one.
    #[tokio::test]
    async fn a_group_resync_never_enters_the_contact_sync_queue() {
        let client = crate::test_utils::create_test_client().await;
        let group: Jid = "120363000000000002@g.us".parse().unwrap();

        client.refresh_group_for_repair(&group, 0).await;

        assert_eq!(
            client.pending_device_sync.len(),
            0,
            "the contact queue must stay empty when a group is resynced"
        );
    }

    // The group SKDM pairwise fan-out must hold the SAME per-device session mutex
    // the DM path locks, so the two can't advance a shared device's ratchet at
    // once. Acquiring the group lock must block the DM per-device lock.
    #[tokio::test]
    async fn group_skdm_lock_shares_dm_per_device_session_mutex() {
        use wacore::client::context::SendContextResolver;

        let client = crate::test_utils::create_test_client().await;
        let device: Jid = "15551234567:3@s.whatsapp.net".parse().unwrap();

        // The exact mutex the DM send path would lock for this device.
        let keys = client
            .build_session_lock_keys(std::slice::from_ref(&device))
            .await;
        let dm_mutexes = client.session_mutexes_for(&keys).await;
        assert_eq!(dm_mutexes.len(), 2);
        assert!(
            dm_mutexes.iter().all(|mutex| mutex.try_lock().is_some()),
            "uncontended before the group lock"
        );

        // Hold the group SKDM lock for the same device.
        let guard = client
            .lock_device_sessions(std::slice::from_ref(&device))
            .await;
        assert!(
            dm_mutexes.iter().all(|mutex| mutex.try_lock().is_none()),
            "group SKDM fan-out must block the DM per-device session lock"
        );

        drop(guard);
        assert!(
            dm_mutexes.iter().all(|mutex| mutex.try_lock().is_some()),
            "the per-device session lock releases when the group guard drops"
        );
    }

    #[tokio::test]
    async fn send_message_to_status_without_reaction_errors() {
        let client = crate::test_utils::create_test_client().await;
        let to = Jid::status_broadcast();
        let err = client
            .send_message(to, {
                let mut proto = wa::Message::default();
                proto.conversation = Some("hi".into());
                proto
            })
            .await
            .expect_err("status@broadcast without reaction must error");
        let msg = format!("{err}");
        assert!(
            msg.contains("reaction_message") || msg.contains("status"),
            "unexpected error: {msg}"
        );
    }

    #[tokio::test]
    async fn broadcast_list_jid_rejected_on_send_path_without_frames() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let broadcast: Jid = "1234567890@broadcast".parse().unwrap();
        assert!(broadcast.is_broadcast_list());
        assert!(!broadcast.is_status_broadcast());
        for _ in 0..2 {
            let err = client
                .send_text(broadcast.clone(), "hi")
                .await
                .expect_err("broadcast list send must be rejected");
            assert!(
                matches!(err, SendError::InvalidRequest(_)),
                "unexpected error: {err:?}"
            );
            assert!(
                err.to_string().contains("broadcast list"),
                "error should name the broadcast list destination, got: {err}"
            );
        }
        assert_eq!(
            transport.sent_count(),
            0,
            "a rejected broadcast list send must not emit device-resolution IQs"
        );
    }

    #[tokio::test]
    async fn status_send_waits_for_distribution_guard() {
        let client = crate::test_utils::create_test_client().await;
        let own_pn: Jid = "15551234001@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000001@lid".parse().unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(own_pn)))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(own_lid)))
            .await;

        let status = Jid::status_broadcast();
        let held = client.group_distribution_lock(&status).await;
        let lock = client
            .group_distribution_locks
            .get(&status)
            .await
            .expect("cached distribution lock");
        let lock_refs = Arc::strong_count(&lock);
        let mut task = tokio::spawn({
            let client = client.clone();
            async move {
                let recipient: Jid = "100000000000002@lid".parse().unwrap();
                client
                    .send_status_message(
                        {
                            let mut proto = wa::Message::default();
                            proto.conversation = Some("serialized status".into());
                            proto
                        },
                        std::slice::from_ref(&recipient),
                        crate::features::status::StatusSendOptions::default(),
                    )
                    .await
            }
        });

        wait_for_lock_waiter(&lock, lock_refs).await;
        assert!(!task.is_finished(), "status send must wait for the lane");
        drop(held);

        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), &mut task)
            .await
            .expect("status send must resume")
            .expect("status task");
    }

    /// A status client whose one recipient can receive an SKDM without a
    /// single IQ: LID mapping, device list and pairwise session all seeded.
    async fn status_skdm_client() -> (
        Arc<Client>,
        Jid,
        Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        status_skdm_client_with_recipient_devices(&[0], None).await
    }

    async fn status_skdm_client_with_recipient_devices(
        recipient_devices: &[u16],
        backend: Option<Arc<dyn wacore::store::traits::Backend>>,
    ) -> (
        Arc<Client>,
        Jid,
        Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let (client, transport) = match backend {
            Some(backend) => {
                let fixture = crate::test_utils::create_iq_test_client_with_backend(backend).await;
                crate::test_utils::wait_for_lid_pn_startup(&fixture.0).await;
                fixture
            }
            None => crate::test_utils::create_iq_test_client().await,
        };
        let own_pn: Jid = "5511000000001@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000001@lid".parse().unwrap();
        let recipient_pn: Jid = "5511000000010@s.whatsapp.net".parse().unwrap();
        let recipient: Jid = "200000000000010@lid".parse().unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetAccount(Some(peer_test_account_proto())))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(own_pn.clone())))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(own_lid.clone())))
            .await;
        for (lid, pn) in [(&own_lid, &own_pn), (&recipient, &recipient_pn)] {
            client
                .add_lid_pn_mapping(
                    &lid.user,
                    &pn.user,
                    crate::lid_pn_cache::LearningSource::Usync,
                )
                .await
                .expect("seed lid-pn mapping");
        }
        let own_devices: &[u16] = &[0];
        for (pn, devices) in [(&own_pn, own_devices), (&recipient_pn, recipient_devices)] {
            client
                .device_registry_cache
                .raw_insert_for_tests(
                    Arc::from(pn.user.as_str()),
                    Arc::new(DeviceListRecord {
                        user: pn.user.as_str().into(),
                        devices: devices
                            .iter()
                            .map(|device| DeviceInfo::new(*device, None))
                            .collect(),
                        timestamp: wacore::time::now_secs(),
                        phash: None,
                        raw_id: None,
                    }),
                )
                .await;
        }
        crate::test_utils::seed_peer_session(&client, &recipient).await;
        (client, recipient, transport)
    }

    #[tokio::test]
    async fn warm_status_roster_read_releases_distribution_when_the_sender_retires() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        for change in [
            DeviceCommand::SetLid(Some(Jid::lid("100000000001888"))),
            DeviceCommand::SetId(Some(Jid::pn("5511000000001").with_device(7))),
            DeviceCommand::SetAccount(None),
        ] {
            let (mut backend, _) = ProbeBackend::new();
            let enabled = Arc::new(AtomicBool::new(false));
            let (_release, gate) = async_channel::bounded(1);
            let (entered, parked) = async_channel::bounded(1);
            backend.gate_method = "get_devices_batch";
            backend.gate_enabled = Some(Arc::clone(&enabled));
            backend.gate = Some(gate);
            backend.entered = Some(entered);
            let (client, recipient, transport) =
                status_skdm_client_with_recipient_devices(&[0], Some(Arc::new(backend))).await;
            let recipient_pn = Jid::pn(
                client
                    .lid_pn_cache
                    .get_phone_number(&recipient.user)
                    .await
                    .unwrap(),
            );
            client
                .send_status_message(
                    wa::Message::text("establish the sender key"),
                    std::slice::from_ref(&recipient_pn),
                    crate::features::status::StatusSendOptions::default(),
                )
                .await
                .unwrap();

            enabled.store(true, Ordering::Release);
            let send = tokio::spawn({
                let client = Arc::clone(&client);
                async move {
                    client
                        .send_status_message(
                            wa::Message::text("retired status"),
                            &[recipient_pn],
                            crate::features::status::StatusSendOptions::default(),
                        )
                        .await
                }
            });
            tokio::time::timeout(Duration::from_secs(5), parked.recv())
                .await
                .unwrap()
                .unwrap();
            client.persistence_manager.process_command(change).await;

            let status = Jid::status_broadcast();
            let guard = tokio::time::timeout(
                Duration::from_secs(5),
                client.group_distribution_lock_bounded(&status),
            )
            .await
            .expect("retirement releases the distribution lock while storage is parked")
            .unwrap();
            let result = send.await.unwrap();
            assert!(matches!(
                result,
                Err(SendError::DeviceSync(error))
                    if matches!(error.kind(), crate::usync::DeviceSyncErrorKind::StaleDeviceResponse)
            ));
            drop(guard);
            assert_eq!(transport.sent_count(), 1);
        }
    }

    async fn status_device_has_key(client: &Arc<Client>, user: &str, device: u16) -> Option<bool> {
        let rows = client
            .persistence_manager
            .get_sender_key_devices(&Jid::status_broadcast().to_string())
            .await
            .unwrap();
        crate::sender_key_device_cache::SenderKeyDeviceMap::from_db_rows(&rows)
            .device_has_key(user, device)
    }

    async fn status_recipient_has_key(client: &Arc<Client>, recipient: &Jid) -> Option<bool> {
        status_device_has_key(client, &recipient.user, 0).await
    }

    /// A status send refused by PrimaryRequired surfaces the same typed
    /// error as a group send. The stale recipient's registry entry is
    /// invalidated, the keyed recipient's entry stays, and no status stanza
    /// reaches the wire.
    #[tokio::test]
    async fn status_primary_refusal_surfaces_typed_send_error_and_invalidates() {
        use crate::error::ErrorChainExt;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let (client, recipient, transport) = status_skdm_client().await;
        let extra_pn: Jid = "5511000000099@s.whatsapp.net".parse().unwrap();
        let extra_lid: Jid = "200000000000099@lid".parse().unwrap();
        client
            .add_lid_pn_mapping(
                &extra_lid.user,
                &extra_pn.user,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .expect("seed lid-pn mapping");
        client
            .device_registry_cache
            .raw_insert_for_tests(
                Arc::from(extra_pn.user.as_str()),
                Arc::new(DeviceListRecord {
                    user: extra_pn.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                }),
            )
            .await;
        assert!(
            client
                .device_registry_cache
                .get(extra_pn.user.as_str())
                .await
                .is_some(),
            "the fixture seeds the extra recipient's device list"
        );

        let frame_index = transport.sent_count();
        let send_client = Arc::clone(&client);
        let recipients = vec![recipient.clone(), extra_lid.clone()];
        let send = tokio::spawn(async move {
            send_client
                .send_status_message(
                    wa::Message::text("status"),
                    &recipients,
                    crate::features::status::StatusSendOptions::default(),
                )
                .await
        });
        let frame = crate::test_utils::decode_sent_iq(&transport, frame_index).await;
        let node = frame.get();
        assert_eq!(
            node.attrs().optional_string("xmlns").as_deref(),
            Some("encrypt"),
            "the first new frame is the prekey fetch"
        );
        let iq_id = node
            .attrs()
            .optional_string("id")
            .expect("the prekey fetch carries an id")
            .into_owned();
        let refusal = NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("id", &iq_id)
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("error")
                .attr("code", "406")
                .attr("text", "not-acceptable")
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &iq_id, &refusal).await;
        let result = tokio::time::timeout(std::time::Duration::from_secs(10), send)
            .await
            .expect("the refused send settles")
            .unwrap();
        let Err(error) = result else {
            panic!("an unkeyed primary refuses the status send");
        };
        let SendError::RequiredSenderKeyDistribution(failure) = &error else {
            panic!("the refusal reaches callers as its own variant, got {error:?}");
        };
        assert!(
            matches!(
                failure.cause(),
                wacore::send::RequiredDistributionCause::PrimaryIncomplete {
                    encrypted: 1,
                    required: 2
                }
            ),
            "the cause names the primary shortfall: {}",
            failure.cause()
        );
        assert!(
            failure
                .stale_device_users()
                .iter()
                .any(|user| user == extra_lid.user.as_str() || user == extra_pn.user.as_str()),
            "the stale list names the refused recipient: {:?}",
            failure.stale_device_users()
        );
        assert_eq!(
            error.server_rejection().map(|rejection| rejection.code),
            Some(406),
            "the 406 stays classified through the send error"
        );
        assert!(
            client
                .device_registry_cache
                .get(extra_pn.user.as_str())
                .await
                .is_none(),
            "the stale registry entry is invalidated before the error returns"
        );
        assert!(
            client
                .device_registry_cache
                .get("5511000000010")
                .await
                .is_some(),
            "the keyed recipient's registry entry stays cached"
        );
        for index in 0..transport.sent_count() {
            let frame = crate::test_utils::decode_sent_iq(&transport, index).await;
            assert_ne!(
                frame.get().tag,
                "message",
                "no status stanza reaches the wire"
            );
        }
    }

    /// Send a status whose only missing session is `companion`. The fixture
    /// seeds everything else, so the next frame is the companion's prekey
    /// fetch. Assert that exact request, answer it with a 503, and return
    /// the send result.
    async fn send_status_failing_companion_fetch(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        recipient: &Jid,
        companion: &Jid,
        text: &str,
    ) -> SendResult {
        let frame_index = transport.sent_count();
        let send = client.send_status_message(
            wa::Message::text(text),
            std::slice::from_ref(recipient),
            crate::features::status::StatusSendOptions::default(),
        );
        let answer = async {
            let frame = crate::test_utils::decode_sent_iq(transport, frame_index).await;
            let node = frame.get();
            assert_eq!(
                node.tag.as_ref(),
                "iq",
                "frame {frame_index} is the prekey fetch, {} xmlns {:?}",
                node.tag.as_ref(),
                node.attrs().optional_string("xmlns")
            );
            assert_eq!(
                node.attrs().optional_string("xmlns").as_deref(),
                Some("encrypt")
            );
            let id = node
                .attrs()
                .optional_string("id")
                .expect("the prekey fetch carries an id")
                .into_owned();
            assert_eq!(
                node.children().unwrap_or_default().len(),
                1,
                "the iq carries only the key node, not an identity query"
            );
            let key = node
                .get_optional_child("key")
                .expect("the prekey fetch carries a key node");
            let users = key.children().unwrap_or_default();
            assert_eq!(users.len(), 1, "the fetch asks only for the companion");
            assert_eq!(users[0].tag.as_ref(), "user");
            assert_eq!(
                users[0].attrs().optional_jid("jid"),
                Some(companion.clone())
            );
            let response = NodeBuilder::new("iq")
                .attr("id", id.as_str())
                .attr("type", "result")
                .children([NodeBuilder::new("list")
                    .children([NodeBuilder::new("user")
                        .attr("jid", wacore_binary::NodeValue::Jid(companion.clone()))
                        .children([NodeBuilder::new("error")
                            .attr("code", "503")
                            .attr("text", "service-unavailable")
                            .build()])
                        .build()])
                    .build()])
                .build();
            crate::test_utils::answer_iq(client, &id, &response).await;
        };
        let (sent, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(send, answer)
        })
        .await
        .expect("the status send and its prekey answer complete");
        sent.expect("the status send reaches the wire")
    }

    fn deliver_status_ack(client: &Arc<Client>, message_id: &str, error: Option<&str>) -> bool {
        let mut builder = NodeBuilder::new("ack")
            .attr("class", "message")
            .attr("id", message_id)
            .attr("from", "status@broadcast");
        if let Some(error) = error {
            builder = builder.attr("error", error);
        }
        client.handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&builder.build()))
    }

    /// WA Web marks status recipients only after the ack
    /// (`markStatusHasSenderKey` follows the awaited send), so a stanza the
    /// server has not answered yet must leave them cold, and the ack is what
    /// warms them. A second, warm status then retains no waiter at all.
    #[tokio::test]
    async fn status_skdm_recipients_are_marked_only_on_ack() {
        let (client, recipient, _transport) = status_skdm_client().await;
        let result = client
            .send_status_message(
                wa::Message::text("status"),
                std::slice::from_ref(&recipient),
                crate::features::status::StatusSendOptions::default(),
            )
            .await
            .expect("status send reaches the wire");

        assert_ne!(
            status_recipient_has_key(&client, &recipient).await,
            Some(true),
            "the write alone must not mark the recipient warm"
        );
        assert!(
            deliver_status_ack(&client, result.message_id.as_str(), None),
            "the status waiter claims its ack"
        );

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while status_recipient_has_key(&client, &recipient).await != Some(true) {
            assert!(
                std::time::Instant::now() < deadline,
                "a clean ack must mark the recipient warm"
            );
            tokio::task::yield_now().await;
        }

        client
            .send_status_message(
                wa::Message::text("status again"),
                std::slice::from_ref(&recipient),
                crate::features::status::StatusSendOptions::default(),
            )
            .await
            .expect("warm status send reaches the wire");
        assert!(
            client.response_waiters_guard().is_empty(),
            "a warm status distributes nothing and retains no waiter"
        );
    }

    /// WA Web status marks only the devices that encrypted successfully
    /// (`keyedDevices` in `WAWebEncryptAndSendStatusMsg`), unlike a group,
    /// which marks the full distribution list. A companion whose prekey
    /// fetch fails therefore stays cold after a clean ack that keyed its
    /// primary, and the next status still distributes to it.
    #[tokio::test]
    async fn a_status_companion_that_got_no_skdm_stays_cold_after_a_clean_ack() {
        let (client, recipient, transport) =
            status_skdm_client_with_recipient_devices(&[0, 5], None).await;
        let companion = recipient.with_device(5);

        let first = send_status_failing_companion_fetch(
            &client,
            &transport,
            &recipient,
            &companion,
            "status one",
        )
        .await;
        assert!(deliver_status_ack(&client, first.message_id.as_str(), None));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while status_recipient_has_key(&client, &recipient).await != Some(true) {
            assert!(
                std::time::Instant::now() < deadline,
                "a clean ack must mark the delivered primary warm"
            );
            tokio::task::yield_now().await;
        }
        // The ack settles under this lock. Acquiring it waits for that task
        // to finish marking, so the companion check below is not a race.
        {
            let _settle_barrier = client
                .group_distribution_lock(&Jid::status_broadcast())
                .await;
        }
        assert_ne!(
            status_device_has_key(&client, &recipient.user, 5).await,
            Some(true),
            "a companion that produced no enc node must not be marked warm by the ack"
        );

        let _second = send_status_failing_companion_fetch(
            &client,
            &transport,
            &recipient,
            &companion,
            "status two",
        )
        .await;
        assert!(
            client.response_waiters_guard().is_empty(),
            "the second status distributed to no device, so it retains no SKDM waiter"
        );
    }

    /// A nacked status stanza delivered no SKDM, so its recipients stay cold
    /// and the next status redistributes to them instead of skipping them as
    /// warm forever.
    #[tokio::test]
    async fn a_nacked_status_leaves_recipients_cold_for_the_next_send() {
        let (client, recipient, _transport) = status_skdm_client().await;
        let result = client
            .send_status_message(
                wa::Message::text("status"),
                std::slice::from_ref(&recipient),
                crate::features::status::StatusSendOptions::default(),
            )
            .await
            .expect("status send reaches the wire");
        assert!(deliver_status_ack(
            &client,
            result.message_id.as_str(),
            Some("479")
        ));
        tokio::task::yield_now().await;
        assert_ne!(
            status_recipient_has_key(&client, &recipient).await,
            Some(true),
            "a nack must not mark the recipient warm"
        );

        let retry = client
            .send_status_message(
                wa::Message::text("status retry"),
                std::slice::from_ref(&recipient),
                crate::features::status::StatusSendOptions::default(),
            )
            .await
            .expect("second status send reaches the wire");
        assert!(
            deliver_status_ack(&client, retry.message_id.as_str(), None),
            "the redistributing send registers its own waiter"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while status_recipient_has_key(&client, &recipient).await != Some(true) {
            assert!(
                std::time::Instant::now() < deadline,
                "the acked redistribution marks the recipient warm"
            );
            tokio::task::yield_now().await;
        }
    }

    /// A rotation while the ack is in flight replaces the chain the
    /// recipients received; the delayed ack must not mark them warm for the
    /// replacement key, or no later status would redistribute to them.
    #[tokio::test]
    async fn a_status_ack_after_rotation_does_not_mark_recipients_warm() {
        let (client, recipient, _transport) = status_skdm_client().await;
        let result = client
            .send_status_message(
                wa::Message::text("status"),
                std::slice::from_ref(&recipient),
                crate::features::status::StatusSendOptions::default(),
            )
            .await
            .expect("status send reaches the wire");

        client
            .force_rotate_own_sender_key(&Jid::status_broadcast())
            .await;
        assert!(deliver_status_ack(
            &client,
            result.message_id.as_str(),
            None
        ));
        tokio::task::yield_now().await;
        assert_ne!(
            status_recipient_has_key(&client, &recipient).await,
            Some(true),
            "an ack for the retired chain must not warm the replacement"
        );

        let retry = client
            .send_status_message(
                wa::Message::text("status retry"),
                std::slice::from_ref(&recipient),
                crate::features::status::StatusSendOptions::default(),
            )
            .await
            .expect("second status send reaches the wire");
        assert!(deliver_status_ack(&client, retry.message_id.as_str(), None));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while status_recipient_has_key(&client, &recipient).await != Some(true) {
            assert!(
                std::time::Instant::now() < deadline,
                "the acked redistribution of the new chain marks the recipient warm"
            );
            tokio::task::yield_now().await;
        }
    }

    /// A second status reusing a pending explicit id must not replace the
    /// first send's ack waiter: one ack cannot settle both markings.
    #[tokio::test]
    async fn a_duplicate_pending_status_id_is_refused_before_the_write() {
        let (client, recipient, _transport) = status_skdm_client().await;
        let options = || {
            crate::features::status::StatusSendOptions::default()
                .with_message_id(crate::MessageId::try_from("DUP-STATUS-ID".to_string()).unwrap())
        };
        client
            .send_status_message(
                wa::Message::text("status"),
                std::slice::from_ref(&recipient),
                options(),
            )
            .await
            .expect("first status send reaches the wire");
        let err = client
            .send_status_message(
                wa::Message::text("status again"),
                std::slice::from_ref(&recipient),
                options(),
            )
            .await
            .expect_err("duplicate pending id must be refused");
        assert!(matches!(err, SendError::InvalidRequest(_)), "{err:?}");
    }

    /// A retry receipt after the write marks the recipient cold for repair;
    /// the delayed ack of that same stanza must not overwrite the forget.
    #[tokio::test]
    async fn a_status_ack_after_retry_forget_does_not_mark_recipients_warm() {
        let (client, recipient, _transport) = status_skdm_client().await;
        let result = client
            .send_status_message(
                wa::Message::text("status"),
                std::slice::from_ref(&recipient),
                crate::features::status::StatusSendOptions::default(),
            )
            .await
            .expect("status send reaches the wire");
        client
            .mark_forget_sender_key(
                &Jid::status_broadcast().to_string(),
                std::slice::from_ref(&recipient),
            )
            .await
            .expect("forget lands");
        assert!(deliver_status_ack(
            &client,
            result.message_id.as_str(),
            None
        ));
        tokio::task::yield_now().await;
        assert_ne!(
            status_recipient_has_key(&client, &recipient).await,
            Some(true),
            "the older ack must preserve the retry-forget state"
        );
    }

    // A logged-out send goes through send_message_impl, whose internal
    // `ClientError::NotLoggedIn` is threaded as `anyhow`. The wrapper must
    // surface the typed `SendError::NotLoggedIn`, not the `Internal` catch-all,
    // so callers can match it (regression test for r3432644890).
    #[tokio::test]
    async fn send_message_logged_out_dm_returns_not_logged_in() {
        let client = crate::test_utils::create_test_client().await;
        let to: Jid = "111111111111@s.whatsapp.net".parse().unwrap();
        let err = client
            .send_message(to, {
                let mut proto = wa::Message::default();
                proto.conversation = Some("hi".into());
                proto
            })
            .await
            .expect_err("logged-out DM send must error");
        assert!(
            matches!(err, SendError::NotLoggedIn),
            "expected SendError::NotLoggedIn, got: {err:?}"
        );
    }

    // Edit path resolves the sender before the wire, so a logged-out DM edit
    // must surface the typed NotLoggedIn (not the Internal catch-all).
    #[tokio::test]
    async fn edit_message_logged_out_dm_returns_not_logged_in() {
        let client = crate::test_utils::create_test_client().await;
        let to: Jid = "111111111111@s.whatsapp.net".parse().unwrap();
        let err = client
            .edit_message_raw(
                to,
                "ORIG_ID",
                {
                    let mut proto = wa::Message::default();
                    proto.conversation = Some("x".into());
                    proto
                },
                EditOptions::default(),
            )
            .await
            .expect_err("logged-out DM edit must error");
        assert!(
            matches!(err, SendError::NotLoggedIn),
            "expected SendError::NotLoggedIn, got: {err:?}"
        );
    }

    // Invalid operation IDs now fail before an EditOptions can carry them.
    #[test]
    fn edit_options_cannot_carry_an_empty_stanza_id() {
        assert_eq!(
            crate::StanzaId::new(""),
            Err(crate::MessageRefError::EmptyStanzaId)
        );
    }

    #[tokio::test]
    async fn send_message_to_status_reaction_rejects_non_user_participant() {
        let client = crate::test_utils::create_test_client().await;
        let to = Jid::status_broadcast();
        let err = client
            .send_message(to, {
                let mut proto = wa::Message::default();
                proto.reaction_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::ReactionMessage::default();
                    proto.key = waproto::protobuf::MessageField::some({
                        let mut proto = wa::MessageKey::default();
                        proto.remote_jid = Some("status@broadcast".into());
                        proto.from_me = Some(false);
                        proto.id = Some("ORIGID".into());
                        proto.participant = Some("120363040237990503@g.us".into());
                        proto
                    });
                    proto.text = Some("❤️".into());
                    proto.sender_timestamp_ms = Some(1);
                    proto
                });
                proto
            })
            .await
            .expect_err("group JID as participant must error");
        assert!(
            format!("{err}").contains("user JID"),
            "expected user-JID error, got: {err}"
        );
    }

    #[tokio::test]
    async fn send_message_to_status_reaction_without_participant_errors() {
        let client = crate::test_utils::create_test_client().await;
        let to = Jid::status_broadcast();
        let err = client
            .send_message(to, {
                let mut proto = wa::Message::default();
                proto.reaction_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::ReactionMessage::default();
                    proto.key = waproto::protobuf::MessageField::some({
                        let mut proto = wa::MessageKey::default();
                        proto.remote_jid = Some("status@broadcast".into());
                        proto.from_me = Some(false);
                        proto.id = Some("ORIGID".into());
                        proto.participant = None;
                        proto
                    });
                    proto.text = Some("❤️".into());
                    proto.sender_timestamp_ms = Some(1);
                    proto
                });
                proto
            })
            .await
            .expect_err("reaction without key.participant must error");
        assert!(
            format!("{err}").contains("participant"),
            "expected participant error, got: {err}"
        );
    }

    #[test]
    fn test_revoke_type_default_is_sender() {
        // RevokeType::Sender is the default (for deleting own messages)
        let revoke_type = RevokeType::default();
        assert_eq!(revoke_type, RevokeType::Sender);
    }

    /// A group whose metadata, device lists and pairwise sessions are all
    /// primed, so a send reaches the wire without a single IQ and the captured
    /// frames are exactly the message stanzas the test asked for.
    use wacore::types::message::AddressingMode;

    #[tokio::test]
    async fn pn_group_send_does_not_retry_roster_lookup_after_sender_retirement() {
        use crate::lid_pn_cache::{LearningSource, LidPnEntry};
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let (mut backend, _) = ProbeBackend::new();
        let enabled = Arc::new(AtomicBool::new(false));
        let (_release, gate) = async_channel::bounded(1);
        let (entered, parked) = async_channel::bounded(1);
        backend.gate_method = "get_devices_batch";
        // The paired sender's roster is read before the peer alias proof.
        backend.gate_skip = 1;
        backend.gate_enabled = Some(Arc::clone(&enabled));
        backend.gate = Some(gate);
        backend.entered = Some(entered);
        let fixture = GroupSendFixture::with_probe_backend(Arc::new(backend)).await;
        fixture.send_text("distribute the initial group key").await;
        let client = &fixture.client;
        let peer_lid = "200000000001887";
        client
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                peer_lid,
                fixture.member.user.as_str(),
                100,
                LearningSource::Usync,
            ))
            .await;
        let roster = DeviceListRecord {
            user: peer_lid.into(),
            devices: [DeviceInfo::new(0, None)].into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        };
        client
            .persistence_manager
            .backend()
            .update_device_list(roster.clone())
            .await
            .unwrap();
        client
            .device_registry_cache
            .raw_insert_for_tests(Arc::clone(&roster.user), Arc::new(roster))
            .await;
        client.group_devices_memo.invalidate(&fixture.group).await;

        enabled.store(true, Ordering::Release);
        let send = tokio::spawn({
            let client = Arc::clone(client);
            let group = fixture.group.clone();
            async move { client.send_text(group, "retired send").await }
        });
        tokio::time::timeout(Duration::from_secs(5), parked.recv())
            .await
            .unwrap()
            .unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000000001887"))))
            .await;
        let result = tokio::time::timeout(Duration::from_secs(5), send)
            .await
            .expect("the retired send must stop while subsequent reads remain parked")
            .unwrap();
        assert!(matches!(
            result,
            Err(SendError::DeviceSync(error))
                if matches!(error.kind(), crate::usync::DeviceSyncErrorKind::StaleDeviceResponse)
        ));
        assert_eq!(fixture.transport.sent_count(), 1);
    }

    struct GroupSendFixture {
        client: Arc<Client>,
        transport: Arc<crate::transport::mock::CapturingMockTransport>,
        group: Jid,
        member: Jid,
        /// The identity this group addresses us by: our LID in a LID group,
        /// our phone JID otherwise. Companion devices and their sessions have
        /// to live under it, or a warm send's own-device SKDM target has no
        /// session and the send blocks on a prekey fetch.
        own_sending: Jid,
        /// Every recipient device the group resolves to (own device excluded).
        recipient_devices: usize,
    }

    impl GroupSendFixture {
        async fn new() -> Self {
            Self::with_addressing(AddressingMode::Pn, 2).await
        }

        /// A group whose participants are LID-addressed, with the LID↔PN pairs
        /// both in the group metadata's map and durably in the client's LID-PN
        /// cache — the state a client that has already synced the group is in.
        ///
        /// Not a cosmetic variant of the PN fixture: LID mode is what puts
        /// `GroupRoutingInfo::phone_jid_for_lid_user` on the resolve path (once per
        /// participant, on the way in and on the way back), so it is the mode
        /// where a device-memo miss is most expensive. PR #1283 named it as
        /// the largest gap in its own coverage.
        async fn new_lid(member_count: usize) -> Self {
            Self::with_addressing(AddressingMode::Lid, member_count).await
        }

        async fn with_probe_backend(backend: Arc<dyn wacore::store::traits::Backend>) -> Self {
            Self::with_addressing_and_backend(AddressingMode::Pn, 2, Some(backend)).await
        }

        async fn with_addressing(addressing_mode: AddressingMode, member_count: usize) -> Self {
            Self::with_addressing_and_backend(addressing_mode, member_count, None).await
        }

        async fn with_addressing_and_backend(
            addressing_mode: AddressingMode,
            member_count: usize,
            backend: Option<Arc<dyn wacore::store::traits::Backend>>,
        ) -> Self {
            use wacore::client::context::GroupRoutingInfo;
            use wacore::store::traits::{DeviceInfo, DeviceListRecord};

            let is_lid = addressing_mode == AddressingMode::Lid;
            let (client, transport) = match backend {
                Some(backend) => {
                    crate::test_utils::create_iq_test_client_with_backend(backend).await
                }
                None => crate::test_utils::create_iq_test_client().await,
            };
            client
                .persistence_manager
                .process_command(DeviceCommand::SetAccount(Some(peer_test_account_proto())))
                .await;
            let own = Jid::from_str("5511000000001@s.whatsapp.net").unwrap();
            let own_lid = Jid::from_str("100000000000001@lid").unwrap();
            client
                .persistence_manager
                .process_command(DeviceCommand::SetId(Some(own.clone())))
                .await;
            client
                .persistence_manager
                .process_command(DeviceCommand::SetLid(Some(own_lid.clone())))
                .await;

            // Deterministic in the index so the same fixture at 2 members is a
            // prefix of the one at 64: reserved fictional numbers, and LIDs
            // from a range no real allocation uses.
            let member_users: Vec<String> = (0..member_count)
                .map(|index| format!("55110000{:05}", 10 + index))
                .collect();
            let member_lids: Vec<String> = (0..member_count)
                .map(|index| format!("2000000000{:05}", 10 + index))
                .collect();

            // Registry records go in under the PN key in both modes: the LID
            // resolve maps each participant back to its PN before querying
            // (LID usync is unreliable), then converts the answer to LID.
            // `raw_insert_for_tests` rather than `insert` — a seeded cache fill
            // must not look like a topology change, or the fixture would start
            // every memo one generation behind for reasons no client has.
            let mut durable_rosters = Vec::new();
            for user in [own.user.as_str()]
                .into_iter()
                .chain(member_users.iter().map(String::as_str))
            {
                let record = DeviceListRecord {
                    user: user.into(),
                    devices: [DeviceInfo::new(0, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                };
                if is_lid && user != own.user.as_str() {
                    durable_rosters.push(record.clone());
                }
                client
                    .device_registry_cache
                    .raw_insert_for_tests(Arc::from(user), Arc::new(record))
                    .await;
            }

            let participants: Vec<Jid> = if is_lid {
                member_lids
                    .iter()
                    .map(|lid| Jid::from_str(&format!("{lid}@lid")).unwrap())
                    .collect()
            } else {
                member_users
                    .iter()
                    .map(|user| Jid::from_str(&format!("{user}@s.whatsapp.net")).unwrap())
                    .collect()
            };
            for participant in &participants {
                crate::test_utils::seed_peer_session(&client, participant).await;
            }

            let group_info = if is_lid {
                let lid_to_pn = member_lids
                    .iter()
                    .zip(&member_users)
                    .map(|(lid, pn)| {
                        (
                            lid.as_str().into(),
                            Jid::from_str(&format!("{pn}@s.whatsapp.net")).unwrap(),
                        )
                    })
                    .collect();
                // Persist the pairs the way a synced client holds them, so the
                // receive path's `can_skip_relearn` fast exit is reachable.
                // Without this every inbound message re-learns the mapping and
                // the fixture would report a topology write that a real warm
                // client does not perform.
                for (lid, pn) in member_lids.iter().zip(&member_users) {
                    client
                        .add_lid_pn_mapping(lid, pn, crate::lid_pn_cache::LearningSource::Usync)
                        .await
                        .expect("seeding a lid-pn pair must succeed against the test backend");
                }
                client
                    .add_lid_pn_mapping(
                        &own_lid.user,
                        &own.user,
                        crate::lid_pn_cache::LearningSource::Usync,
                    )
                    .await
                    .expect("seeding our own lid-pn pair must succeed");
                client
                    .persistence_manager
                    .backend()
                    .update_device_lists(durable_rosters)
                    .await
                    .expect("persist the PN rosters used by alias memo tests");
                GroupRoutingInfo::with_lid_to_pn_map(
                    participants.clone(),
                    addressing_mode,
                    lid_to_pn,
                )
            } else {
                GroupRoutingInfo::new(participants.clone(), addressing_mode)
            };

            let group = Jid::from_str("120363000000000042@g.us").unwrap();
            client
                .get_group_cache()
                .insert(group.clone(), Arc::new(group_info))
                .await;

            Self {
                client,
                transport,
                group,
                member: participants[0].clone(),
                own_sending: if is_lid { own_lid } else { own },
                recipient_devices: participants.len(),
            }
        }

        /// Give our own account a companion device and a pairwise session for
        /// it, and return its JID.
        ///
        /// The default fixture has only our primary, which `filter_skdm_targets`
        /// excludes as the sender — so without this the warm steady state has
        /// nothing to distribute and the own-device half of the partition is
        /// never exercised. Production almost always has one (the phone plus
        /// this linked client), and WA Web never marks own devices warm, so a
        /// warm send re-targets it every time.
        async fn add_own_companion(&self, device_id: u16) -> Jid {
            use wacore::store::traits::{DeviceInfo, DeviceListRecord};

            let own = self
                .client
                .persistence_manager
                .get_device_snapshot()
                .pn
                .clone()
                .expect("own pn");
            // The registry record stays PN-keyed in both modes, matching how
            // the fixture seeds every other user; the LID resolve reaches it
            // through the mapping.
            let record = DeviceListRecord {
                user: own.user.as_str().into(),
                devices: [DeviceInfo::new(0, None), DeviceInfo::new(device_id, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            };
            self.client
                .device_registry_cache
                .raw_insert_for_tests(Arc::from(own.user.as_str()), Arc::new(record))
                .await;
            let companion = self.own_sending.with_device(device_id);
            crate::test_utils::seed_peer_session(&self.client, &companion).await;
            companion
        }

        /// `send_text` under a caller-chosen id, so a test can address the ack
        /// the send registers its phash waiter under.
        async fn send_with_id(&self, message_id: &str) {
            self.client
                .send_message_with_options(
                    self.group.clone(),
                    wa::Message::text("hi"),
                    SendOptions::default()
                        .with_message_id(crate::MessageId::new(message_id).unwrap()),
                )
                .await
                .expect("group text send should reach the wire");
        }

        /// Feed the server's `<ack>` back through the read loop's own entry
        /// point. Returns whether a waiter claimed it.
        /// The id of the first IQ sent from `from` onward carrying `xmlns`,
        /// waiting for the frame to appear: the sender is a detached task, so
        /// the frame is not on the wire when the caller reaches this point.
        async fn next_iq_id_with_xmlns(&self, from: usize, xmlns: &str) -> Option<String> {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                for index in from..self.transport.sent_count() {
                    let node = crate::test_utils::decode_sent_iq(&self.transport, index).await;
                    let node = node.get();
                    if node.attrs().optional_string("xmlns").as_deref() == Some(xmlns) {
                        return node.attrs().optional_string("id").map(|id| id.to_string());
                    }
                }
                if std::time::Instant::now() >= deadline {
                    return None;
                }
                tokio::task::yield_now().await;
            }
        }

        async fn deliver_ack(&self, message_id: &str, phash: Option<&str>) -> bool {
            let mut builder = NodeBuilder::new("ack")
                .attr("class", "message")
                .attr("id", message_id)
                .attr("from", "s.whatsapp.net");
            if let Some(phash) = phash {
                builder = builder.attr("phash", phash);
            }
            let marshaled = wacore_binary::marshal::marshal_ref(&builder.build().as_node_ref())
                .expect("valid node");
            let node = wacore_binary::OwnedNodeRef::new(
                wacore_binary::util::unpack(&marshaled)
                    .expect("packed payload")
                    .into_owned(),
            )
            .expect("valid node");
            self.client.handle_ack_response_arc(&Arc::new(node))
        }

        /// The server rejecting the stanza: an `<ack>` carrying `error`.
        fn deliver_nack(&self, message_id: &str, code: &str) -> bool {
            self.deliver_nack_in(message_id, "error", code)
        }

        fn deliver_nack_in(&self, message_id: &str, attr: &'static str, code: &str) -> bool {
            let node = NodeBuilder::new("ack")
                .attr("class", "message")
                .attr("id", message_id)
                .attr("from", &self.group)
                .attr(attr, code)
                .build();
            self.client
                .handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&node))
        }

        async fn drive_cold_send_until_marked(
            &self,
            send: impl Future,
        ) -> Arc<wacore_binary::OwnedNodeRef> {
            let mut index = self.transport.sent_count();
            let marked = async {
                let message = loop {
                    let stanza = self.stanza(index).await;
                    if stanza.get().tag == "message" {
                        break stanza;
                    }
                    index += 1;
                };
                // The cold send holds the distribution lock through marking. Keep
                // polling it until it releases SQLite's only write permit.
                drop(self.client.group_distribution_lock(&self.group).await);
                assert_eq!(self.member_has_sender_key().await, Some(true));
                message
            };
            tokio::select! {
                biased;
                _ = send => panic!("send completed before the ACK"),
                message = marked => message,
                _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {
                    panic!("cold send did not reach the wire and mark its recipients")
                }
            }
        }

        async fn member_has_sender_key(&self) -> Option<bool> {
            let rows = self
                .client
                .persistence_manager
                .get_sender_key_devices(&self.group.to_string())
                .await
                .unwrap();
            crate::sender_key_device_cache::SenderKeyDeviceMap::from_db_rows(&rows)
                .device_has_key(&self.member.user, 0)
        }

        async fn send_text(&self, text: &str) {
            self.client
                .send_message(self.group.clone(), wa::Message::text(text))
                .await
                .expect("group text send should reach the wire");
        }

        /// The topology-visible half of receiving a group message from
        /// `member`: the LID↔PN pair its stanza carries, fed through the same
        /// entry point the receive path uses.
        ///
        /// LID-mode groups only — a PN-addressed group's messages carry no
        /// second identifier, so there is nothing for the receive path to
        /// learn and nothing that could move the topology generation.
        async fn receive_from_member(&self) {
            let pn = self
                .client
                .get_group_cache()
                .get(&self.group)
                .await
                .expect("group metadata")
                .phone_jid_for_lid_user(&self.member.user)
                .cloned()
                .expect("the LID fixture maps every participant to a phone number");
            self.client
                .cache_lid_pn_from_message(&self.member, Some(&pn), false)
                .await;
        }

        async fn revoke(&self, message_id: &str, revoke_type: RevokeType) -> SendResult {
            self.client
                .revoke_message_raw(self.group.clone(), message_id, revoke_type)
                .await
                .expect("revoke should reach the wire")
        }

        fn admin_revoke(&self) -> RevokeType {
            RevokeType::Admin {
                original_sender: self.member.clone(),
            }
        }

        async fn stanza(&self, index: usize) -> Arc<wacore_binary::OwnedNodeRef> {
            crate::test_utils::decode_sent_iq(&self.transport, index).await
        }

        /// Wire bytes of the `index`-th frame, the number the amplification is
        /// measured in.
        fn frame_len(&self, index: usize) -> usize {
            self.transport.sent()[index].len()
        }
    }

    async fn capture_message_retry(
        client: &Arc<Client>,
        chat: &Jid,
        sender: &Jid,
        id: &str,
    ) -> Arc<Node> {
        let capture =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id));
        let node = NodeBuilder::new("receipt")
            .attr("from", chat.clone())
            .attr("participant", sender.clone())
            .children([NodeBuilder::new("retry")
                .attr("id", id)
                .attr("count", 1)
                .build()])
            .build();
        let receipt = crate::types::events::Receipt::builder()
            .source(wacore::types::message::MessageSource {
                chat: chat.clone(),
                sender: sender.clone(),
                is_group: chat.is_group(),
                ..Default::default()
            })
            .message_ids(vec![id.into()])
            .timestamp(wacore::time::now_utc())
            .r#type(crate::types::presence::ReceiptType::Retry)
            .offline(false)
            .build();
        client
            .handle_retry_receipt(&receipt, &crate::test_utils::node_to_owned_ref(&node))
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), capture)
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn encrypted_group_comment_and_retry_carry_the_thread_author_lid() {
        let fixture = GroupSendFixture::new_lid(2).await;
        let client = &fixture.client;
        let group = &fixture.group;
        let author_lid = &fixture.member;
        let mapping = client.get_lid_pn_entry(author_lid).await.unwrap().unwrap();
        let author_pn = Jid::pn_device(mapping.phone_number.as_ref(), 0);
        let parent_id = "CAGPOST";
        let secret = crate::MessageSecret::from_bytes([0x6b; 32]);
        client
            .persistence_manager
            .backend()
            .put_msg_secrets(vec![wacore::store::traits::MsgSecretEntry {
                chat: group.to_non_ad_string().into(),
                sender: author_pn.to_non_ad_string().into(),
                msg_id: parent_id.into(),
                secret,
                expires_at: 0,
                message_ts: 0,
            }])
            .await
            .unwrap();
        let parent = crate::MessageRef::new(
            group,
            crate::MessageId::new(parent_id).unwrap(),
            Some(&author_pn),
            false,
        )
        .unwrap();
        let sent = client
            .comments()
            .send_text(&parent, "A reply")
            .await
            .unwrap();
        let key = sent
            .message
            .enc_comment_message
            .as_option()
            .and_then(|comment| comment.target_message_key.as_option())
            .unwrap();
        assert_eq!(
            key.participant.as_deref(),
            Some(author_pn.to_string().as_str())
        );

        let initial = fixture.stanza(0).await;
        // Drive the agreeing ack so the real hook binds the admitted
        // author devices; the receipt below waits on its gate.
        let phash = attr_value(&initial, "phash").expect("group stanza carries a phash");
        let ack = NodeBuilder::new("ack")
            .attr("class", "message")
            .attr("id", sent.message_id.as_str())
            .attr("phash", phash.as_str())
            .build();
        assert!(client.handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&ack)));
        let retry =
            capture_message_retry(client, group, author_lid, sent.message_id.as_str()).await;
        let initial_meta = initial.get().get_optional_child("meta").unwrap();
        let retry_meta = retry.get_optional_child("meta").unwrap();
        let (mut initial_meta, mut retry_meta) = (initial_meta.attrs(), retry_meta.attrs());
        for (id, author) in [
            (
                initial_meta.optional_string("thread_msg_id"),
                initial_meta.optional_jid("thread_msg_sender_jid"),
            ),
            (
                retry_meta.optional_string("thread_msg_id"),
                retry_meta.optional_jid("thread_msg_sender_jid"),
            ),
        ] {
            assert_eq!(id.as_deref(), Some(parent_id));
            assert_eq!(author.as_ref(), Some(author_lid));
        }
    }

    #[tokio::test]
    async fn prepared_schedule_can_retry_after_a_prewrite_failure() {
        use crate::ScheduledAcknowledgement;
        use wacore::iq::abprops::web::SCHEDULED_MESSAGES_SENDER_ENABLED;

        let (client, _) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let mut prepared = client
            .scheduled()
            .prepare(
                peer,
                wa::Message::text("retryable"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();

        let socket = client.noise_socket.lock().unwrap().take();
        assert!(prepared.publish().await.is_err());
        *client.noise_socket.lock().unwrap() = socket;

        let capture = client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id.as_str()));
        let (result, ()) = tokio::join!(prepared.publish(), async {
            let stanza = tokio::time::timeout(std::time::Duration::from_secs(3), capture)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                stanza.attrs().optional_string("id").as_deref(),
                Some(id.as_str())
            );
            let ack = NodeBuilder::new("ack")
                .attr("class", "message")
                .attr("id", id.as_str())
                .build();
            assert!(client.handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&ack)));
        });
        assert_eq!(
            result.unwrap().acknowledgement,
            ScheduledAcknowledgement::Accepted
        );
    }

    /// True when no ack waiter holds `id`. A successful probe registration
    /// is removed again before returning.
    fn ack_waiter_is_free(client: &Arc<Client>, id: &str) -> bool {
        let Some((rx, generation)) = client.try_register_ack_waiter(id) else {
            return false;
        };
        drop(rx);
        drop(crate::request::ResponseWaiterGuard::new(
            client.response_waiters.clone(),
            id.to_owned(),
            generation,
        ));
        true
    }

    async fn wait_for_group_cache_invalidation(fixture: &GroupSendFixture) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while fixture
            .client
            .get_group_cache()
            .get(&fixture.group)
            .await
            .is_some()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "rollback must invalidate the group cache"
            );
            tokio::task::yield_now().await;
        }
    }

    async fn scheduled_message_frame_count(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        id: &str,
    ) -> usize {
        let mut frames = 0;
        for index in 0..transport.sent_count() {
            let node = crate::test_utils::decode_sent_iq(transport, index).await;
            let node = node.get();
            if node.tag.as_ref() == "message"
                && node.attrs().optional_string("id").as_deref() == Some(id)
            {
                frames += 1;
            }
        }
        frames
    }

    /// A publish dropped after taking its wire but before any write must
    /// leave the same preparation publishable, with its ack waiter already
    /// removed, so an immediate retry writes exactly one stanza.
    #[tokio::test]
    async fn a_publish_dropped_before_the_write_can_retry_immediately() {
        use crate::ScheduledAcknowledgement;
        use wacore::iq::abprops::web::SCHEDULED_MESSAGES_SENDER_ENABLED;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, peer_lid) = seed_dm_wire_namespace_state(&client).await;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let mut prepared = client
            .scheduled()
            .prepare(
                peer,
                wa::Message::text("dropped before write"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        assert!(prepared.has_retry_wire_for_tests());

        let lock = client
            .session_lock_for(peer_lid.to_protocol_address().as_str())
            .await;
        let _held = lock.lock_arc().await;
        let baseline = Arc::strong_count(&lock);
        let mut publish = Box::pin(prepared.publish());
        // The publish future holds a clone of the session lock only once it
        // has taken the wire and parked on the lock inside the DM branch.
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::select! {
                biased;
                done = &mut publish => panic!("publish finished before the drop: {done:?}"),
                _ = wait_for_lock_waiter(&lock, baseline) => {}
            }
        })
        .await
        .expect("publish must reach the session lock before the drop");
        assert!(
            Arc::strong_count(&lock) > baseline,
            "publish must reach the session lock before the drop"
        );
        assert_eq!(
            scheduled_message_frame_count(&transport, id.as_str()).await,
            0
        );

        drop(publish);
        // No await between the drop and these checks. Restoration and
        // waiter removal must already have happened inside the drop.
        assert!(
            prepared.has_retry_wire_for_tests(),
            "a publish dropped before any write must keep its retry wire"
        );
        assert!(
            ack_waiter_is_free(&client, id.as_str()),
            "a publish dropped before any write must remove its ack waiter"
        );
        drop(_held);

        let capture = client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id.as_str()));
        let (result, ()) = tokio::join!(prepared.publish(), async {
            let stanza = tokio::time::timeout(std::time::Duration::from_secs(3), capture)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                stanza.attrs().optional_string("id").as_deref(),
                Some(id.as_str())
            );
            let ack = NodeBuilder::new("ack")
                .attr("class", "message")
                .attr("id", id.as_str())
                .build();
            assert!(client.handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&ack)));
        });
        let result = result.unwrap();
        assert_eq!(result.send.message_id, id);
        assert_eq!(result.acknowledgement, ScheduledAcknowledgement::Accepted);
        assert_eq!(
            scheduled_message_frame_count(&transport, id.as_str()).await,
            1
        );
        assert!(!prepared.has_retry_wire_for_tests());

        // The first attempt's settler gets its chance to run here. It must
        // not restore the wire the accepted retry consumed.
        tokio::task::yield_now().await;
        assert!(!prepared.has_retry_wire_for_tests());
        assert!(matches!(
            prepared.publish().await,
            Err(crate::ScheduledError::AlreadyAttempted)
        ));
    }

    /// The socket worker owns jobs it has taken from the queue. A publish
    /// dropped while its job waits behind a gated previous write must win
    /// the discard at the worker boundary, so the job never sends and an
    /// immediate retry writes the schedule exactly once.
    #[tokio::test]
    async fn a_publish_dropped_while_queued_discards_its_job() {
        use crate::ScheduledAcknowledgement;
        use std::time::Duration;
        use wacore::iq::abprops::web::SCHEDULED_MESSAGES_SENDER_ENABLED;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let mut prepared = client
            .scheduled()
            .prepare(
                peer.clone(),
                wa::Message::text("dropped while queued"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();

        let gate = transport.hold_sends().await;
        let previous = tokio::spawn({
            let client = client.clone();
            let peer = peer.clone();
            async move { client.send_message(peer, wa::Message::text("first")).await }
        });
        crate::test_utils::poll_until("previous write to reach the gated transport", || {
            transport.sends_started() == 1
        })
        .await;

        // The sent-node capture resolves during marshalling, at the start of
        // the same poll that enqueues the job and parks on its response.
        // With the worker gated in the transport, that park proves the job
        // sits queued and the worker has not claimed it yet.
        let mut capture = client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id.as_str()));
        let mut publish = Box::pin(prepared.publish());
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                biased;
                done = &mut publish => panic!("publish finished before the drop: {done:?}"),
                _ = crate::test_utils::poll_until("publish to enqueue its job", || {
                    matches!(capture.try_recv(), Ok(Some(_)))
                }) => {}
            }
        })
        .await
        .expect("publish must enqueue its job before the drop");
        assert!(futures::poll!(&mut publish).is_pending());
        assert_eq!(
            scheduled_message_frame_count(&transport, id.as_str()).await,
            0
        );

        drop(publish);
        assert!(
            prepared.has_retry_wire_for_tests(),
            "a queued publish dropped before the worker claims it must keep its wire"
        );
        assert!(
            ack_waiter_is_free(&client, id.as_str()),
            "a queued publish dropped before the worker claims it must free its waiter"
        );

        let mut capture = client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id.as_str()));
        let mut retry = Box::pin(prepared.publish());
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                biased;
                done = &mut retry => panic!("retry finished before the gate opened: {done:?}"),
                _ = crate::test_utils::poll_until("retry to enqueue its job", || {
                    matches!(capture.try_recv(), Ok(Some(_)))
                }) => {}
            }
        })
        .await
        .expect("retry must enqueue its job");
        assert_eq!(
            scheduled_message_frame_count(&transport, id.as_str()).await,
            0
        );

        drop(gate);
        crate::test_utils::poll_until("frames to reach the transport", || {
            transport.sent_count() >= 2
        })
        .await;
        let ack = NodeBuilder::new("ack")
            .attr("class", "message")
            .attr("id", id.as_str())
            .build();
        assert!(
            client.handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&ack)),
            "the retry waiter must claim the ack"
        );
        let result = tokio::time::timeout(Duration::from_secs(5), &mut retry)
            .await
            .expect("retry must settle")
            .unwrap();
        drop(retry);
        assert_eq!(result.send.message_id, id);
        assert_eq!(result.acknowledgement, ScheduledAcknowledgement::Accepted);
        let previous_result = tokio::time::timeout(Duration::from_secs(5), previous)
            .await
            .expect("previous send must finish")
            .expect("previous task must not panic");
        assert!(previous_result.is_ok());
        assert_eq!(
            scheduled_message_frame_count(&transport, id.as_str()).await,
            1,
            "the discarded queued job must never send"
        );
        assert!(!prepared.has_retry_wire_for_tests());
        assert!(matches!(
            prepared.publish().await,
            Err(crate::ScheduledError::AlreadyAttempted)
        ));
    }

    enum GatedRunningOutcome {
        Reject,
        Mismatch,
        FailWrite,
    }

    struct GatedRunningSummary {
        scheduled_frames: usize,
        has_wire: bool,
        already_attempted_after: bool,
        usync_seen: bool,
    }

    /// Gate the scheduled stanza inside the transport write, drop the
    /// publish there, then settle by outcome. The checks right after the
    /// drop run before any await.
    async fn gated_running_drop(outcome: GatedRunningOutcome) -> GatedRunningSummary {
        use crate::ScheduledAcknowledgement;
        use std::time::Duration;
        use wacore::iq::abprops::web::SCHEDULED_MESSAGES_SENDER_ENABLED;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        let expected_peer = peer.clone();
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let mut prepared = client
            .scheduled()
            .prepare(
                peer,
                wa::Message::text("dropped while writing"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();

        let gate = transport.hold_sends().await;
        let mut publish = Box::pin(prepared.publish());
        // sends_started increments inside transport.send, which the worker
        // only reaches after claiming the job, encrypting it, and calling
        // the observer sending hook.
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                biased;
                done = &mut publish => panic!("publish finished before the drop: {done:?}"),
                _ = crate::test_utils::poll_until("worker to reach the gated write", || {
                    transport.sends_started() == 1
                }) => {}
            }
        })
        .await
        .expect("worker must reach the gated write");
        assert_eq!(
            transport.sends_started(),
            1,
            "worker must reach the gated write"
        );
        assert_eq!(
            scheduled_message_frame_count(&transport, id.as_str()).await,
            0
        );

        drop(publish);
        assert!(
            !prepared.has_retry_wire_for_tests(),
            "a publish dropped after its write began must not restore its wire"
        );
        assert!(
            !ack_waiter_is_free(&client, id.as_str()),
            "the settler must keep the ack waiter after a mid-write drop"
        );

        match outcome {
            GatedRunningOutcome::FailWrite => {
                transport.fail_next_sends(1);
                drop(gate);
                crate::test_utils::poll_until("gated write to fail", || {
                    transport.failed_sends() == 1
                })
                .await;
                assert_eq!(
                    scheduled_message_frame_count(&transport, id.as_str()).await,
                    0
                );
                assert!(!prepared.has_retry_wire_for_tests());
                assert!(
                    !ack_waiter_is_free(&client, id.as_str()),
                    "an uncertain write keeps the waiter for the ack window"
                );
                GatedRunningSummary {
                    scheduled_frames: 0,
                    has_wire: false,
                    already_attempted_after: matches!(
                        prepared.publish().await,
                        Err(crate::ScheduledError::AlreadyAttempted)
                    ),
                    usync_seen: false,
                }
            }
            GatedRunningOutcome::Reject => {
                drop(gate);
                crate::test_utils::poll_until("scheduled frame to reach the transport", || {
                    transport.sent_count() >= 1
                })
                .await;
                assert_eq!(
                    scheduled_message_frame_count(&transport, id.as_str()).await,
                    1
                );
                assert!(matches!(
                    prepared.publish().await,
                    Err(crate::ScheduledError::AlreadyAttempted)
                ));

                let nack = NodeBuilder::new("ack")
                    .attr("class", "message")
                    .attr("id", id.as_str())
                    .attr("error", "420")
                    .build();
                assert!(
                    client.handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&nack)),
                    "the settler must claim the rejection after the drop"
                );
                crate::test_utils::poll_until("rejection to restore the wire", || {
                    prepared.has_retry_wire_for_tests()
                })
                .await;
                assert!(
                    ack_waiter_is_free(&client, id.as_str()),
                    "the settler must free the waiter after restoring the wire"
                );

                let capture = client.wait_for_sent_node(
                    crate::client::NodeFilter::tag("message").attr("id", id.as_str()),
                );
                let (result, ()) = tokio::join!(prepared.publish(), async {
                    let stanza = tokio::time::timeout(Duration::from_secs(3), capture)
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(
                        stanza.attrs().optional_string("id").as_deref(),
                        Some(id.as_str())
                    );
                    let ack = NodeBuilder::new("ack")
                        .attr("class", "message")
                        .attr("id", id.as_str())
                        .build();
                    assert!(
                        client.handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&ack))
                    );
                });
                assert_eq!(
                    result.unwrap().acknowledgement,
                    ScheduledAcknowledgement::Accepted
                );
                GatedRunningSummary {
                    scheduled_frames: scheduled_message_frame_count(&transport, id.as_str()).await,
                    has_wire: prepared.has_retry_wire_for_tests(),
                    already_attempted_after: matches!(
                        prepared.publish().await,
                        Err(crate::ScheduledError::AlreadyAttempted)
                    ),
                    usync_seen: false,
                }
            }
            GatedRunningOutcome::Mismatch => {
                drop(gate);
                crate::test_utils::poll_until("scheduled frame to reach the transport", || {
                    transport.sent_count() >= 1
                })
                .await;
                assert_eq!(
                    scheduled_message_frame_count(&transport, id.as_str()).await,
                    1
                );

                let frames_before_ack = transport.sent_count();
                let ack = NodeBuilder::new("ack")
                    .attr("class", "message")
                    .attr("id", id.as_str())
                    .attr("phash", "2:delta")
                    .build();
                assert!(
                    client.handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&ack)),
                    "the settler must claim the ack after the drop"
                );
                // The refresh request is the bounded barrier that the
                // settler ran mismatch handling to completion.
                crate::test_utils::poll_until("mismatch refresh to reach the transport", || {
                    transport.sent_count() >= 2
                })
                .await;
                let usync_seen =
                    wait_for_peer_device_query(&transport, frames_before_ack, &expected_peer).await;
                assert!(usync_seen, "settler must refresh devices on the mismatch");
                GatedRunningSummary {
                    scheduled_frames: scheduled_message_frame_count(&transport, id.as_str()).await,
                    has_wire: prepared.has_retry_wire_for_tests(),
                    already_attempted_after: matches!(
                        prepared.publish().await,
                        Err(crate::ScheduledError::AlreadyAttempted)
                    ),
                    usync_seen,
                }
            }
        }
    }

    #[tokio::test]
    async fn a_publish_dropped_while_its_write_runs_settles_the_rejection() {
        let summary = gated_running_drop(GatedRunningOutcome::Reject).await;
        assert_eq!(summary.scheduled_frames, 2);
        assert!(!summary.has_wire);
        assert!(summary.already_attempted_after);
    }

    #[tokio::test]
    async fn a_publish_dropped_while_its_write_runs_settles_a_phash_mismatch() {
        let summary = gated_running_drop(GatedRunningOutcome::Mismatch).await;
        assert_eq!(summary.scheduled_frames, 1);
        assert!(!summary.has_wire);
        assert!(summary.usync_seen);
        assert!(summary.already_attempted_after);
    }

    #[tokio::test]
    async fn a_publish_dropped_while_its_write_runs_keeps_the_waiter_on_write_failure() {
        let summary = gated_running_drop(GatedRunningOutcome::FailWrite).await;
        assert_eq!(summary.scheduled_frames, 0);
        assert!(!summary.has_wire);
        assert!(summary.already_attempted_after);
    }

    #[tokio::test]
    async fn prepared_schedule_reports_account_changed_after_logout() {
        let (client, _) = crate::test_utils::create_iq_test_client().await;
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        let mut prepared = client
            .scheduled()
            .prepare(
                peer,
                wa::Message::text("prepared before logout"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(None))
            .await;
        assert!(matches!(
            prepared.publish().await,
            Err(crate::ScheduledError::AccountChanged)
        ));
    }

    #[tokio::test]
    async fn prepared_schedule_retains_recovery_after_dropping_the_ack_wait() {
        use wacore::iq::abprops::web::SCHEDULED_MESSAGES_SENDER_ENABLED;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let mut prepared = client
            .scheduled()
            .prepare(
                peer,
                wa::Message::text("recoverable"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let key_id = prepared.reveal_key_id().to_owned();
        let index = transport.sent_count();
        let mut publish = Box::pin(prepared.publish());
        let wire = tokio::select! {
            _ = &mut publish => panic!("publish completed before receiving its ACK"),
            wire = tokio::time::timeout(std::time::Duration::from_secs(3), crate::test_utils::decode_sent_iq(&transport, index)) => wire.unwrap(),
        };
        assert_eq!(
            wire.get().attrs().optional_string("id").as_deref(),
            Some(id.as_str())
        );
        drop(publish);

        assert_eq!(prepared.message_ref().unwrap().id(), &id);
        assert_eq!(prepared.reveal_key_id(), key_id);
        let envelope = crate::ScheduledMessage::from_message(prepared.envelope()).unwrap();
        assert_eq!(
            envelope
                .open(prepared.reveal_key())
                .unwrap()
                .conversation
                .as_deref(),
            Some("recoverable")
        );
        assert!(matches!(
            prepared.publish().await,
            Err(crate::ScheduledError::AlreadyAttempted)
        ));
    }

    #[tokio::test]
    async fn scheduled_dm_text_retains_key_on_negative_ack() {
        use crate::{ScheduledAcknowledgement, ScheduledMessage};
        use wacore::iq::abprops::web::SCHEDULED_MESSAGES_SENDER_ENABLED;

        let (client, _) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let mut prepared = client
            .scheduled()
            .prepare(
                peer,
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let capture =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").with_child("meta"));
        let (result, stanza) = tokio::join!(prepared.publish(), async {
            let stanza = tokio::time::timeout(std::time::Duration::from_secs(3), capture)
                .await
                .unwrap()
                .unwrap();
            let id = stanza.attrs().optional_string("id").unwrap();
            let ack = NodeBuilder::new("ack")
                .attr("class", "message")
                .attr("id", id.as_ref())
                .attr("error", "419")
                .build();
            assert!(client.handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&ack)));
            stanza
        },);
        let result = result.unwrap();
        assert_eq!(
            result.acknowledgement,
            ScheduledAcknowledgement::Rejected { code: "419".into() }
        );
        assert_eq!(
            stanza.attrs().optional_string("type").as_deref(),
            Some("text")
        );
        let envelope = ScheduledMessage::from_message(&result.send.message).unwrap();
        let id = envelope.reveal_key_id().as_bytes();
        assert_eq!(id.len(), 36);
        assert_eq!(id[14], b'4');
        assert!(matches!(id[19], b'8' | b'9' | b'a' | b'b'));
        assert_eq!(
            envelope
                .open(prepared.reveal_key())
                .unwrap()
                .conversation
                .as_deref(),
            Some("later")
        );
    }

    #[tokio::test]
    async fn scheduled_photo_retry_preserves_media_and_partial_write_keeps_key() {
        use crate::{ScheduledAcknowledgement, ScheduledMessage};
        use wacore::iq::abprops::web;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [
                    (web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into()),
                    (
                        web::SCHEDULED_MESSAGES_PHOTO_VIDEO_SENDER_ENABLED.code,
                        "true".into(),
                    ),
                ]
                .into_iter(),
            )
            .await;
        let mut photo = wa::Message::default();
        photo.image_message.get_or_insert_default().caption = Some("future photo".into());
        let capture =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").with_child("meta"));
        let scheduled = client.scheduled();
        let send_at = client.runtime.wall_time_secs_u64() + 7200;
        let mut prepared = scheduled.prepare(peer.clone(), photo, send_at).unwrap();
        let (result, ()) = tokio::join!(prepared.publish(), async {
            let stanza = tokio::time::timeout(std::time::Duration::from_secs(3), capture)
                .await
                .unwrap()
                .unwrap();
            let id = stanza.attrs().optional_string("id").unwrap();
            let ack = NodeBuilder::new("ack")
                .attr("class", "message")
                .attr("id", id.as_ref())
                .build();
            assert!(client.handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&ack)));
        });
        let result = result.unwrap();
        assert_eq!(result.acknowledgement, ScheduledAcknowledgement::Accepted);
        let id = &result.send.message_id;
        let cached = client
            .recent_message_bytes(&peer, id.as_str())
            .await
            .unwrap();
        let capture = client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id.as_str()));
        client
            .retransmit_message(crate::MessageRetransmission::new(
                peer.clone(),
                peer.clone(),
                (*result.send.message).clone(),
                id.clone(),
                1,
            ))
            .await
            .unwrap();
        let public_resend = tokio::time::timeout(std::time::Duration::from_secs(3), capture)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            client
                .recent_message_bytes(&peer, id.as_str())
                .await
                .unwrap(),
            cached
        );
        let receipt_resend = capture_message_retry(&client, &peer, &peer, id.as_str()).await;
        for resend in [public_resend, receipt_resend] {
            assert_eq!(
                resend.attrs().optional_string("type").as_deref(),
                Some("media")
            );
            let enc = resend.get_optional_child("enc").unwrap();
            assert_eq!(
                enc.attrs().optional_string("mediatype").as_deref(),
                Some("image")
            );
        }

        transport.fail_next_sends(1);
        let mut prepared = scheduled
            .prepare(peer, wa::Message::text("ambiguous"), send_at)
            .unwrap();
        let result = prepared.publish().await.unwrap();
        assert_eq!(
            result.acknowledgement,
            ScheduledAcknowledgement::Indeterminate
        );
        assert_eq!(transport.failed_sends(), 1);
        let envelope = ScheduledMessage::from_message(&result.send.message).unwrap();
        assert_eq!(envelope.reveal_key_id(), prepared.reveal_key_id());
        assert_eq!(
            envelope
                .open(prepared.reveal_key())
                .unwrap()
                .conversation
                .as_deref(),
            Some("ambiguous")
        );
        assert_eq!(result.message_ref().unwrap().id(), &result.send.message_id);
    }

    #[tokio::test]
    async fn scheduled_group_video_and_unschedule_use_web_stanzas() {
        use crate::{ScheduledAcknowledgement, ScheduledMessage};
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let fixture = GroupSendFixture::new_lid(2).await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = &fixture.client;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [
                    (web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into()),
                    (
                        web::SCHEDULED_MESSAGES_PHOTO_VIDEO_SENDER_ENABLED.code,
                        "true".into(),
                    ),
                    (
                        web::SCHEDULED_MESSAGES_WINDOW_DURATION_MIN_SECONDS.code,
                        "5".into(),
                    ),
                    (
                        web::SCHEDULED_MESSAGES_WINDOW_DURATION_MAX_SECONDS.code,
                        "20".into(),
                    ),
                ]
                .into_iter(),
            )
            .await;
        let mut message = wa::Message::default();
        message.video_message.get_or_insert_default().caption = Some("future video".into());
        let scheduled_at = client.runtime.wall_time_secs_u64() + 10;
        let scheduled = client.scheduled();
        let mut prepared = scheduled
            .prepare(fixture.group.clone(), message, scheduled_at)
            .unwrap();
        let capture =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").with_child("meta"));
        let (result, stanza) = tokio::join!(prepared.publish(), async {
            let stanza = tokio::time::timeout(Duration::from_secs(3), capture)
                .await
                .unwrap()
                .unwrap();
            let id = stanza.attrs().optional_string("id").unwrap();
            let phash = stanza.attrs().optional_string("phash");
            assert!(fixture.deliver_ack(&id, phash.as_deref()).await);
            stanza
        },);
        let result = result.unwrap();
        assert_eq!(result.acknowledgement, ScheduledAcknowledgement::Accepted);
        assert_eq!(
            stanza.attrs().optional_string("type").as_deref(),
            Some("media")
        );
        let enc = stanza.get_optional_child("enc").unwrap();
        assert_eq!(
            enc.attrs().optional_string("mediatype").as_deref(),
            Some("video")
        );
        assert_eq!(
            enc.attrs().optional_string("decrypt-fail").as_deref(),
            Some("hide")
        );
        assert!(stanza.get_optional_child("reporting").is_some());
        let meta = stanza.get_optional_child("meta").unwrap();
        assert_eq!(meta.attrs().optional_u64("st"), Some(scheduled_at));
        let node = meta.get_optional_child("key").unwrap();
        let envelope = ScheduledMessage::from_message(&result.send.message).unwrap();
        let key_id = envelope.reveal_key_id();
        assert_eq!(
            node.attrs().optional_string("rkid").as_deref(),
            Some(key_id)
        );
        let key = prepared.reveal_key();
        let NodeContent::Bytes(wire_key) = node.content.as_ref().unwrap() else {
            panic!("reveal key must be binary");
        };
        assert_eq!(&wire_key[..], key.as_bytes());
        assert_eq!(
            envelope
                .open(key)
                .unwrap()
                .video_message
                .as_option()
                .unwrap()
                .caption
                .as_deref(),
            Some("future video")
        );

        let backend = client.persistence_manager.backend();
        backend
            .delete_expired_sent_messages(i64::try_from(scheduled_at).unwrap())
            .await
            .unwrap();

        let resent = capture_message_retry(
            client,
            &fixture.group,
            &fixture.member,
            result.send.message_id.as_str(),
        )
        .await;
        assert_eq!(
            resent.attrs().optional_string("type").as_deref(),
            Some("media")
        );
        let enc = resent.get_optional_child("enc").unwrap();
        assert_eq!(
            enc.attrs().optional_string("mediatype").as_deref(),
            Some("video")
        );
        assert!(resent.get_optional_child("meta").is_none());

        let original = result.message_ref().unwrap();
        let capture =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("edit", "7"));
        let (cancelled, stanza) = tokio::join!(scheduled.unschedule(&original, key_id), async {
            let stanza = tokio::time::timeout(Duration::from_secs(3), capture)
                .await
                .unwrap()
                .unwrap();
            let id = stanza.attrs().optional_string("id").unwrap();
            let phash = stanza.attrs().optional_string("phash");
            assert!(fixture.deliver_ack(&id, phash.as_deref()).await);
            stanza
        },);
        let cancelled = cancelled.unwrap();
        assert_eq!(
            cancelled.acknowledgement,
            ScheduledAcknowledgement::Accepted
        );
        assert_ne!(cancelled.send.message_id, result.send.message_id);
        let protocol = cancelled.send.message.protocol_message.as_option().unwrap();
        assert_eq!(
            protocol.r#type,
            Some(wa::message::protocol_message::Type::MESSAGE_UNSCHEDULE)
        );
        let target = protocol.key.as_option().unwrap();
        assert_eq!(target.id.as_deref(), Some(original.id().as_str()));
        assert_eq!(target.from_me, Some(true));
        assert_eq!(
            target.participant.as_deref(),
            Some(fixture.own_sending.to_non_ad_string().as_str())
        );
        let meta = stanza.get_optional_child("meta").unwrap();
        assert!(meta.attrs().optional_u64("st").is_none());
        let key_node = meta.get_optional_child("key").unwrap();
        assert_eq!(
            key_node.attrs().optional_string("rkid").as_deref(),
            Some(key_id)
        );
        assert!(key_node.content.is_none());

        let resent = capture_message_retry(
            client,
            &fixture.group,
            &fixture.member,
            cancelled.send.message_id.as_str(),
        )
        .await;
        assert_eq!(resent.attrs().optional_string("edit").as_deref(), Some("7"));
    }

    #[derive(Clone, Copy)]
    enum UnscheduleAck {
        Accepted,
        Rejected420,
        Indeterminate,
    }

    async fn unschedule_once(
        client: &Arc<Client>,
        target: &crate::MessageRef<'_>,
        reveal_key_id: &str,
        ack: UnscheduleAck,
    ) -> (crate::UnscheduledSendResult, String) {
        let capture =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("edit", "7"));
        let scheduled = client.scheduled();
        let (outcome, stanza) = tokio::join!(scheduled.unschedule(target, reveal_key_id), async {
            let stanza = tokio::time::timeout(std::time::Duration::from_secs(3), capture)
                .await
                .unwrap()
                .unwrap();
            let id = stanza.attrs().optional_string("id").unwrap().into_owned();
            deliver_unschedule_ack(client, &id, ack);
            stanza
        });
        (
            outcome.unwrap(),
            stanza.attrs().optional_string("id").unwrap().into_owned(),
        )
    }

    async fn unschedule_cancel_frame_ids(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    ) -> Vec<String> {
        let mut ids = Vec::new();
        for index in 0..transport.sent_count() {
            let node = crate::test_utils::decode_sent_iq(transport, index).await;
            if node.get().tag.as_ref() == "message"
                && node.get().attrs().optional_string("edit").as_deref() == Some("7")
            {
                ids.push(
                    node.get()
                        .attrs()
                        .optional_string("id")
                        .unwrap()
                        .into_owned(),
                );
            }
        }
        ids
    }

    async fn unschedule_cancel_frames(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    ) -> usize {
        unschedule_cancel_frame_ids(transport).await.len()
    }

    fn unschedule_target(peer: &Jid) -> crate::MessageRef<'_> {
        crate::MessageRef::new(
            peer,
            crate::MessageId::new("SCHEDULED-ORIGINAL").unwrap(),
            None,
            true,
        )
        .unwrap()
    }

    fn deliver_unschedule_ack(client: &Arc<Client>, stanza_id: &str, ack: UnscheduleAck) {
        let ack_node = match ack {
            UnscheduleAck::Accepted => NodeBuilder::new("ack")
                .attr("class", "message")
                .attr("id", stanza_id)
                .build(),
            UnscheduleAck::Rejected420 => NodeBuilder::new("ack")
                .attr("class", "message")
                .attr("id", stanza_id)
                .attr("error", "420")
                .build(),
            UnscheduleAck::Indeterminate => NodeBuilder::new("ack")
                .attr("class", "iq")
                .attr("id", stanza_id)
                .build(),
        };
        assert!(client.handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&ack_node)));
    }

    async fn repeat_unschedule(
        client: &Arc<Client>,
        target: &crate::MessageRef<'_>,
        reveal_key_id: &str,
    ) -> crate::UnscheduledSendResult {
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            client.scheduled().unschedule(target, reveal_key_id),
        )
        .await
        .expect("a repeat unschedule must not wait on a new stanza")
        .unwrap()
    }

    /// Drive one unschedule call until its fresh device-resolution IQ
    /// reaches the transport, then drop it pending. A cache replay would
    /// settle with no new frame and fails the drive. The frame at the
    /// index the transport held before this call must be that IQ, naming
    /// `expected_user` as the device query subject. Any early settlement
    /// fails.
    async fn unschedule_attempts_fresh_send(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        target: &crate::MessageRef<'_>,
        reveal_key_id: &str,
        expected_user: &Jid,
    ) {
        let frames_before = transport.sent_count();
        let capture = client.wait_for_sent_node(crate::client::NodeFilter::tag("iq"));
        let scheduled = client.scheduled();
        let mut future: UnscheduleFuture<'_> =
            Box::pin(scheduled.unschedule(target, reveal_key_id));
        enum FreshSend {
            Frame(Result<Arc<Node>, futures::channel::oneshot::Canceled>),
            Settled,
        }
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::select! {
                biased;
                node = capture => FreshSend::Frame(node),
                _result = future.as_mut() => FreshSend::Settled,
            }
        })
        .await;
        let captured = match outcome {
            Err(_) => panic!("fresh send under a different account never reached the transport"),
            Ok(FreshSend::Settled) => {
                panic!("unschedule settled before its device-resolution IQ")
            }
            Ok(FreshSend::Frame(Err(_))) => {
                panic!("sent-node waiter closed before the device-resolution IQ")
            }
            Ok(FreshSend::Frame(Ok(node))) => node,
        };
        let at_index = crate::test_utils::decode_sent_iq(transport, frames_before).await;
        let node = at_index.get();
        assert_eq!(node.tag.as_ref(), "iq");
        assert_eq!(
            node.attrs().optional_string("xmlns").as_deref(),
            Some("usync")
        );
        assert_eq!(node.attrs().optional_string("type").as_deref(), Some("get"));
        assert_eq!(
            node.attrs().optional_string("id"),
            captured.attrs().optional_string("id")
        );
        let user = node
            .get_optional_child("usync")
            .and_then(|usync| usync.get_optional_child("list"))
            .and_then(|list| list.get_optional_child("user"));
        assert_eq!(
            user.and_then(|user| user.attrs().optional_jid("jid"))
                .as_ref(),
            Some(expected_user)
        );
    }

    /// Drive an unschedule call carrying an explicit different author
    /// until its fresh group-info IQ reaches the transport, then drop it
    /// pending. The send cannot complete in this harness because the IQ
    /// answer never arrives. The positive barrier is the point: a replay
    /// of the recorded result would settle with no new frame.
    async fn unschedule_attempts_other_author_send(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        group: &Jid,
        target: &crate::MessageRef<'_>,
        reveal_key_id: &str,
    ) {
        let frames_before = transport.sent_count();
        let capture = client.wait_for_sent_node(crate::client::NodeFilter::tag("iq"));
        let scheduled = client.scheduled();
        let mut future: UnscheduleFuture<'_> =
            Box::pin(scheduled.unschedule(target, reveal_key_id));
        enum FreshSend {
            Frame(Result<Arc<Node>, futures::channel::oneshot::Canceled>),
            Settled,
        }
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::select! {
                biased;
                node = capture => FreshSend::Frame(node),
                _result = future.as_mut() => FreshSend::Settled,
            }
        })
        .await;
        let captured = match outcome {
            Err(_) => panic!("other-author send never reached the transport"),
            Ok(FreshSend::Settled) => {
                panic!("other-author unschedule settled before its group-info IQ")
            }
            Ok(FreshSend::Frame(Err(_))) => {
                panic!("sent-node waiter closed before the group-info IQ")
            }
            Ok(FreshSend::Frame(Ok(node))) => node,
        };
        let at_index = crate::test_utils::decode_sent_iq(transport, frames_before).await;
        let node = at_index.get();
        assert_eq!(node.tag.as_ref(), "iq");
        assert_eq!(
            node.attrs().optional_string("xmlns").as_deref(),
            Some("w:g2")
        );
        assert_eq!(
            node.attrs().optional_string("id"),
            captured.attrs().optional_string("id")
        );
        assert_eq!(node.attrs().optional_jid("to").as_ref(), Some(group));
    }

    type UnscheduleFuture<'a> = std::pin::Pin<
        Box<
            dyn Future<Output = Result<crate::UnscheduledSendResult, crate::ScheduledError>>
                + Send
                + 'a,
        >,
    >;

    /// Drive one unschedule call until its cancel stanza reaches the
    /// transport, then return that stanza id. The new cancel must be the
    /// next indexed cancel frame after the ones already on the wire. Any
    /// early settlement fails.
    async fn drive_until_cancel_frame(
        future: &mut UnscheduleFuture<'_>,
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    ) -> String {
        let frames_before = unschedule_cancel_frame_ids(transport).await.len();
        let capture =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("edit", "7"));
        enum Drove {
            Frame(Result<Arc<Node>, futures::channel::oneshot::Canceled>),
            Settled,
        }
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::select! {
                biased;
                node = capture => Drove::Frame(node),
                _result = future.as_mut() => Drove::Settled,
            }
        })
        .await;
        let captured = match outcome {
            Err(_) => panic!("cancel frame was never written"),
            Ok(Drove::Settled) => panic!("unschedule settled before its cancel frame"),
            Ok(Drove::Frame(Err(_))) => panic!("sent-node waiter closed before the cancel frame"),
            Ok(Drove::Frame(Ok(node))) => node,
        };
        let stanza_id = captured.attrs().optional_string("id").unwrap().into_owned();
        let ids = unschedule_cancel_frame_ids(transport).await;
        assert_eq!(ids.len(), frames_before + 1);
        assert_eq!(ids[frames_before], stanza_id);
        stanza_id
    }

    #[tokio::test]
    async fn repeat_unschedule_after_accepted_returns_first_result_without_sending() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        let target = unschedule_target(&peer);

        let (first, first_id) =
            unschedule_once(&client, &target, "test-key", UnscheduleAck::Accepted).await;
        assert_eq!(
            first.acknowledgement,
            crate::ScheduledAcknowledgement::Accepted
        );

        let second = repeat_unschedule(&client, &target, "test-key").await;
        assert_eq!(
            second.acknowledgement,
            crate::ScheduledAcknowledgement::Accepted
        );
        assert_eq!(second.send.message_id, first.send.message_id);
        assert_eq!(second.send.message_id.as_str(), first_id.as_str());
        assert_eq!(second.send.to, first.send.to);
        assert!(Arc::ptr_eq(&second.send.message, &first.send.message));
        assert_eq!(unschedule_cancel_frames(&transport).await, 1);

        let report = client.memory_report().await;
        assert_eq!(report.scheduled_cancel_records, 1);
        assert!(
            report
                .unbounded_counts()
                .iter()
                .all(|(name, _)| *name != "scheduled_cancel_records")
        );
    }

    #[tokio::test]
    async fn unschedule_retry_after_rejected_sends_again() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        let target = unschedule_target(&peer);

        let (first, _) =
            unschedule_once(&client, &target, "test-key", UnscheduleAck::Rejected420).await;
        assert_eq!(
            first.acknowledgement,
            crate::ScheduledAcknowledgement::Rejected {
                code: "420".to_string()
            }
        );

        let (second, second_id) =
            unschedule_once(&client, &target, "test-key", UnscheduleAck::Accepted).await;
        assert_eq!(
            second.acknowledgement,
            crate::ScheduledAcknowledgement::Accepted
        );
        assert_ne!(second.send.message_id, first.send.message_id);
        assert_eq!(second.send.message_id.as_str(), second_id.as_str());
        assert_eq!(unschedule_cancel_frames(&transport).await, 2);
    }

    #[tokio::test]
    async fn unschedule_retry_after_indeterminate_sends_again() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        let target = unschedule_target(&peer);

        let (first, _) =
            unschedule_once(&client, &target, "test-key", UnscheduleAck::Indeterminate).await;
        assert_eq!(
            first.acknowledgement,
            crate::ScheduledAcknowledgement::Indeterminate
        );

        let (second, _) =
            unschedule_once(&client, &target, "test-key", UnscheduleAck::Accepted).await;
        assert_eq!(
            second.acknowledgement,
            crate::ScheduledAcknowledgement::Accepted
        );
        assert_ne!(second.send.message_id, first.send.message_id);
        assert_eq!(unschedule_cancel_frames(&transport).await, 2);
    }

    #[tokio::test]
    async fn unschedule_with_a_different_reveal_key_id_sends_again() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        let target = unschedule_target(&peer);

        let (first, _) =
            unschedule_once(&client, &target, "test-key", UnscheduleAck::Accepted).await;
        let (second, _) =
            unschedule_once(&client, &target, "other-key", UnscheduleAck::Accepted).await;
        assert_eq!(
            second.acknowledgement,
            crate::ScheduledAcknowledgement::Accepted
        );
        assert_ne!(second.send.message_id, first.send.message_id);
        assert_eq!(unschedule_cancel_frames(&transport).await, 2);
    }

    async fn set_client_account(client: &Arc<Client>, pair: Option<(Jid, Jid)>) {
        let (pn, lid) = pair.map_or((None, None), |(pn, lid)| (Some(pn), Some(lid)));
        for command in [DeviceCommand::SetId(pn), DeviceCommand::SetLid(lid)] {
            client.persistence_manager.process_command(command).await;
        }
    }

    #[tokio::test]
    async fn unschedule_repeat_after_accept_stays_bound_to_its_account() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        let target = unschedule_target(&peer);
        let account_a = client.require_pn().unwrap();
        let account_a_lid = client
            .persistence_manager
            .get_device_snapshot()
            .lid
            .clone()
            .unwrap();
        let account_b = Jid::pn(format!("{}9", account_a.user));
        let account_b_lid = Jid::lid("222222222229");
        assert!(!account_b.is_same_user_as(&account_a));

        let (first, _) =
            unschedule_once(&client, &target, "test-key", UnscheduleAck::Accepted).await;

        set_client_account(&client, None).await;
        let outcome = client.scheduled().unschedule(&target, "test-key").await;
        assert!(
            matches!(
                outcome,
                Err(crate::ScheduledError::Send(SendError::NotLoggedIn))
            ),
            "a repeat with no signed-in account must keep the not-logged-in error, got {outcome:?}"
        );
        assert_eq!(unschedule_cancel_frames(&transport).await, 1);

        // A full send under account_b cannot complete in this harness,
        // because the seeded own identity belongs to account_a and device
        // resolution waits on the mock transport after its first request
        // frame. The barrier observes that fresh frame, which a cache
        // replay under account_a could never produce.
        set_client_account(&client, Some((account_b.clone(), account_b_lid))).await;
        unschedule_attempts_fresh_send(&client, &transport, &target, "test-key", &account_b).await;

        set_client_account(&client, Some((account_a, account_a_lid))).await;
        let frames_before = unschedule_cancel_frames(&transport).await;
        assert_eq!(
            repeat_unschedule(&client, &target, "test-key")
                .await
                .send
                .message_id,
            first.send.message_id
        );
        assert_eq!(unschedule_cancel_frames(&transport).await, frames_before);
    }

    #[tokio::test]
    async fn unschedule_accepted_mid_flight_account_change_is_not_recorded() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        let target = unschedule_target(&peer);
        let account_a = client.require_pn().unwrap();
        let account_a_lid = client
            .persistence_manager
            .get_device_snapshot()
            .lid
            .clone()
            .unwrap();
        let account_b = Jid::pn(format!("{}9", account_a.user));
        let account_b_lid = Jid::lid("222222222229");

        let scheduled = client.scheduled();
        let mut in_flight: UnscheduleFuture<'_> =
            Box::pin(scheduled.unschedule(&target, "test-key"));
        let stanza_id = drive_until_cancel_frame(&mut in_flight, &client, &transport).await;
        set_client_account(&client, Some((account_b.clone(), account_b_lid))).await;
        deliver_unschedule_ack(&client, &stanza_id, UnscheduleAck::Accepted);
        let settled = in_flight.await.unwrap();
        assert_eq!(
            settled.acknowledgement,
            crate::ScheduledAcknowledgement::Accepted
        );

        // Still under account_b. The barrier observes the fresh request
        // frame described in the bound test above. The mid-flight result
        // must not come back as a recorded replay under account_b either.
        unschedule_attempts_fresh_send(&client, &transport, &target, "test-key", &account_b).await;

        set_client_account(&client, Some((account_a, account_a_lid))).await;
        let frames_before = unschedule_cancel_frames(&transport).await;
        let (under_a, _) =
            unschedule_once(&client, &target, "test-key", UnscheduleAck::Accepted).await;
        assert_ne!(under_a.send.message_id, settled.send.message_id);
        assert_eq!(
            unschedule_cancel_frames(&transport).await,
            frames_before + 1
        );
    }

    #[tokio::test]
    async fn concurrent_unschedules_remember_the_first_completed_result() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        let target = unschedule_target(&peer);
        let scheduled = client.scheduled();

        let mut first_started: UnscheduleFuture<'_> =
            Box::pin(scheduled.unschedule(&target, "test-key"));
        let first_id = drive_until_cancel_frame(&mut first_started, &client, &transport).await;
        let mut second_started: UnscheduleFuture<'_> =
            Box::pin(scheduled.unschedule(&target, "test-key"));
        let second_id = drive_until_cancel_frame(&mut second_started, &client, &transport).await;
        assert_ne!(first_id, second_id);

        deliver_unschedule_ack(&client, &second_id, UnscheduleAck::Accepted);
        let second = second_started.await.unwrap();
        deliver_unschedule_ack(&client, &first_id, UnscheduleAck::Accepted);
        let first = first_started.await.unwrap();
        assert_eq!(
            second.acknowledgement,
            crate::ScheduledAcknowledgement::Accepted
        );
        assert_eq!(
            first.acknowledgement,
            crate::ScheduledAcknowledgement::Accepted
        );

        let repeat = repeat_unschedule(&client, &target, "test-key").await;
        assert_eq!(repeat.send.message_id, second.send.message_id);
        assert_eq!(unschedule_cancel_frames(&transport).await, 2);
    }

    async fn publish_group_schedule(
        fixture: &GroupSendFixture,
    ) -> (
        crate::PreparedScheduledMessage<'_>,
        crate::ScheduledSendResult,
    ) {
        use wacore::iq::abprops::web;

        let client = &fixture.client;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [
                    (web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into()),
                    (
                        web::SCHEDULED_MESSAGES_WINDOW_DURATION_MIN_SECONDS.code,
                        "5".into(),
                    ),
                    (
                        web::SCHEDULED_MESSAGES_WINDOW_DURATION_MAX_SECONDS.code,
                        "20".into(),
                    ),
                ]
                .into_iter(),
            )
            .await;
        let scheduled_at = client.runtime.wall_time_secs_u64() + 10;
        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                scheduled_at,
            )
            .unwrap();
        let capture =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").with_child("meta"));
        let (result, _) = tokio::join!(prepared.publish(), async {
            let stanza = tokio::time::timeout(std::time::Duration::from_secs(3), capture)
                .await
                .unwrap()
                .unwrap();
            let id = stanza.attrs().optional_string("id").unwrap();
            assert!(fixture.deliver_ack(&id, None).await);
            stanza
        });
        let result = result.unwrap();
        assert_eq!(
            result.acknowledgement,
            crate::ScheduledAcknowledgement::Accepted
        );
        (prepared, result)
    }

    async fn group_unschedule_once(
        fixture: &GroupSendFixture,
        target: &crate::MessageRef<'_>,
        reveal_key_id: &str,
    ) -> crate::UnscheduledSendResult {
        let capture = fixture
            .client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("edit", "7"));
        let scheduled = fixture.client.scheduled();
        let (outcome, _) = tokio::join!(scheduled.unschedule(target, reveal_key_id), async {
            let stanza = tokio::time::timeout(std::time::Duration::from_secs(3), capture)
                .await
                .unwrap()
                .unwrap();
            let id = stanza.attrs().optional_string("id").unwrap();
            assert!(fixture.deliver_ack(&id, None).await);
            stanza
        });
        let result = outcome.unwrap();
        assert_eq!(
            result.acknowledgement,
            crate::ScheduledAcknowledgement::Accepted
        );
        result
    }

    #[tokio::test]
    async fn group_unschedule_replays_from_prepared_ref_to_result_ref_in_lid_group() {
        let fixture = GroupSendFixture::new_lid(2).await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let (prepared, published) = publish_group_schedule(&fixture).await;
        let reveal_key_id = prepared.reveal_key_id().to_string();

        let prepared_ref = prepared.message_ref().unwrap();
        assert!(prepared_ref.sender().is_none());
        let first = group_unschedule_once(&fixture, &prepared_ref, &reveal_key_id).await;
        assert_eq!(unschedule_cancel_frames(&fixture.transport).await, 1);

        fixture
            .client
            .get_group_cache()
            .invalidate(&fixture.group)
            .await;
        let result_ref = published.message_ref().unwrap();
        assert_eq!(result_ref.sender(), Some(&fixture.own_sending));
        let repeat = repeat_unschedule(&fixture.client, &result_ref, &reveal_key_id).await;
        assert_eq!(repeat.send.message_id, first.send.message_id);
        assert_eq!(unschedule_cancel_frames(&fixture.transport).await, 1);
    }

    #[tokio::test]
    async fn group_unschedule_replays_from_result_ref_to_prepared_ref_in_pn_group() {
        let fixture = GroupSendFixture::new().await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let (prepared, published) = publish_group_schedule(&fixture).await;
        let reveal_key_id = prepared.reveal_key_id().to_string();

        let result_ref = published.message_ref().unwrap();
        assert_eq!(result_ref.sender(), Some(&fixture.own_sending));
        let first = group_unschedule_once(&fixture, &result_ref, &reveal_key_id).await;
        assert_eq!(unschedule_cancel_frames(&fixture.transport).await, 1);

        fixture
            .client
            .get_group_cache()
            .invalidate(&fixture.group)
            .await;
        let prepared_ref = prepared.message_ref().unwrap();
        assert!(prepared_ref.sender().is_none());
        let repeat = repeat_unschedule(&fixture.client, &prepared_ref, &reveal_key_id).await;
        assert_eq!(repeat.send.message_id, first.send.message_id);
        assert_eq!(unschedule_cancel_frames(&fixture.transport).await, 1);

        let other_ref = crate::MessageRef::new(
            &fixture.group,
            prepared_ref.id().clone(),
            Some(&fixture.member),
            true,
        )
        .unwrap();
        unschedule_attempts_other_author_send(
            &fixture.client,
            &fixture.transport,
            &fixture.group,
            &other_ref,
            &reveal_key_id,
        )
        .await;
        assert_eq!(unschedule_cancel_frames(&fixture.transport).await, 1);

        // Crossed digits are a different author, not own spellings. A LID
        // carrying the account PN digits and a PN carrying the own LID
        // digits must each miss the record and reach the transport.
        let crossed_lid = Jid::from_str(&format!(
            "{}@lid",
            fixture.client.require_pn().unwrap().user
        ))
        .unwrap();
        let crossed_lid_ref = crate::MessageRef::new(
            &fixture.group,
            prepared_ref.id().clone(),
            Some(&crossed_lid),
            true,
        )
        .unwrap();
        unschedule_attempts_other_author_send(
            &fixture.client,
            &fixture.transport,
            &fixture.group,
            &crossed_lid_ref,
            &reveal_key_id,
        )
        .await;

        let crossed_pn = Jid::from_str(&format!(
            "{}@s.whatsapp.net",
            fixture.client.lid().unwrap().user
        ))
        .unwrap();
        let crossed_pn_ref = crate::MessageRef::new(
            &fixture.group,
            prepared_ref.id().clone(),
            Some(&crossed_pn),
            true,
        )
        .unwrap();
        unschedule_attempts_other_author_send(
            &fixture.client,
            &fixture.transport,
            &fixture.group,
            &crossed_pn_ref,
            &reveal_key_id,
        )
        .await;
        assert_eq!(unschedule_cancel_frames(&fixture.transport).await, 1);
    }

    #[tokio::test]
    async fn dm_unschedule_replays_across_sender_spellings() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        let target = unschedule_target(&peer);

        let (first, _) =
            unschedule_once(&client, &target, "test-key", UnscheduleAck::Accepted).await;

        let peer_sender_target = crate::MessageRef::new(
            &peer,
            crate::MessageId::new("SCHEDULED-ORIGINAL").unwrap(),
            Some(&peer),
            true,
        )
        .unwrap();
        let repeat = repeat_unschedule(&client, &peer_sender_target, "test-key").await;
        assert_eq!(repeat.send.message_id, first.send.message_id);
        assert_eq!(unschedule_cancel_frames(&transport).await, 1);
    }

    #[tokio::test]
    async fn queued_distribution_rechecks_a_peer_removal_before_preparing_the_stanza() {
        let fixture = GroupSendFixture::new().await;
        let group = &fixture.group;
        let client = &fixture.client;
        let peer = crate::test_utils::create_test_client_with_backend(
            client.persistence_manager.backend(),
        )
        .await;
        let warm = client.get_group_cache().get(group).await.unwrap();
        let retained = warm.participants[1].to_string();
        client
            .persistence_manager
            .set_sender_key_status(&group.to_string(), &[(&retained, true)])
            .await
            .unwrap();
        peer.get_group_cache().insert(group.clone(), warm).await;
        let held = client.group_distribution_lock(group).await;
        let lock = client.group_distribution_locks.get(group).await.unwrap();
        let baseline = Arc::strong_count(&lock);
        let send = client.send_message(group.clone(), wa::Message::text("queued"));
        tokio::pin!(send);
        tokio::select! {
            result = &mut send => panic!("send finished before the lock was released: {result:?}"),
            _ = wait_for_lock_waiter(&lock, baseline) => {}
        }
        {
            let guard = peer.lock_group_membership_change(group, None, true).await;
            let mut loaded = guard.current_or_persisted().await.unwrap().unwrap();
            loaded
                .info_mut()
                .remove_participants(&[fixture.member.user.as_str()]);
            guard.publish_patch_scoped(loaded, None).await.unwrap();
        }
        drop(held);
        let error = send.await.unwrap_err();
        assert!(
            matches!(error, SendError::Preparation(ref source) if matches!(
                source.as_ref(), SendInternalError::GroupMembershipChanged
            )),
            "{error:?}"
        );
        assert_eq!(fixture.transport.sent_count(), 0);
        assert_eq!(
            client
                .persistence_manager
                .get_sender_key_devices(&group.to_string())
                .await
                .unwrap(),
            vec![(retained, true)]
        );
    }

    #[tokio::test]
    async fn group_send_after_peer_remove_timeout_excludes_the_departed_device() {
        check_distribution_after_timeout(false).await;
    }

    #[tokio::test]
    async fn group_send_uses_the_full_reply_when_storage_cannot_retain_it() {
        check_distribution_after_timeout(true).await;
    }

    async fn check_distribution_after_timeout(fail_write: bool) {
        use crate::test_utils::{
            answer_iq, create_iq_test_client_with_backend, routing_full_result,
        };
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let failing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        probe.fail_before_method = Some(("put_group_metadata", failing.clone()));
        let (_release, gate) = async_channel::bounded(1);
        let (entered, seen) = async_channel::bounded(1);
        probe.gate_method = "get_group_metadata";
        probe.gate_once = true;
        probe.gate = Some(gate);
        probe.entered = Some(entered);
        let backend = Arc::new(probe);
        let fixture = GroupSendFixture::with_probe_backend(backend.clone()).await;
        let group = &fixture.group;
        let warm = fixture.client.get_group_cache().get(group).await.unwrap();
        let remaining = warm.participants[1].clone();
        fixture
            .client
            .lock_group_metadata(group)
            .await
            .publish_scoped(warm, None)
            .await
            .unwrap();
        let (peer, transport) = create_iq_test_client_with_backend(backend).await;
        let removal = NodeBuilder::new("notification")
            .attr("type", "w:gp2")
            .attr("from", group)
            .attr("id", "peer-removal")
            .children([NodeBuilder::new("remove")
                .children([NodeBuilder::new("participant")
                    .attr("jid", &fixture.member)
                    .build()])
                .build()])
            .build();
        tokio::time::pause();
        peer.process_node(crate::test_utils::node_to_owned_ref(&removal))
            .await;
        tokio::time::resume();
        seen.try_recv().expect("the cold reader reached storage");
        assert!(transport.sent().is_empty());
        failing.store(fail_write, std::sync::atomic::Ordering::Release);
        let ((), stanza) = tokio::join!(fixture.send_text("after removal"), async {
            let first = fixture.stanza(0).await;
            if first.get().tag == "message" {
                return first;
            }
            let id = crate::test_utils::pending_group_query(&fixture.transport, 0).await;
            assert!(
                first
                    .get()
                    .get_optional_child("query")
                    .unwrap()
                    .attrs()
                    .optional_string("phash")
                    .is_none()
            );
            let reply = routing_full_result(&id, group, std::slice::from_ref(&remaining));
            answer_iq(&fixture.client, &id, &reply).await;
            fixture.stanza(1).await
        });
        let recipients: Vec<_> = stanza
            .get()
            .get_optional_child("participants")
            .unwrap()
            .children()
            .unwrap()
            .iter()
            .map(|target| target.attrs().optional_jid("jid").unwrap())
            .collect();
        assert_eq!(recipients, vec![remaining]);
        assert_eq!(fixture.transport.sent_count(), 2);
        if fail_write {
            let groups = fixture.client.groups();
            let current = groups.routing_snapshot(group).await.unwrap();
            assert!(
                !groups
                    .retry_membership_agrees(group, &current, &current.participants[0])
                    .await
            );
            let (routing, ()) = tokio::join!(
                groups.routing_for_send(group, crate::cache::Freshness::CachePreferred),
                async {
                    let id = crate::test_utils::pending_group_query(&fixture.transport, 2).await;
                    let reply = routing_full_result(&id, group, &current.participants);
                    answer_iq(&fixture.client, &id, &reply).await;
                }
            );
            let routing = routing.unwrap();
            assert!(routing.can_distribute(&fixture.client, group));
            drop(peer.lock_group_membership_change(group, None, true).await);
            assert!(!routing.can_distribute(&fixture.client, group));
        }
    }

    #[tokio::test]
    async fn cleared_sender_key_recreates_distribution_on_normal_group_send() {
        use wacore::libsignal::store::sender_key_name::SenderKeyName;
        for fixture in [
            GroupSendFixture::new().await,
            GroupSendFixture::new_lid(2).await,
        ] {
            fixture.send_text("before clear").await;
            let key = SenderKeyName::from_parts(
                &fixture.group.to_string(),
                fixture.own_sending.to_protocol_address().as_str(),
            );
            let backend = fixture.client.persistence_manager.backend();
            fixture
                .client
                .signal_cache
                .clear_sender_key_durable(&key, backend.as_ref())
                .await
                .unwrap();
            let index = fixture.transport.sent_count();
            fixture.send_text("after clear").await;
            let owned = fixture.stanza(index).await;
            let node = owned.get();
            let participants = node
                .get_optional_child("participants")
                .expect("fresh key distribution");
            assert_eq!(
                participants.children().unwrap().len(),
                fixture.recipient_devices
            );
        }
    }

    #[tokio::test]
    async fn receive_only_sender_record_requires_full_distribution() {
        use wacore::libsignal::protocol::SenderKeyRecord;
        use wacore::libsignal::store::sender_key_name::SenderKeyName;

        let fixture = GroupSendFixture::new_lid(2).await;
        fixture.send_text("before restoring sender record").await;
        let name = SenderKeyName::from_parts(
            &fixture.group.to_string(),
            fixture.own_sending.to_protocol_address().as_str(),
        );
        let cache = &fixture.client.signal_cache;
        let backend = fixture.client.persistence_manager.backend();
        let outgoing = cache
            .get_sender_key(&name, backend.as_ref())
            .await
            .unwrap()
            .unwrap();
        let state = outgoing.sender_key_state().unwrap();
        let chain = state.sender_chain_key().unwrap();
        let mut restored = SenderKeyRecord::new_empty();
        restored
            .add_sender_key_state(
                3,
                state.chain_id(),
                chain.iteration(),
                chain.seed(),
                state.signing_key_public().unwrap(),
                None,
            )
            .unwrap();
        cache.put_sender_key(&name, restored).await;

        let index = fixture.transport.sent_count();
        fixture
            .send_text("after restoring receive-only record")
            .await;
        let stanza = fixture.stanza(index).await;
        let participants = stanza
            .get()
            .get_optional_child("participants")
            .expect("fresh key distribution");
        assert_eq!(
            participants.children().unwrap().len(),
            fixture.recipient_devices
        );
    }

    /// A send queued behind the distribution lock on a cold subset must not
    /// encrypt under a chain recreated for that subset alone. The window is
    /// the mark-failure retirement: chain deleted, warm rows left behind
    /// because the tracking reset also failed. Re-resolving targets under
    /// the lock still trusts the stale warm row, so only the expected-chain
    /// check can force the redistribution that reaches every member.
    #[tokio::test]
    async fn queued_cold_send_redistributes_fully_after_chain_retirement() {
        use wacore::libsignal::store::sender_key_name::SenderKeyName;

        let fixture = GroupSendFixture::new().await;
        fixture.send_text("first").await;
        let group_str = fixture.group.to_string();
        let member2 = fixture
            .client
            .get_group_cache()
            .get(&fixture.group)
            .await
            .expect("group metadata")
            .participants[1]
            .clone();
        fixture
            .client
            .mark_forget_sender_key(&group_str, std::slice::from_ref(&member2))
            .await
            .unwrap();

        let guard = fixture.client.group_distribution_lock(&fixture.group).await;
        let mutex = fixture
            .client
            .group_distribution_locks
            .get(&fixture.group)
            .await
            .unwrap();
        let owners = Arc::strong_count(&mutex);
        let client = Arc::clone(&fixture.client);
        let group = fixture.group.clone();
        let send = tokio::spawn(async move {
            client
                .send_message(group, wa::Message::text("queued"))
                .await
        });
        crate::test_utils::poll_until("the queued send to wait on the distribution lock", || {
            Arc::strong_count(&mutex) > owners
        })
        .await;

        // The retirement the mark-failure path performs when its tracking
        // reset also fails: chain gone, the other member's warm row stale.
        let key = SenderKeyName::from_parts(
            &group_str,
            fixture.own_sending.to_protocol_address().as_str(),
        );
        let backend = fixture.client.persistence_manager.backend();
        fixture
            .client
            .signal_cache
            .delete_sender_key_durable(&key, backend.as_ref())
            .await
            .unwrap();
        drop(guard);
        send.await
            .unwrap()
            .expect("queued send should reach the wire");

        let owned = fixture.stanza(fixture.transport.sent_count() - 1).await;
        let node = owned.get();
        let participants = node
            .get_optional_child("participants")
            .expect("full redistribution after the retirement");
        let targets: Vec<Jid> = participants
            .children()
            .unwrap()
            .iter()
            .map(|child| child.attrs().optional_jid("jid").unwrap())
            .collect();
        assert_eq!(
            targets.len(),
            fixture.recipient_devices,
            "every member must receive the recreated chain, got {targets:?}"
        );
        assert!(targets.contains(&fixture.member));
        assert!(targets.contains(&member2));
    }

    /// A group send whose distribution cannot reach a primary surfaces the
    /// typed refusal to the caller instead of the catch-all variant, sends
    /// nothing, and invalidates the stale registry entry the 406 named
    /// before the error returns.
    #[tokio::test]
    async fn group_primary_refusal_surfaces_typed_send_error_and_invalidates() {
        use crate::error::ErrorChainExt;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        // Both refusal shapes reach the same typed error. A batch answer
        // refuses the whole fetch. A named answer refuses only the extra
        // primary inside an otherwise successful response.
        for named in [false, true] {
            let fixture = GroupSendFixture::new().await;
            let extra: Jid = "5511000099998@s.whatsapp.net".parse().unwrap();
            let record = DeviceListRecord {
                user: Arc::from(extra.user.as_str()),
                devices: [DeviceInfo::new(0, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            };
            fixture
                .client
                .device_registry_cache
                .raw_insert_for_tests(Arc::from(extra.user.as_str()), Arc::new(record))
                .await;
            assert!(
                fixture
                    .client
                    .device_registry_cache
                    .get(extra.user.as_str())
                    .await
                    .is_some(),
                "the fixture seeds the extra primary's device list"
            );
            let mut routing = (*fixture
                .client
                .get_group_cache()
                .get(&fixture.group)
                .await
                .unwrap())
            .clone();
            routing.participants.push(extra.clone());
            fixture
                .client
                .get_group_cache()
                .insert(fixture.group.clone(), Arc::new(routing))
                .await;

            let client = Arc::clone(&fixture.client);
            let group = fixture.group.clone();
            let send =
                tokio::spawn(
                    async move { client.send_message(group, wa::Message::text("hi")).await },
                );
            let iq_id = fixture
                .next_iq_id_with_xmlns(0, "encrypt")
                .await
                .expect("the send fetches a prekey bundle for the unkeyed primary");
            let refusal = if named {
                NodeBuilder::new("iq")
                    .attr("type", "result")
                    .attr("id", &iq_id)
                    .attr("from", "s.whatsapp.net")
                    .children([NodeBuilder::new("list")
                        .children([NodeBuilder::new("user")
                            .attr("jid", wacore_binary::NodeValue::Jid(extra.clone()))
                            .children([NodeBuilder::new("error").attr("code", "406").build()])
                            .build()])
                        .build()])
                    .build()
            } else {
                NodeBuilder::new("iq")
                    .attr("type", "error")
                    .attr("id", &iq_id)
                    .attr("from", "s.whatsapp.net")
                    .children([NodeBuilder::new("error")
                        .attr("code", "406")
                        .attr("text", "not-acceptable")
                        .build()])
                    .build()
            };
            crate::test_utils::answer_iq(&fixture.client, &iq_id, &refusal).await;
            let result = tokio::time::timeout(std::time::Duration::from_secs(10), send)
                .await
                .expect("the refused send settles")
                .unwrap();
            let Err(error) = result else {
                panic!("an unkeyed primary refuses the send");
            };
            let SendError::RequiredSenderKeyDistribution(failure) = &error else {
                panic!("the refusal reaches callers as its own variant, got {error:?}");
            };
            assert!(
                matches!(
                    failure.cause(),
                    wacore::send::RequiredDistributionCause::PrimaryIncomplete {
                        encrypted: 2,
                        required: 3
                    }
                ),
                "the cause names the primary shortfall: {}",
                failure.cause()
            );
            assert!(
                failure
                    .stale_device_users()
                    .iter()
                    .any(|user| user == extra.user.as_str()),
                "the stale list names the refused primary: {:?}",
                failure.stale_device_users()
            );
            assert_eq!(
                error.server_rejection().map(|rejection| rejection.code),
                Some(406),
                "the 406 stays classified through the send error"
            );
            assert!(
                fixture
                    .client
                    .device_registry_cache
                    .get(extra.user.as_str())
                    .await
                    .is_none(),
                "the stale registry entry is invalidated before the error returns"
            );
            for index in 0..fixture.transport.sent_count() {
                let frame = crate::test_utils::decode_sent_iq(&fixture.transport, index).await;
                assert_ne!(
                    frame.get().tag,
                    "message",
                    "no message stanza reaches the wire"
                );
            }
        }
    }

    /// The same queued window with the recovery reset failing too: the send
    /// must fail closed with no stanza rather than encrypt under a chain
    /// recreated for the cold subset while warm rows outlive the old chain.
    #[tokio::test]
    async fn queued_cold_send_fails_closed_when_retirement_reset_fails() {
        use wacore::libsignal::store::sender_key_name::SenderKeyName;

        let fixture = GroupSendFixture::new().await;
        fixture.send_text("first").await;
        let group_str = fixture.group.to_string();
        let member2 = fixture
            .client
            .get_group_cache()
            .get(&fixture.group)
            .await
            .expect("group metadata")
            .participants[1]
            .clone();
        fixture
            .client
            .mark_forget_sender_key(&group_str, std::slice::from_ref(&member2))
            .await
            .unwrap();

        let guard = fixture.client.group_distribution_lock(&fixture.group).await;
        let mutex = fixture
            .client
            .group_distribution_locks
            .get(&fixture.group)
            .await
            .unwrap();
        let owners = Arc::strong_count(&mutex);
        let client = Arc::clone(&fixture.client);
        let group = fixture.group.clone();
        let send = tokio::spawn(async move {
            client
                .send_message(group, wa::Message::text("queued"))
                .await
        });
        crate::test_utils::poll_until("the queued send to wait on the distribution lock", || {
            Arc::strong_count(&mutex) > owners
        })
        .await;

        let key = SenderKeyName::from_parts(
            &group_str,
            fixture.own_sending.to_protocol_address().as_str(),
        );
        let backend = fixture.client.persistence_manager.backend();
        fixture
            .client
            .signal_cache
            .delete_sender_key_durable(&key, backend.as_ref())
            .await
            .unwrap();
        fixture
            .client
            .persistence_manager
            .fail_sender_key_device_status_writes_for_tests(true);
        fixture
            .client
            .persistence_manager
            .fail_sender_key_device_clears_for_tests(true);
        drop(guard);

        let result = send.await.unwrap();
        assert!(
            result.is_err(),
            "the send must fail closed when the recovery reset cannot land"
        );
        assert_eq!(
            fixture.transport.sent_count(),
            1,
            "only the first send may be on the wire"
        );
    }

    #[tokio::test]
    async fn normal_group_and_retry_preserve_content_meta_without_copying_user_nodes() {
        for fixture in [
            GroupSendFixture::new().await,
            GroupSendFixture::new_lid(2).await,
        ] {
            let message = {
                let mut proto = wa::Message::default();
                proto.view_once_message_v2_extension = Some({
                    let mut proto = wa::message::FutureProofMessage::default();
                    proto.message = Some({
                        let mut proto = wa::Message::default();
                        proto.audio_message = Some({
                            let mut proto = wa::message::AudioMessage::default();
                            proto.ptt = Some(true);
                            proto.view_once = Some(true);
                            proto
                        })
                        .into();
                        proto
                    })
                    .into();
                    proto
                })
                .into();
                proto
            };
            let id = "GROUP_VIEW_ONCE_META";
            fixture
                .client
                .send_message_with_options(
                    fixture.group.clone(),
                    message.clone(),
                    SendOptions::default()
                        .with_message_id(crate::MessageId::new(id).unwrap())
                        .with_extra_stanza_nodes(vec![
                            NodeBuilder::new("meta").attr("origin", "synthetic").build(),
                        ]),
                )
                .await
                .unwrap();
            let normal = fixture.stanza(0).await;
            let normal = normal.get();
            assert_eq!(
                normal.get_children_by_tag("meta").count(),
                2,
                "legitimate extra meta is not deduplicated"
            );
            assert_eq!(
                normal
                    .get_optional_child("meta")
                    .unwrap()
                    .attrs()
                    .required_string("view_once")
                    .unwrap(),
                "true"
            );
            assert_eq!(
                normal
                    .get_optional_child("enc")
                    .unwrap()
                    .attrs()
                    .required_string("mediatype")
                    .unwrap(),
                "ptt"
            );
            assert_eq!(
                normal
                    .get_optional_child("enc")
                    .unwrap()
                    .attrs()
                    .required_string("type")
                    .unwrap(),
                "skmsg"
            );

            // Drive the agreeing ack so the real hook binds the
            // admitted member device; the resends below wait on its
            // gate instead of racing the detached write.
            let stanza0 = fixture.stanza(0).await;
            let phash = attr_value(&stanza0, "phash").expect("group stanza carries a phash");
            let ack = NodeBuilder::new("ack")
                .attr("class", "message")
                .attr("id", id)
                .attr("phash", phash.as_str())
                .build();
            assert!(
                fixture
                    .client
                    .handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&ack))
            );

            // Exercise the public API, then the automatic receipt path against
            // the same cached semantic content and group addressing mode.
            fixture
                .client
                .retransmit_message(crate::features::MessageRetransmission::new(
                    fixture.group.clone(),
                    fixture.member.clone(),
                    message.clone(),
                    crate::MessageId::new(id).unwrap(),
                    1,
                ))
                .await
                .unwrap();
            let receipt = wacore::types::events::Receipt::builder()
                .source(crate::types::message::MessageSource {
                    chat: fixture.group.clone(),
                    sender: fixture.member.clone(),
                    is_group: true,
                    ..Default::default()
                })
                .message_ids(vec![id.into()])
                .timestamp(wacore::time::now_utc())
                .r#type(wacore::types::presence::ReceiptType::Retry)
                .offline(false)
                .build();
            let node = NodeBuilder::new("receipt")
                .attr("participant", &fixture.member)
                .children([NodeBuilder::new("retry")
                    .attr("id", id)
                    .attr("count", "1")
                    .build()])
                .build();
            fixture
                .client
                .handle_retry_receipt(&receipt, &crate::test_utils::node_to_owned_ref(&node))
                .await
                .unwrap();
            assert_eq!(
                fixture.transport.sent_count(),
                3,
                "both retries use local group data"
            );
            for index in [1, 2] {
                let retried = fixture.stanza(index).await;
                let retried = retried.get();
                assert_eq!(retried.get_children_by_tag("meta").count(), 1);
                let meta = retried.get_optional_child("meta").unwrap();
                assert_eq!(meta.attrs().required_string("view_once").unwrap(), "true");
                assert!(
                    meta.attrs().optional_string("origin").is_none(),
                    "do not replay consumer/context nodes"
                );
                assert!(retried.get_optional_child("participants").is_none());
                assert_eq!(
                    retried.attrs().required_jid("participant").unwrap(),
                    fixture.member
                );
                assert_eq!(retried.attrs().required_jid("to").unwrap(), fixture.group);
                assert_eq!(
                    retried.attrs().optional_string("addressing_mode"),
                    normal.attrs().optional_string("addressing_mode")
                );
                let enc = retried.get_optional_child("enc").unwrap();
                assert_eq!(enc.attrs().required_string("mediatype").unwrap(), "ptt");
                assert_eq!(enc.attrs().required_string("count").unwrap(), "1");
                assert!(enc.attrs().required_string("type").unwrap() != "skmsg");
            }
        }
    }

    /// Devices the stanza carries a pairwise sender-key copy for. `None` is the
    /// stronger claim than `Some(0)`: a send with nothing to distribute omits
    /// the `<participants>` node entirely rather than emitting an empty one.
    fn skdm_targets(stanza: &wacore_binary::OwnedNodeRef) -> Option<usize> {
        stanza
            .get()
            .get_optional_child_by_tag(&["participants"])
            .map(|participants| participants.get_children_by_tag("to").count())
    }

    fn attr_value(stanza: &wacore_binary::OwnedNodeRef, key: &str) -> Option<String> {
        stanza
            .get()
            .get_attr(key)
            .map(|value| value.as_str().into_owned())
    }

    /// The regression: an admin revoke in a group whose members already hold the
    /// sender key re-sent it to every device, turning a 1-recipient stanza into
    /// one `<enc>` per device.
    #[tokio::test]
    async fn admin_revoke_does_not_redistribute_a_warm_sender_key() {
        let fixture = GroupSendFixture::new().await;

        fixture.send_text("first message warms the group").await;
        let first = fixture.stanza(0).await;
        assert_eq!(
            skdm_targets(&first),
            Some(fixture.recipient_devices),
            "the first send is cold and must distribute to every device"
        );

        fixture
            .revoke("3EB0FAKEREVOKED01", fixture.admin_revoke())
            .await;
        let revoke = fixture.stanza(1).await;
        assert_eq!(
            skdm_targets(&revoke),
            None,
            "every device is warm, so the revoke has nothing to distribute"
        );
        assert!(
            fixture.frame_len(1) < fixture.frame_len(0),
            "a revoke that distributes nothing must be smaller than the cold send"
        );
    }

    /// A group revoke's result is named by the stanza it went out under and
    /// carries the key the admin revoke was built with: the original sender
    /// exactly as given, since the receiving side matches it against the
    /// target's own key.
    #[tokio::test]
    async fn a_group_revoke_result_names_the_stanza_it_sent() {
        let fixture = GroupSendFixture::new().await;
        fixture.send_text("first message warms the group").await;

        let result = fixture
            .revoke("3EB0FAKEREVOKED02", fixture.admin_revoke())
            .await;
        let revoke = fixture.stanza(1).await;
        assert_eq!(
            attr_value(&revoke, "id").as_deref(),
            Some(result.message_id.as_str()),
            "the result is named by the stanza the revoke went out under"
        );
        assert_eq!(result.to, fixture.group);
        assert!(
            result.recipient_fanout.is_none(),
            "a group send does not describe itself in a DM's terms"
        );
        let key = result
            .message
            .protocol_message
            .as_option()
            .and_then(|pm| pm.key.as_option())
            .expect("the revoke is keyed by the target");
        assert_eq!(key.id.as_deref(), Some("3EB0FAKEREVOKED02"));
        assert_eq!(key.from_me, Some(false));
        assert_eq!(
            key.participant.as_deref(),
            Some(fixture.member.to_non_ad_string().as_str())
        );
    }

    /// Whether the next send would take the memoized path: the entry exists and
    /// all four of `resolve_skdm_targets_memoized`'s validity conditions still
    /// hold. Re-derived here rather than counted inside the production path,
    /// which would mean adding a hit counter to a hot function just to observe
    /// it.
    async fn skdm_memo_would_hit(client: &Arc<Client>, group: &Jid) -> Option<Vec<Jid>> {
        let cached_map = client.skdm_device_map(&group.to_string()).await;
        let group_info = client
            .get_group_cache()
            .get(group)
            .await
            .expect("group metadata must be cached");
        let own = client
            .persistence_manager
            .get_device_snapshot()
            .pn
            .clone()
            .expect("own pn");
        // Panics rather than reading as a miss:
        // `skdm_warm_memo_misses_after_a_device_is_forgotten` asserts on
        // `None`, so a resolve failure would satisfy it without ever
        // exercising the generation term it exists to pin.
        let devices = client
            .resolve_group_devices_memoized(group, &group_info, &own)
            .await
            .expect("device resolution must succeed against the seeded fixture");
        let generation = cached_map.generation();
        let memo = client.skdm_warm_memo.get(group).await?;
        // The same predicate the send path applies, not a second copy of it.
        skdm_memo_entry_stale_term(&memo, &devices, &cached_map, generation, &own)
            .is_none()
            .then(|| memo.4.into_vec())
    }

    /// The premise of every "the warm group send is flat in group size" claim:
    /// once the group is warm, `resolve_skdm_targets_memoized` really does take
    /// the memo and skip `filter_skdm_targets`. If it did not, each send would
    /// pay one hash lookup per device — measured at 655 instructions per member
    /// by `skdm_target_resolution_memo_cold`, which is the exact shape an
    /// external profile attributed to this path.
    ///
    /// Repeat sends are what has to hold, not just the second one, and the
    /// memoized `needs` must stay NON-EMPTY: our own companions are never
    /// marked warm (WA Web `!isMeDevice`), so a warm send re-targets them every
    /// time and the memo has to survive being re-inserted carrying them. An
    /// own companion is seeded here for exactly that reason — with only our
    /// primary device (which the filter excludes as the sender) every send
    /// would memoize an empty list, and a regression that stopped retaining the
    /// own-companion memo would still pass.
    #[tokio::test]
    async fn skdm_warm_memo_hits_on_every_repeat_send() {
        let fixture = GroupSendFixture::new().await;
        let companion = fixture.add_own_companion(1).await;

        // The first send is cold: it distributes to every device, so there is
        // nothing warm to memoize against yet.
        fixture.send_text("cold send").await;
        for round in 0..4 {
            fixture.send_text("warm send").await;
            let needs = skdm_memo_would_hit(&fixture.client, &fixture.group)
                .await
                .unwrap_or_else(|| {
                    panic!(
                        "the warm memo must be live after warm send {round}; a miss here \
                         puts filter_skdm_targets back on every send"
                    )
                });
            assert_eq!(
                needs,
                vec![companion.clone()],
                "the steady state re-targets our own companion, so the memoized \
                 targets must carry it (round {round})"
            );
        }
    }

    /// Sends the external `group-send` profile ran inside its window. Matched
    /// so a hit rate measured here is comparable to the one that profile
    /// implies, rather than to a number of rounds picked for convenience.
    const REGIME_SENDS: u64 = 30;

    /// The question two benchmark PRs left open: over a run of ordinary repeat
    /// sends, which outcome do the two device memos actually take?
    ///
    /// `skdm_target_resolution_warm` and `skdm_target_resolution_memo_cold`
    /// bound the cost of a hit and of a miss, but both force their outcome, so
    /// neither can say which one a client gets once the group is warm — and an
    /// external profile of a different client implied "miss, on all 30 of 30".
    /// This is the missing middle: N consecutive sends through the real
    /// `send_message`, reading the per-term counters over the window.
    ///
    /// Asserted on the terms and not just on a rate, because the two memos are
    /// chained: `resolve_skdm_targets_memoized` compares the `Arc` the group
    /// memo returned, so a group-memo recompute forces an SKDM miss whatever
    /// the other three SKDM terms say. A rate would show two failures where
    /// there is one cause.
    #[tokio::test]
    async fn repeat_group_sends_hit_both_device_memos_on_every_send() {
        let fixture = GroupSendFixture::new().await;
        fixture.add_own_companion(1).await;
        // Two sends before the window, for two different reasons. Send one is
        // cold: `force_skdm` short-circuits the whole memoized path, so it
        // never so much as looks the memos up. Send two is the first that
        // does, and it necessarily misses — there is nothing stored yet. The
        // steady state starts at send three, which is also where
        // `bench_support`'s fixture starts measuring.
        fixture.send_text("cold send").await;
        fixture
            .send_text("first warm send, populates both memos")
            .await;
        let before = fixture.client.device_memo_stats();

        for _ in 0..REGIME_SENDS {
            fixture.send_text("warm send").await;
        }

        let window = fixture.client.device_memo_stats().since(&before);
        assert_eq!(
            window.group_devices.hits, REGIME_SENDS,
            "every warm send must take the group memo outright: {window}"
        );
        assert_eq!(
            window.skdm_targets.hits, REGIME_SENDS,
            "every warm send must skip filter_skdm_targets: {window}"
        );
        // Named individually rather than through the rate: which term fires is
        // the diagnosis, and a rate assertion would pass a run that swapped
        // one miss cause for another.
        assert_eq!(window.group_devices.miss_absent, 0, "{window}");
        assert_eq!(window.group_devices.miss_group_info, 0, "{window}");
        assert_eq!(window.group_devices.miss_topology, 0, "{window}");
        assert_eq!(window.group_devices.restamps, 0, "{window}");
        assert_eq!(window.skdm_targets.miss_devices, 0, "{window}");
        assert_eq!(window.skdm_targets.miss_map, 0, "{window}");
        assert_eq!(window.skdm_targets.miss_map_generation, 0, "{window}");
        assert_eq!(window.skdm_targets.miss_sender, 0, "{window}");
        assert_eq!(
            window.skdm_targets.not_stored, 0,
            "a target set that cannot be memoized makes the next send miss by \
             construction: {window}"
        );
    }

    /// The same window in a LID-addressed group — the mode the external
    /// profile ran, and the one PR #1283's PN fixture could not reach.
    ///
    /// It matters beyond coverage: LID mode is what puts
    /// `GroupRoutingInfo::phone_jid_for_lid_user` on the resolve path, once per
    /// participant mapping in and once per resolved device mapping back. That
    /// function only ever runs inside the uncached resolve, so it is a cost
    /// the memo either pays in full or removes entirely — never something in
    /// between, and never a target of its own while the memo hits.
    #[tokio::test]
    async fn repeat_lid_group_sends_hit_both_device_memos_on_every_send() {
        let fixture = GroupSendFixture::new_lid(8).await;
        fixture.add_own_companion(1).await;
        fixture.send_text("cold send").await;
        fixture
            .send_text("first warm send, populates both memos")
            .await;
        let before = fixture.client.device_memo_stats();

        for _ in 0..REGIME_SENDS {
            fixture.send_text("warm send").await;
        }

        let window = fixture.client.device_memo_stats().since(&before);
        assert_eq!(
            window.group_devices.hits, REGIME_SENDS,
            "LID addressing must not cost the group memo a single hit: {window}"
        );
        assert_eq!(
            window.skdm_targets.hits, REGIME_SENDS,
            "LID addressing must not cost the SKDM memo a single hit: {window}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn warm_skdm_memo_lookup_allocations_stay_flat_as_group_grows() {
        async fn measure(member_count: usize) -> crate::test_alloc::HeapSample {
            use futures::FutureExt;

            let fixture = GroupSendFixture::new_lid(member_count).await;
            let companion = fixture.add_own_companion(1).await;
            let group_info = fixture
                .client
                .get_group_cache()
                .get(&fixture.group)
                .await
                .expect("group metadata must be cached");
            // This measures the steady state once device lists have been
            // saved under their LIDs. PN-keyed alias rosters need durable
            // revalidation and are covered by the repeat-send test.
            for participant in &group_info.participants {
                let user: Arc<str> = participant.user.as_str().into();
                fixture
                    .client
                    .device_registry_cache
                    .raw_insert_for_tests(
                        user.clone(),
                        Arc::new(wacore::store::traits::DeviceListRecord {
                            user,
                            devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                            timestamp: wacore::time::now_secs(),
                            phash: None,
                            raw_id: None,
                        }),
                    )
                    .await;
            }
            fixture.send_text("cold send").await;
            fixture
                .send_text("first warm send, populates both memos")
                .await;
            let group_jid = fixture.group.to_string();
            let lookup = || {
                fixture.client.resolve_skdm_targets_memoized(
                    &fixture.group,
                    &group_jid,
                    &group_info,
                    &fixture.own_sending,
                )
            };
            lookup().await.expect("warm lookup must resolve");
            let before = fixture.client.device_memo_stats();
            // heap_sample is thread local, so poll the lookup once on this
            // thread instead of letting the executor run it elsewhere.
            let (sample, measured) = crate::test_alloc::heap_sample(|| lookup().now_or_never());
            let (devices, needs) = measured
                .expect("warm lookup must complete in one poll on this thread")
                .expect("warm lookup must resolve");
            assert_eq!(needs, vec![companion]);
            assert_eq!(devices.devices().len(), member_count + 2);
            let window = fixture.client.device_memo_stats().since(&before);
            assert_eq!(window.group_devices.hits, 1, "{window}");
            assert_eq!(window.skdm_targets.hits, 1, "{window}");
            sample
        }

        let small = measure(2).await;
        let large = measure(64).await;
        assert!(
            large.allocations <= small.allocations + 4,
            "took {} allocations for 64 members and {} for 2",
            large.allocations,
            small.allocations
        );
        assert!(
            large.peak <= small.peak + 1024,
            "took {} peak bytes for 64 members and {} for 2",
            large.peak,
            small.peak
        );
    }

    /// Exact SKDM recipient devices of the message stanza at `index`.
    /// Panics on a `<to>` without a `jid`, so a missing attribute cannot
    /// pass as an omitted recipient.
    async fn stanza_skdm_targets(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
    ) -> Vec<Jid> {
        let stanza = crate::test_utils::decode_sent_iq(transport, index).await;
        let stanza = stanza.get();
        assert_eq!(stanza.tag, "message");
        assert!(stanza.get_optional_child("enc").is_some(), "enc node");
        stanza
            .get_optional_child_by_tag(&["participants"])
            .expect("SKDM participants node")
            .get_children_by_tag("to")
            .map(|to| {
                assert!(
                    to.get_optional_child("enc").is_some(),
                    "every SKDM <to> carries enc"
                );
                to.attrs()
                    .required_jid("jid")
                    .expect("every SKDM <to> carries a jid")
            })
            .collect()
    }

    /// A fresh client over a backend the seed client populated resolves a
    /// LID group from the durable rows alone. Client recreation is not a
    /// physical file reopen: a new client is built over the same SQLite
    /// backend, with only the original group metadata reinserted.
    #[tokio::test]
    async fn reopened_client_sends_lid_group_from_durable_sqlite_rows() {
        use std::collections::HashSet;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        fn assert_targets(targets: &[Jid], expected: &[Jid]) {
            let pair = |jids: &[Jid]| (jids.len(), jids.iter().cloned().collect::<HashSet<_>>());
            assert_eq!(pair(targets), pair(expected), "{targets:?} != {expected:?}");
        }

        let record = |user: &str, devices: &[u16]| DeviceListRecord {
            user: user.into(),
            devices: devices.iter().map(|d| DeviceInfo::new(*d, None)).collect(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        };

        let fixture = GroupSendFixture::new_lid(4).await;
        let seed_client = &fixture.client;
        let seed_pm = &seed_client.persistence_manager;
        let companion = fixture.add_own_companion(1).await;
        let group = fixture.group.clone();
        let own_lid = fixture.own_sending.clone();
        let backend = seed_pm.backend();
        let group_info = seed_client
            .get_group_cache()
            .get(&group)
            .await
            .expect("seed metadata");
        let member_pns: Vec<String> = group_info
            .participants
            .iter()
            .map(|m| {
                group_info
                    .phone_jid_for_lid_user(&m.user)
                    .expect("mapped")
                    .user
                    .to_string()
            })
            .collect();
        let snapshot = seed_pm.get_device_snapshot();
        let own_pn_user = snapshot.pn.as_ref().expect("own pn").user.to_string();

        let mut records = vec![record(&own_pn_user, &[0, 1])];
        records.extend(member_pns.iter().map(|pn| record(pn, &[0])));
        backend
            .update_device_lists(records)
            .await
            .expect("persist PN-keyed lists");

        fixture.send_text("cold").await;
        let cold = stanza_skdm_targets(&fixture.transport, 0).await;
        let mut expected_cold: Vec<Jid> = group_info.participants.clone();
        expected_cold.push(companion.clone());
        assert_targets(&cold, &expected_cold);

        let rows = seed_pm
            .get_sender_key_devices(&group.to_string())
            .await
            .expect("rows");
        let marks = crate::sender_key_device_cache::SenderKeyDeviceMap::from_db_rows(&rows);
        for member in &group_info.participants {
            assert_eq!(
                marks.device_has_key(&member.user, 0),
                Some(true),
                "{member}"
            );
        }
        seed_client
            .signal_cache
            .flush(backend.as_ref())
            .await
            .expect("flush signal");
        seed_pm.flush().await.expect("flush device identity");
        drop(fixture);

        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(backend).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        for pn in member_pns.iter().chain(std::iter::once(&own_pn_user)) {
            assert!(
                client.device_registry_cache.get(pn).await.is_none(),
                "registry cache starts cold at the persisted PN key {pn}"
            );
        }
        client
            .get_group_cache()
            .insert(group.clone(), Arc::clone(&group_info))
            .await;

        let send = |text: &'static str| {
            let client = Arc::clone(&client);
            let transport = Arc::clone(&transport);
            let group = group.clone();
            async move {
                let index = transport.sent_count();
                client
                    .send_message(group, wa::Message::text(text))
                    .await
                    .expect("group send reaches the wire");
                stanza_skdm_targets(&transport, index).await
            }
        };

        // Cold memo, warm store. Read the memo passively: resolving here
        // could repopulate a missing memo and prime the stable send.
        let targets = send("cold memo").await;
        assert_targets(&targets, std::slice::from_ref(&companion));
        let memo = client
            .group_devices_memo
            .get(&group)
            .await
            .expect("memo stored by the first send");
        let mut expected_resolved = expected_cold.clone();
        expected_resolved.push(own_lid.clone());
        assert_targets(memo.devices.devices(), &expected_resolved);

        let before = client.device_memo_stats();
        let targets = send("stable").await;
        assert_targets(&targets, std::slice::from_ref(&companion));
        let window = client.device_memo_stats().since(&before);
        assert_eq!(window.group_devices.hits, 1, "{window}");
        assert_eq!(window.skdm_targets.hits, 1, "{window}");

        // One member gains a paired device. Only that device and the
        // companion are targeted; stable peers are not retransmitted to.
        let changed_device = group_info.participants[0].with_device(1);
        client
            .update_device_list(record(&member_pns[0], &[0, 1]))
            .await
            .expect("persist change");
        crate::test_utils::seed_peer_session(&client, &changed_device).await;
        let targets = send("changed member").await;
        assert_targets(&targets, &[changed_device, companion.clone()]);

        let targets = send("settled").await;
        assert_targets(&targets, std::slice::from_ref(&companion));
        let before = client.device_memo_stats();
        let targets = send("stable again").await;
        assert_targets(&targets, std::slice::from_ref(&companion));
        let window = client.device_memo_stats().since(&before);
        assert_eq!(window.group_devices.hits, 1, "{window}");
        assert_eq!(window.skdm_targets.hits, 1, "{window}");
    }

    /// The server-paced shape: the client receives from the group and answers,
    /// which is what a group bot does and what the external profile's harness
    /// drove. If handling an inbound message writes device topology, a memo
    /// keyed on that topology misses once per round by construction, and the
    /// finding would be about production rather than about any harness.
    ///
    /// The inbound side here is the LID↔PN learning an inbound group message
    /// performs (`cache_lid_pn_from_message`, called from the receive path for
    /// every message whose sender carries both identifiers) — not a full
    /// decode. That is the only part of an inbound message that reaches the
    /// topology tracker on a steady-state receive; decryption, dispatch and
    /// receipts are not covered, and a regression that made some *other* part
    /// of the receive path write topology would not be caught here.
    #[tokio::test]
    async fn a_send_answering_an_inbound_group_message_still_hits_both_memos() {
        let fixture = GroupSendFixture::new_lid(8).await;
        fixture.add_own_companion(1).await;
        fixture.send_text("cold send").await;
        fixture
            .send_text("first warm send, populates both memos")
            .await;
        let before = fixture.client.device_memo_stats();

        for _ in 0..REGIME_SENDS {
            fixture.receive_from_member().await;
            fixture.send_text("reply").await;
        }

        let window = fixture.client.device_memo_stats().since(&before);
        assert_eq!(
            window.group_devices.hits, REGIME_SENDS,
            "a mapping the client already holds durably must not be re-learned, \
             and re-learning it would bump the topology generation once per \
             inbound message: {window}"
        );
        assert_eq!(window.skdm_targets.hits, REGIME_SENDS, "{window}");
    }

    /// A warm DM resolves each device's Signal address once, memoizes it on
    /// the device-memo entry, and serves it to every later send; a mapping
    /// change for the peer produces a fresh entry re-resolved under the new
    /// LID rather than a stale address. The lock keys the entry carries are in
    /// the one acquisition order `session_guards_for` requires.
    #[tokio::test]
    async fn repeat_dm_sends_serve_memoized_signal_addressing() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        use wacore::types::jid::cmp_for_lock_order;

        // Startup can publish persisted mappings after a send and invalidate
        // its memo. Keep that publication separate from the warm-send checks.
        let (mut backend, _dropped) = crate::store::release::tests::ProbeBackend::new();
        backend.backend = crate::test_utils::create_test_backend().await;
        let (release_startup, parked) = async_channel::bounded(1);
        let (entered, startup_read) = async_channel::bounded(1);
        backend.gate_method = "get_all_lid_mappings";
        backend.gate = Some(parked);
        backend.entered = Some(entered);
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), startup_read.recv())
            .await
            .unwrap()
            .unwrap();
        let own = Jid::from_str("5511000000001@s.whatsapp.net").unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(own.clone())))
            .await;

        // An unmigrated account sending to a PN whose LID it knows: the wire
        // stays PN, every device's Signal address upgrades to LID.
        let peer = Jid::from_str("5511000000020@s.whatsapp.net").unwrap();
        let peer_lid = "200000000000020";
        for (user, devices) in [
            (own.user.as_str(), &[0u16][..]),
            (peer.user.as_str(), &[0, 1]),
        ] {
            let record = DeviceListRecord {
                user: user.into(),
                devices: devices.iter().map(|d| DeviceInfo::new(*d, None)).collect(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            };
            client
                .device_registry_cache
                .raw_insert_for_tests(Arc::from(user), Arc::new(record))
                .await;
        }
        client
            .add_lid_pn_mapping(
                peer_lid,
                &peer.user,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .expect("seeding the peer's lid-pn pair");
        let sessions_under = |lid: &str| {
            let client = Arc::clone(&client);
            let lid = Jid::from_str(&format!("{lid}@lid")).unwrap();
            async move {
                for device in [0, 1] {
                    crate::test_utils::seed_peer_session(&client, &lid.with_device(device)).await;
                }
            }
        };
        sessions_under(peer_lid).await;

        let resolve = || async {
            client
                .resolve_dm_devices_memoized(
                    &peer,
                    &peer,
                    &own,
                    None,
                    crate::cache::Freshness::CachePreferred,
                )
                .await
                .expect("memoized DM resolve")
        };

        client
            .send_message(peer.clone(), wa::Message::text("first"))
            .await
            .expect("first DM");
        let first = resolve().await;
        let addressing = first
            .signal_addressing()
            .expect("a send memoizes the Signal addressing on the entry it used");
        assert_eq!(addressing.encryption().len(), first.devices().len());
        for (device, address) in first.devices().iter().zip(addressing.encryption()) {
            assert!(device.is_pn(), "the fan-out is PN-addressed: {device}");
            assert!(
                address.is_lid(),
                "the Signal address upgrades to LID: {address}"
            );
            assert_eq!(address.user.as_str(), peer_lid);
            assert_eq!(address.device, device.device);
        }
        assert!(
            addressing
                .lock_keys()
                .windows(2)
                .all(|pair| cmp_for_lock_order(&pair[0], &pair[1]).is_lt()),
            "lock keys must be sorted and deduplicated in lock order"
        );

        client
            .send_message(peer.clone(), wa::Message::text("second"))
            .await
            .expect("second DM");
        let second = resolve().await;
        assert!(
            Arc::ptr_eq(&first, &second),
            "a repeat DM must serve the same memo entry, addressing included"
        );

        // The peer remaps to a new LID: the mapping change bumps the topology
        // the entry is stamped with, so the next send re-resolves under it.
        let new_lid = "200000000000021";
        client
            .add_lid_pn_mapping(
                new_lid,
                &peer.user,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .expect("remapping the peer");
        sessions_under(new_lid).await;
        client
            .send_message(peer.clone(), wa::Message::text("third"))
            .await
            .expect("third DM");
        let third = resolve().await;
        assert!(
            !Arc::ptr_eq(&first, &third),
            "a mapping change must produce a fresh entry"
        );
        let addressing = third
            .signal_addressing()
            .expect("re-resolved on the fresh entry");
        assert!(
            addressing
                .encryption()
                .iter()
                .all(|address| address.user.as_str() == new_lid),
            "the fresh entry addresses the new LID: {:?}",
            addressing.encryption()
        );

        // A delayed startup read sees the mappings persisted above. Even when
        // their values match the cache, publication invalidates this topology.
        let before_startup = client.device_topology.current();
        release_startup.send(()).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while client.device_topology.current() == before_startup {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("startup publishes its mapping snapshot");
        let after_startup = resolve().await;
        assert!(
            !Arc::ptr_eq(&third, &after_startup),
            "startup publication must invalidate the previous memo"
        );
        assert!(after_startup.signal_addressing().is_none());
        client
            .send_message(peer.clone(), wa::Message::text("after startup"))
            .await
            .expect("DM after startup publication");
        let fourth = resolve().await;
        assert!(Arc::ptr_eq(&after_startup, &fourth));
        assert!(
            fourth
                .signal_addressing()
                .expect("the next send warms the new entry")
                .encryption()
                .iter()
                .all(|address| address.user.as_str() == new_lid)
        );
    }

    /// The counters would be worthless if they only ever reported hits, so
    /// each miss term is driven once and checked to be the one that fires.
    /// This is also what pins the terms against each other: three of these
    /// four causes are indistinguishable in an aggregate miss count, and the
    /// whole point of the instrumentation is telling them apart.
    #[tokio::test]
    async fn each_miss_term_is_reported_as_itself() {
        use wacore::client::context::GroupRoutingInfo;

        let fixture = GroupSendFixture::new().await;
        fixture.add_own_companion(1).await;
        fixture.send_text("cold send").await;
        fixture.send_text("warm send").await;

        // 1. An in-place cold flip (a retry receipt's markForgetSenderKey)
        //    keeps both Arcs and advances the map generation.
        let before = fixture.client.device_memo_stats();
        fixture
            .client
            .sender_key_device_cache
            .mark_forgotten(
                &fixture.group.to_string(),
                std::iter::once(&fixture.member.with_device(0)),
            )
            .await;
        fixture.send_text("after a forget").await;
        let window = fixture.client.device_memo_stats().since(&before);
        assert_eq!(
            window.skdm_targets.miss_map_generation, 1,
            "a cold flip is the generation term, and nothing else: {window}"
        );
        // Two resolves, not one: the re-cold device puts a non-own target in
        // the needs set, which takes the single-flight branch — it invalidates
        // the sender-key map and resolves again. That second resolve is the
        // MissMap, and the group memo hits both times because none of this
        // touched the device topology.
        assert_eq!(window.skdm_targets.miss_map, 1, "{window}");
        assert_eq!(window.group_devices.hits, 2, "{window}");

        // 2. A group metadata refresh publishes a new Arc, which is the group
        //    memo's identity term and cascades into the SKDM memo's first.
        fixture.send_text("re-warm").await;
        let before = fixture.client.device_memo_stats();
        let participants = fixture
            .client
            .get_group_cache()
            .get(&fixture.group)
            .await
            .expect("group metadata")
            .participants
            .clone();
        fixture
            .client
            .get_group_cache()
            .insert(
                fixture.group.clone(),
                Arc::new(GroupRoutingInfo::new(participants, AddressingMode::Pn)),
            )
            .await;
        fixture.send_text("after a metadata refresh").await;
        let window = fixture.client.device_memo_stats().since(&before);
        assert_eq!(
            window.group_devices.miss_group_info, 1,
            "a fresh GroupRoutingInfo Arc is the identity term: {window}"
        );
        assert_eq!(
            window.skdm_targets.miss_devices, 1,
            "and the SKDM memo misses on the device Arc it cascades into, not \
             on one of its own three terms: {window}"
        );

        // 3. A registry write touching a member is the topology term. The
        //    scoped log can only clear a change that provably missed the
        //    group, and this one does not.
        //
        //    Recorded straight on the tracker rather than through
        //    `invalidate_device_cache`: every registry write funnels into
        //    `record_registry` by construction (that is the whole design of
        //    `DeviceRegistryCache`), so this is the same signal — and it
        //    leaves the member's device record in place, where invalidating
        //    would delete it and make every later resolve in this test reach
        //    for a usync the fixture has no server for.
        fixture.send_text("re-warm").await;
        let before = fixture.client.device_memo_stats();
        fixture
            .client
            .device_topology
            .record([&*fixture.member.user]);
        fixture.send_text("after a member's devices changed").await;
        let window = fixture.client.device_memo_stats().since(&before);
        assert_eq!(
            window.group_devices.miss_topology, 1,
            "a write touching a member must not be provable as clean: {window}"
        );
        assert_eq!(
            window.skdm_targets.miss_devices, 1,
            "the recompute hands out a new device Arc, which is the cascade: {window}"
        );

        // 4. A write touching a stranger is the re-stamp: the generation
        //    moved, and the log proves the change missed this group.
        fixture.send_text("re-warm").await;
        let memo = fixture
            .client
            .group_devices_memo
            .get(&fixture.group)
            .await
            .unwrap();
        let before = fixture.client.device_memo_stats();
        fixture.client.device_topology.record(["12025550111"]);
        fixture.send_text("after an unrelated user changed").await;
        let window = fixture.client.device_memo_stats().since(&before);
        assert_eq!(
            window.group_devices.restamps, 1,
            "an unrelated write must re-stamp, not recompute: {window}"
        );
        assert_eq!(
            window.group_devices.miss_topology, 0,
            "and it must not read as a topology miss: {window}"
        );
        assert_eq!(
            window.skdm_targets.hits, 1,
            "a re-stamp serves the same device Arc, so the SKDM memo still \
             hits behind it: {window}"
        );
        let restamped = fixture
            .client
            .group_devices_memo
            .get(&fixture.group)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&memo, &restamped));
    }

    /// The counterpart: a forgotten device (a retry receipt's
    /// `markForgetSenderKey`) flips the map in place, which keeps the `Arc` but
    /// advances the generation — the one signal pointer identity cannot carry.
    /// The memo must miss, or the send would skip a distribution the peer is
    /// asking for. This is why the generation is part of the key, and why an
    /// optimization must not drop it.
    #[tokio::test]
    async fn skdm_warm_memo_misses_after_a_device_is_forgotten() {
        let fixture = GroupSendFixture::new().await;
        fixture.send_text("cold send").await;
        fixture.send_text("warm send").await;
        assert!(
            skdm_memo_would_hit(&fixture.client, &fixture.group)
                .await
                .is_some()
        );

        let forgotten = fixture.member.with_device(0);
        fixture
            .client
            .sender_key_device_cache
            .mark_forgotten(&fixture.group.to_string(), std::iter::once(&forgotten))
            .await;

        assert!(
            skdm_memo_would_hit(&fixture.client, &fixture.group)
                .await
                .is_none(),
            "an in-place cold flip must invalidate the memo through the generation"
        );
    }

    /// The contrast: removing the force must not remove the distribution. A
    /// revoke sent before anything warmed the group is still cold and still
    /// reaches every device.
    #[tokio::test]
    async fn admin_revoke_on_a_cold_group_still_distributes_to_every_device() {
        let fixture = GroupSendFixture::new().await;

        fixture
            .revoke("3EB0FAKEREVOKED02", fixture.admin_revoke())
            .await;
        let revoke = fixture.stanza(0).await;
        assert_eq!(
            skdm_targets(&revoke),
            Some(fixture.recipient_devices),
            "a cold revoke must still hand the sender key to every device"
        );
    }

    /// The operator's report, end to end over the client's own tracker: the bot
    /// sends into a closed group, a member sits on "waiting for this message",
    /// and it never clears because nobody in that group ever sends anything.
    ///
    /// A cold group send whose pre-key fetch fails distributes no sender key at
    /// all, yet reports its whole target set as keyed. Every later send then
    /// filters those devices out (`device_and_primary_warm`) and distributes to
    /// nobody. The only thing that undoes it is the member's own retry receipt,
    /// which is what "she sent a message, or even just a reaction" produces.
    #[tokio::test]
    async fn a_send_that_distributed_nothing_reports_nobody_as_keyed() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let client = crate::test_utils::create_test_client_with_name("unkeyed_group").await;
        let own = Jid::from_str("5511000000001@s.whatsapp.net").unwrap();
        let own_lid = Jid::from_str("100000000000001@lid").unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(own.clone())))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(own_lid)))
            .await;
        client.enter_live_mode_for_tests();

        let members = ["5511000000010", "5511000000011"];
        for user in [own.user.as_str()].into_iter().chain(members) {
            client
                .device_registry_cache
                .raw_insert_for_tests(
                    user.into(),
                    Arc::new(DeviceListRecord {
                        user: user.into(),
                        devices: [DeviceInfo::new(0, None)].into(),
                        timestamp: wacore::time::now_secs(),
                        phash: None,
                        raw_id: None,
                    }),
                )
                .await;
        }
        let participants: Vec<Jid> = members
            .iter()
            .map(|user| Jid::from_str(&format!("{user}@s.whatsapp.net")).unwrap())
            .collect();
        // Only the first member has a session; establishing the second one's
        // needs a pre-key fetch, and this client has no socket to fetch over:
        // the transient failure a real cold send hits on a bad connection.
        crate::test_utils::seed_peer_session(&client, &participants[0]).await;

        let group = Jid::from_str("120363000000000077@g.us").unwrap();
        let group_str = group.to_string();
        let group_info = Arc::new(GroupRoutingInfo::new(
            participants.clone(),
            AddressingMode::Pn,
        ));
        client
            .get_group_cache()
            .insert(group.clone(), Arc::clone(&group_info))
            .await;

        let prepared = {
            let device_snapshot = client.persistence_manager.get_device_snapshot();
            let mut adapter = client.signal_adapter();
            let mut stores = adapter.as_signal_stores();
            wacore::send::prepare_group_stanza(
                &*client.runtime,
                &mut stores,
                &*client,
                wacore::send::GroupStanzaRequest {
                    group: &group_info,
                    own_jid: device_snapshot.pn.as_ref().expect("own pn"),
                    own_lid: device_snapshot.lid.as_ref().expect("own lid"),
                    account: None,
                    to: &group,
                    message: &wa::Message::text("hi"),
                    message_id: "COLDGROUPSEND1",
                    force_distribution: true,
                    distribution_targets: None,
                    distribution_policy: wacore::send::SenderKeyDistributionPolicy::BestEffort,
                    phash_devices: None,
                    edit: None,
                    extra_nodes: &[],
                    pre_encoded: None,
                },
            )
            .await
            .expect("a best-effort group send survives a failed pre-key fetch")
        };

        assert!(
            prepared.node.get_optional_child("participants").is_none(),
            "the fixture's point: this send handed out no sender key at all"
        );
        assert!(
            prepared.skdm_devices.is_empty(),
            "a send that distributed nothing must report nobody as keyed; it reported {:?}",
            prepared.skdm_devices
        );

        // The client half of the loop: what the send reports is what gets
        // persisted, and what is persisted decides the next send's targets.
        client
            .update_sender_key_devices(
                &group_str,
                &prepared.skdm_devices,
                client.device_topology.current(),
                Some(group_info.clone()),
            )
            .await;
        let (_all, needs) = client
            .resolve_skdm_targets_memoized(&group, &group_str, &group_info, &own)
            .await
            .expect("device resolution is cache-backed here");
        let targeted: std::collections::HashSet<String> =
            needs.iter().map(Jid::to_string).collect();
        for participant in &participants {
            assert!(
                targeted.contains(&participant.to_string()),
                "{participant} got no sender key, so the next send must still target it"
            );
        }
    }

    /// The repair the report describes: the member sends anything at all, her
    /// retry receipt marks her cold again, and the next send hands her the key.
    /// It is the only repair a closed group ever gets, which is why the group
    /// stays dark until someone speaks.
    #[tokio::test]
    async fn a_retry_receipt_puts_a_keyed_member_back_on_the_distribution_list() {
        let fixture = GroupSendFixture::new().await;
        let group_str = fixture.group.to_string();
        fixture.send_text("cold send").await;

        let group_info = fixture
            .client
            .get_group_cache()
            .get(&fixture.group)
            .await
            .expect("group metadata");
        let warm = fixture
            .client
            .resolve_skdm_targets_memoized(
                &fixture.group,
                &group_str,
                &group_info,
                &fixture.own_sending,
            )
            .await
            .expect("device resolution is cache-backed here")
            .1;
        assert!(
            warm.is_empty(),
            "after a cold send every member holds the key"
        );

        // What handle_retry_receipt does for a member that could not decrypt.
        let member = fixture.member.clone();
        fixture
            .client
            .mark_forget_sender_key(&group_str, std::slice::from_ref(&member))
            .await
            .expect("marking a member cold must succeed");

        let needs = fixture
            .client
            .resolve_skdm_targets_memoized(
                &fixture.group,
                &group_str,
                &group_info,
                &fixture.own_sending,
            )
            .await
            .expect("device resolution is cache-backed here")
            .1;
        assert!(
            needs.contains(&member),
            "the member that spoke must be back on the distribution list"
        );
    }

    #[tokio::test]
    async fn group_send_rejected_before_any_effect_when_audience_capacity_is_full() {
        let fixture = GroupSendFixture::new().await;
        let mut permits = Vec::new();
        for i in 0..crate::retry::AUDIENCE_PERMIT_MAX_COUNT {
            permits.push(
                fixture
                    .client
                    .reserve_audience_permit(&fixture.group, &format!("FILL{i}"), 1)
                    .unwrap(),
            );
        }
        let error = fixture
            .client
            .send_message(fixture.group.clone(), wa::Message::text("blocked"))
            .await
            .expect_err("saturated audience capacity must reject before sending");
        assert!(
            matches!(error, SendError::AudienceCapacity(_)),
            "expected the typed capacity variant, got: {error:?}"
        );
        assert_eq!(
            fixture.transport.sent_count(),
            0,
            "nothing reached the wire"
        );
        drop(permits);
        fixture.send_text("fits now").await;
        assert!(fixture.transport.sent_count() > 0);
    }

    /// Cold variant of the capacity gate: with no group routing
    /// cached, saturation must still reject before routing runs, so
    /// no metadata query reaches the wire.
    #[tokio::test]
    async fn cold_group_send_rejected_before_routing_when_audience_capacity_is_full() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetAccount(Some(peer_test_account_proto())))
            .await;
        let own: Jid = "5511000000001@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000001@lid".parse().unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(own)))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(own_lid)))
            .await;
        let group: Jid = "120363000000000042@g.us".parse().unwrap();
        let mut permits = Vec::new();
        for i in 0..crate::retry::AUDIENCE_PERMIT_MAX_COUNT {
            permits.push(
                client
                    .reserve_audience_permit(&group, &format!("COLDFILL{i}"), 1)
                    .unwrap(),
            );
        }
        let error = client
            .send_message(group, wa::Message::text("blocked cold"))
            .await
            .expect_err("saturated audience capacity must reject before routing");
        assert!(
            matches!(error, SendError::AudienceCapacity(_)),
            "expected the typed capacity variant, got: {error:?}"
        );
        assert_eq!(
            transport.sent_count(),
            0,
            "routing must not run before the atomic reservation"
        );
        drop(permits);
    }

    #[tokio::test]
    async fn scheduled_group_publish_binds_audience_and_resends() {
        use crate::ScheduledAcknowledgement;
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let fixture = GroupSendFixture::new().await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = &fixture.client;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [
                    (web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into()),
                    (
                        web::SCHEDULED_MESSAGES_WINDOW_DURATION_MIN_SECONDS.code,
                        "5".into(),
                    ),
                    (
                        web::SCHEDULED_MESSAGES_WINDOW_DURATION_MAX_SECONDS.code,
                        "20".into(),
                    ),
                ]
                .into_iter(),
            )
            .await;
        let scheduled_at = client.runtime.wall_time_secs_u64() + 10;
        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("future group"),
                scheduled_at,
            )
            .unwrap();
        let capture =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").with_child("meta"));
        let (result, stanza) = tokio::join!(prepared.publish(), async {
            let stanza = tokio::time::timeout(Duration::from_secs(3), capture)
                .await
                .unwrap()
                .unwrap();
            let id = stanza.attrs().optional_string("id").unwrap().into_owned();
            let phash = stanza
                .attrs()
                .optional_string("phash")
                .expect("group stanza carries a phash")
                .into_owned();
            assert!(fixture.deliver_ack(&id, Some(phash.as_str())).await);
            (id, stanza)
        });
        let result = result.unwrap();
        assert_eq!(result.acknowledgement, ScheduledAcknowledgement::Accepted);
        let (id, _stanza) = stanza;

        assert!(client.wait_for_audience_commit(&fixture.group, &id).await);
        let bytes = client
            .recent_message_bytes(&fixture.group, &id)
            .await
            .unwrap();
        let record = crate::client::RetryRecord::decode(&bytes).unwrap();
        assert!(
            record
                .scheduled
                .is_some_and(|retry| retry.scheduled_at == i64::try_from(scheduled_at).unwrap()),
            "scheduled classification survives the audience binding"
        );

        let retry = capture_message_retry(client, &fixture.group, &fixture.member, &id).await;
        assert!(retry.get_optional_child("enc").is_some());
    }

    /// Second publish to the same group is warm and distributes to
    /// no new device, so no SKDM marking record exists. Audience
    /// admission is independent of that marking: the agreeing ack
    /// must still bind the confirmed record and serve the resend.
    #[tokio::test]
    async fn scheduled_warm_publish_binds_audience_and_resends() {
        use crate::ScheduledAcknowledgement;
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let fixture = GroupSendFixture::new().await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = &fixture.client;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [
                    (web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into()),
                    (
                        web::SCHEDULED_MESSAGES_PHOTO_VIDEO_SENDER_ENABLED.code,
                        "true".into(),
                    ),
                    (
                        web::SCHEDULED_MESSAGES_WINDOW_DURATION_MIN_SECONDS.code,
                        "5".into(),
                    ),
                    (
                        web::SCHEDULED_MESSAGES_WINDOW_DURATION_MAX_SECONDS.code,
                        "20".into(),
                    ),
                ]
                .into_iter(),
            )
            .await;

        // The second publish is acked without a phash: acceptance
        // alone must bind, as on the ordinary group path.
        for (text, offset, ack_phash) in
            [("first future", 10u64, true), ("second future", 12, false)]
        {
            let scheduled_at = client.runtime.wall_time_secs_u64() + offset;
            let mut prepared = client
                .scheduled()
                .prepare(fixture.group.clone(), wa::Message::text(text), scheduled_at)
                .unwrap();
            let capture = client
                .wait_for_sent_node(crate::client::NodeFilter::tag("message").with_child("meta"));
            let (result, stanza) = tokio::join!(prepared.publish(), async {
                let stanza = tokio::time::timeout(Duration::from_secs(3), capture)
                    .await
                    .unwrap()
                    .unwrap();
                let id = stanza.attrs().optional_string("id").unwrap().into_owned();
                let phash = stanza
                    .attrs()
                    .optional_string("phash")
                    .expect("group stanza carries a phash")
                    .into_owned();
                assert!(
                    fixture
                        .deliver_ack(&id, ack_phash.then_some(phash.as_str()))
                        .await
                );
                (id, stanza)
            });
            let result = result.unwrap();
            assert_eq!(result.acknowledgement, ScheduledAcknowledgement::Accepted);
            let (id, _stanza) = stanza;
            assert!(
                client.wait_for_audience_commit(&fixture.group, &id).await,
                "publish {text} must bind audience evidence on its accepted ack"
            );
            let bytes = client
                .recent_message_bytes(&fixture.group, &id)
                .await
                .unwrap();
            assert!(
                crate::retry::strip_group_audience(&bytes).is_some(),
                "publish {text} record must carry the audience envelope"
            );
            let retry = capture_message_retry(client, &fixture.group, &fixture.member, &id).await;
            assert!(retry.get_optional_child("enc").is_some());
        }
    }

    /// Persistence-layer failure injection on the scheduled path:
    /// with both sent-message store methods failing, the agreeing
    /// ack still settles, the previously stored plain scheduled
    /// record survives byte identical with classification intact
    /// and no evidence attached, and capacity is released when
    /// the writer drops its permit. No envelope ever partially
    /// lands; denial happens at the authorization layer above.
    #[tokio::test]
    async fn scheduled_ack_write_failure_preserves_plain_record_and_denies_resend() {
        use crate::ScheduledAcknowledgement;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let fail = Arc::new(AtomicBool::new(false));
        let (mut probe, _dropped) = crate::store::release::tests::ProbeBackend::new();
        probe.fail_before_method = Some(("store_sent_message", Arc::clone(&fail)));
        probe.fail_before_method_2 = Some(("store_scheduled_sent_message", Arc::clone(&fail)));
        let fixture = GroupSendFixture::with_probe_backend(
            Arc::new(probe) as Arc<dyn wacore::store::traits::Backend>
        )
        .await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = &fixture.client;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [
                    (web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into()),
                    (
                        web::SCHEDULED_MESSAGES_PHOTO_VIDEO_SENDER_ENABLED.code,
                        "true".into(),
                    ),
                    (
                        web::SCHEDULED_MESSAGES_WINDOW_DURATION_MIN_SECONDS.code,
                        "5".into(),
                    ),
                    (
                        web::SCHEDULED_MESSAGES_WINDOW_DURATION_MAX_SECONDS.code,
                        "20".into(),
                    ),
                ]
                .into_iter(),
            )
            .await;
        let scheduled_at = client.runtime.wall_time_secs_u64() + 10;
        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("future group"),
                scheduled_at,
            )
            .unwrap();
        let capture =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").with_child("meta"));
        let (result, stanza) = tokio::join!(prepared.publish(), async {
            let stanza = tokio::time::timeout(Duration::from_secs(3), capture)
                .await
                .unwrap()
                .unwrap();
            let id = stanza.attrs().optional_string("id").unwrap().into_owned();
            let phash = stanza
                .attrs()
                .optional_string("phash")
                .expect("group stanza carries a phash")
                .into_owned();
            let plain_before = client
                .recent_message_bytes(&fixture.group, &id)
                .await
                .expect("the plain scheduled row exists before settlement");
            assert!(
                crate::retry::strip_group_audience(&plain_before).is_none(),
                "the pre-ack scheduled row is the plain unit"
            );
            fail.store(true, Ordering::SeqCst);
            assert!(fixture.deliver_ack(&id, Some(phash.as_str())).await);
            (id, plain_before)
        });
        let result = result.unwrap();
        assert_eq!(
            result.acknowledgement,
            ScheduledAcknowledgement::Accepted,
            "settlement does not depend on the complementary write"
        );
        let (id, plain_before) = stanza;

        // The writer attempts the envelope write, fails, and drops
        // its permit; poll the registry transition to completion.
        let mut released = false;
        for _ in 0..1000 {
            if !client.has_audience_commit(&fixture.group, &id) {
                released = true;
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(released, "the failed writer must release its permit");
        assert!(
            client
                .reserve_audience_permit(&fixture.group, "AFTERFAIL", 1)
                .is_ok(),
            "capacity is available again after the failed write"
        );

        let bytes_after = client
            .recent_message_bytes(&fixture.group, &id)
            .await
            .expect("the plain scheduled row survives the failed envelope write");
        assert_eq!(
            bytes_after, plain_before,
            "the valid record is preserved byte identical, never torn"
        );
        assert!(crate::retry::strip_group_audience(&bytes_after).is_none());

        // Persistence-layer state after the failed complementary
        // write: the lookup still finds the plain scheduled record
        // with classification intact and no audience evidence, so
        // the authorization gate above this layer denies external
        // resends for it (covered by the denial controls).
        let (record, _) = client
            .lookup_retry_record(&fixture.group, &id, false)
            .await
            .expect("the plain scheduled record remains");
        assert!(record.audience_envelope.is_none());
        assert!(record.scheduled.is_some());
    }

    #[tokio::test]
    async fn borrowed_id_edit_leaves_bound_original_record_untouched() {
        let fixture = GroupSendFixture::new().await;
        let original = fixture
            .client
            .send_message(fixture.group.clone(), wa::Message::text("original"))
            .await
            .unwrap();
        let stanza0 = fixture.stanza(0).await;
        let phash = attr_value(&stanza0, "phash").expect("group stanza carries a phash");
        assert!(
            fixture
                .deliver_ack(original.message_id.as_str(), Some(phash.as_str()))
                .await
        );
        assert!(
            fixture
                .client
                .wait_for_audience_commit(&fixture.group, original.message_id.as_str())
                .await
        );
        let before = fixture
            .client
            .recent_message_bytes(&fixture.group, original.message_id.as_str())
            .await
            .unwrap();
        assert!(crate::retry::strip_group_audience(&before).is_some());

        // The fixture's routing snapshot predates the community-announce
        // flag, so an edit would re-query group metadata over IQ; a settled
        // client holds the answer warm. Seed it before editing.
        let mut routing = (*fixture
            .client
            .get_group_cache()
            .get(&fixture.group)
            .await
            .expect("fixture seeds group routing"))
        .clone();
        routing.is_community_announce = Some(false);
        fixture
            .client
            .get_group_cache()
            .insert(fixture.group.clone(), Arc::new(routing))
            .await;

        fixture
            .client
            .edit_message(
                EditRequest::new(original.message_ref().unwrap(), wa::Message::text("edited"))
                    .with_options(
                        EditOptions::default()
                            .with_stanza_id(crate::StanzaId::from_message_id(&original.message_id)),
                    ),
            )
            .await
            .unwrap();

        let after = fixture
            .client
            .recent_message_bytes(&fixture.group, original.message_id.as_str())
            .await
            .unwrap();
        assert_eq!(
            before, after,
            "borrowed edit must not rewrite the original unit"
        );
    }

    /// The server answers a group send with its own view of the participant
    /// device set, and disagreement is the only signal a bot gets that its
    /// member list is stale without anyone in the group speaking first.
    /// `WAWebSendGroupSkmsgJob` reads `phash` off the ack and, on a mismatch,
    /// re-queries the group and resends to the devices it had missed; the group
    /// branch here dropped the ack's phash on the floor, so
    /// `handle_phash_mismatch`'s group half could never run.
    #[tokio::test]
    async fn a_group_send_registers_its_phash_ack_waiter() {
        let fixture = GroupSendFixture::new().await;
        let message_id = "GROUPPHASHWAITER1";
        fixture.send_with_id(message_id).await;

        let stanza = fixture.stanza(0).await;
        let on_wire = attr_value(&stanza, "phash").expect("groups carry a phash on every send");

        let mut waiters = fixture.client.response_waiters_guard();
        let waiter = waiters
            .remove(message_id)
            .expect("a group send must wait on the ack's phash");
        match waiter {
            crate::client::ResponseWaiter::GroupPhash(waiter, _) => {
                assert_eq!(
                    waiter.expected.as_str(),
                    on_wire,
                    "the waiter must expect exactly what went on the wire"
                );
                assert_eq!(waiter.jid, fixture.group);
                assert!(
                    waiter.invalidate_group_cache,
                    "a disagreeing server also means our participant list is stale"
                );
            }
            _ => panic!("a group send registers a phash waiter, not an IQ waiter"),
        }
    }

    /// Refresh preserves the last usable metadata snapshot until its replacement arrives.
    #[tokio::test]
    async fn a_disagreeing_ack_phash_re_queries_the_group() {
        let fixture = GroupSendFixture::new().await;
        let message_id = "GROUPPHASHMISMATCH1";
        fixture.send_with_id(message_id).await;
        assert!(
            fixture
                .client
                .get_group_cache()
                .get(&fixture.group)
                .await
                .is_some(),
            "the send warmed the group snapshot"
        );

        assert!(
            fixture
                .deliver_ack(message_id, Some("2:notwhatwesent"))
                .await,
            "the send's waiter must claim its own ack"
        );

        fixture
            .next_iq_id_with_xmlns(1, "w:g2")
            .await
            .expect("a disagreeing phash must refresh group metadata");
        assert!(
            fixture
                .client
                .get_group_cache()
                .get(&fixture.group)
                .await
                .is_some(),
            "the previous snapshot remains usable until refresh succeeds"
        );
    }

    /// A member the stanza addressed may ask again whatever the
    /// ack's phash said: acceptance binds the addressed devices,
    /// and a disagreeing phash only starts the repair for the
    /// devices the stanza missed. The second receipt pins that
    /// serving one retry does not consume the record.
    async fn resent_after_ack_phash(phash: impl FnOnce(String) -> Option<String>) {
        let fixture = GroupSendFixture::new().await;
        let sent = fixture
            .client
            .send_message(fixture.group.clone(), wa::Message::text("hello"))
            .await
            .unwrap();
        let id = sent.message_id.as_str().to_owned();
        let stanza = fixture.stanza(0).await;
        let ours = attr_value(&stanza, "phash").expect("group stanza carries a phash");
        assert!(fixture.deliver_ack(&id, phash(ours).as_deref()).await);
        assert!(
            fixture
                .client
                .wait_for_audience_commit(&fixture.group, &id)
                .await,
            "an accepted ack binds the addressed devices"
        );
        for _ in 0..2 {
            let retry =
                capture_message_retry(&fixture.client, &fixture.group, &fixture.member, &id).await;
            assert!(retry.get_optional_child("enc").is_some());
        }
    }

    #[tokio::test]
    async fn a_retry_is_served_after_an_agreeing_ack() {
        resent_after_ack_phash(Some).await;
    }

    #[tokio::test]
    async fn a_retry_is_served_after_an_ack_without_a_phash() {
        resent_after_ack_phash(|_| None).await;
    }

    #[tokio::test]
    async fn a_retry_is_served_after_a_disagreeing_ack() {
        resent_after_ack_phash(|_| Some("2:AAAAAAAA".to_owned())).await;
    }

    /// The repair has to act on the membership the server returns, not on the
    /// snapshot that produced the divergence. The task is scheduled after the
    /// metadata invalidation and reads the list authoritatively, so a member the
    /// warm snapshot never had is still asked about.
    #[tokio::test]
    async fn a_group_resync_asks_about_a_member_the_stale_snapshot_lacked() {
        use wacore_binary::builder::NodeBuilder;

        let fixture = GroupSendFixture::new().await;
        fixture.send_text("warm the stale snapshot").await;
        let newcomer: Jid = "5511000000099@s.whatsapp.net".parse().unwrap();
        let frames_before = fixture.transport.sent_count();

        let client = Arc::clone(&fixture.client);
        let group = fixture.group.clone();
        let handler = tokio::spawn(async move {
            client
                .handle_phash_mismatch(&group, "2:a", "2:b", true, None)
                .await
        });

        // The group query the task issues, answered with a participant list the
        // warm snapshot does not contain.
        let request_id = fixture
            .next_iq_id_with_xmlns(frames_before, "w:g2")
            .await
            .expect("the repair must query the group before touching devices");
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", request_id.clone())
            .attr("from", fixture.group.to_string())
            .children([NodeBuilder::new("group")
                .attr("id", fixture.group.to_string())
                .attr("subject", "Test Group")
                .children([
                    NodeBuilder::new("participant")
                        .attr("jid", fixture.member.to_string())
                        .build(),
                    NodeBuilder::new("participant")
                        .attr("jid", newcomer.to_string())
                        .build(),
                ])
                .build()])
            .build();
        crate::test_utils::answer_iq(&fixture.client, &request_id, &response).await;

        let usync_id = fixture
            .next_iq_id_with_xmlns(frames_before, "usync")
            .await
            .expect("the refreshed membership must reach a device query");
        let mut asked = Vec::new();
        for index in frames_before..fixture.transport.sent_count() {
            let node = crate::test_utils::decode_sent_iq(&fixture.transport, index).await;
            let node = node.get();
            if node.attrs().optional_string("id").as_deref() != Some(usync_id.as_str()) {
                continue;
            }
            let Some(list) = node
                .get_optional_child("usync")
                .and_then(|usync| usync.get_optional_child("list"))
            else {
                continue;
            };
            for user in list.children().into_iter().flatten() {
                if let Some(jid) = user.attrs().optional_jid("jid") {
                    asked.push(jid);
                }
            }
        }

        assert!(
            asked.iter().any(|jid| jid.user == newcomer.user),
            "the device query must cover the member the server just returned: {asked:?}"
        );
        handler.await.expect("the handler completes");
    }

    /// In a LID group the delta must resolve through the refreshed
    /// membership's maps: a bare participant list has an empty map, so LID
    /// members would be queried by raw LID while PN-keyed answers could not
    /// convert back, and the namespace mismatch would empty the delta.
    ///
    /// The mocked usync answers like the real server: phone queries get the
    /// device list, LID queries get an error. A repair that asks by LID
    /// therefore resolves nothing and emits nothing.
    #[tokio::test]
    async fn a_lid_group_repair_finds_a_missed_device_through_the_maps() {
        use std::collections::HashMap;
        use wacore::client::context::GroupRoutingInfo;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        use wacore_binary::builder::NodeBuilder;
        use waproto::protobuf::Message as _;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetAccount(Some(peer_test_account_proto())))
            .await;
        let own: Jid = "5511000000001@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "100000000000001@lid".parse().unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(own.clone())))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(own_lid.clone())))
            .await;
        let member: Jid = "20000000000010@lid".parse().unwrap();
        let member_pn: Jid = "5511000000010@s.whatsapp.net".parse().unwrap();
        for user in [&own, &own_lid, &member, &member_pn] {
            crate::test_utils::seed_adv_primary(&client, user).await;
        }
        client
            .add_lid_pn_mapping(
                &member.user,
                &member_pn.user,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .unwrap();
        let group: Jid = "120363000000000042@g.us".parse().unwrap();
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::with_lid_to_pn_map(
                    vec![member.clone()],
                    AddressingMode::Lid,
                    HashMap::from([(member.user.clone(), member_pn.clone())]),
                )),
            )
            .await;
        client
            .device_registry_cache
            .raw_insert_for_tests(
                Arc::from(member_pn.user.as_str()),
                Arc::new(DeviceListRecord {
                    user: member_pn.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                }),
            )
            .await;
        // Our own record under the LID key, so neither the send nor the
        // repair spends a usync on ourselves; the member is the only miss.
        client
            .device_registry_cache
            .raw_insert_for_tests(
                Arc::from(own_lid.user.as_str()),
                Arc::new(DeviceListRecord {
                    user: own_lid.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                }),
            )
            .await;
        crate::test_support::seed_peer_session_with_identity(
            &client,
            &member.with_device(0),
            Some(crate::test_utils::adv_test_account().clone().into()),
        )
        .await
        .unwrap();
        client
            .send_message_with_options(
                group.clone(),
                wa::Message::text("hi"),
                SendOptions::default()
                    .with_message_id(crate::MessageId::new("LIDREPAIR1").unwrap()),
            )
            .await
            .expect("group text send should reach the wire");
        let Some(crate::client::ResponseWaiter::GroupPhash(_, snapshot)) =
            client.response_waiters_guard().remove("LIDREPAIR1")
        else {
            panic!("group waiter missing");
        };
        // The divergence: the member linked a companion the registry never
        // saw, and the registry itself is empty again, so the repair must go
        // back to the wire for it.
        let mut missed = member.clone();
        missed.device = 2;
        crate::test_utils::seed_peer_session(&client, &missed).await;
        let guard = client.device_topology.lock_registry().await;
        client
            .device_registry_cache
            .invalidate(&guard, member_pn.user.as_str())
            .await;
        drop(guard);
        let generation = client
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let refresh = client
            .pending_group_device_resync
            .refresh(generation, &group);
        *refresh.lock().await = Some(true);
        let before = transport.sent_count();
        let fallback = snapshot.retry_payload.clone();
        let repair = tokio::spawn({
            let client = Arc::clone(&client);
            let group = group.clone();
            async move {
                client
                    .repair_group_message(
                        &group,
                        "LIDREPAIR1",
                        *snapshot,
                        fallback,
                        generation,
                        None,
                    )
                    .await
            }
        });
        // Answer the repair's usync the way the server would: PN queries get
        // the new companion, LID queries fail.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut answered = false;
        while !answered {
            for index in before..transport.sent_count() {
                let owned = crate::test_utils::decode_sent_iq(&transport, index).await;
                let frame = owned.get();
                if frame.attrs().optional_string("xmlns").as_deref() != Some("usync") {
                    continue;
                }
                let id = frame.attrs().optional_string("id").unwrap().to_string();
                let asked: Vec<Jid> = frame
                    .get_optional_child("usync")
                    .and_then(|usync| usync.get_optional_child("list"))
                    .into_iter()
                    .flat_map(|list| list.children().into_iter().flatten())
                    .filter_map(|user| user.attrs().optional_jid("jid"))
                    .collect();
                assert!(
                    !asked.is_empty(),
                    "the repair must ask about the member: {asked:?}"
                );
                // Companions without a signed key-index-list are dropped, so
                // the answer carries one with device 2 valid.
                let index = {
                    let mut proto = wa::ADVKeyIndexList::default();
                    proto.raw_id = Some(1);
                    proto.timestamp = Some(1000);
                    proto.current_index = Some(2);
                    proto.valid_indexes = vec![0, 2];
                    proto
                };
                let signed = crate::test_utils::sign_adv_key_index(index.encode_to_vec());
                let answer = NodeBuilder::new("iq")
                    .attr("type", "result")
                    .attr("id", id.clone())
                    .children([NodeBuilder::new("usync")
                        .children([NodeBuilder::new("list")
                            .children(asked.iter().map(|asked| {
                                let user = NodeBuilder::new("user").attr("jid", asked);
                                if asked.is_lid() {
                                    user.children([NodeBuilder::new("devices")
                                        .children([NodeBuilder::new("error")
                                            .attr("code", "500")
                                            .build()])
                                        .build()])
                                        .build()
                                } else {
                                    user.children([NodeBuilder::new("devices")
                                        .children([
                                            NodeBuilder::new("device-list")
                                                .children([
                                                    NodeBuilder::new("device")
                                                        .attr("id", "0")
                                                        .build(),
                                                    NodeBuilder::new("device")
                                                        .attr("id", "2")
                                                        .attr("key-index", "2")
                                                        .build(),
                                                ])
                                                .build(),
                                            NodeBuilder::new("key-index-list")
                                                .attr("ts", "1000")
                                                .bytes(signed.clone().into_vec())
                                                .build(),
                                        ])
                                        .build()])
                                        .build()
                                }
                            }))
                            .build()])
                        .build()])
                    .build();
                crate::test_utils::answer_iq(&client, &id, &answer).await;
                answered = true;
                break;
            }
            if std::time::Instant::now() >= deadline {
                panic!("the repair never reached a device query");
            }
            tokio::task::yield_now().await;
        }
        repair.await.expect("repair task").expect("the repair runs");
        assert_eq!(
            transport.sent_count(),
            before + 2,
            "a missed LID companion must produce exactly one device query and one direct repair"
        );
        let owned = crate::test_utils::decode_sent_iq(&transport, before + 1).await;
        let node = owned.get();
        let participants = node.get_optional_child("participants").unwrap();
        let targets: Vec<_> = participants
            .children()
            .unwrap()
            .iter()
            .map(|child| child.attrs().optional_jid("jid").unwrap())
            .collect();
        assert_eq!(
            targets,
            vec![missed.clone()],
            "the delta keeps the original LID namespace: {targets:?}"
        );
    }

    /// The other half, and the reason the repair cannot storm: the members that
    /// already hold the key keep holding it, and their device rows stay put.
    /// `resendGroupMsg` sends only to the devices a refreshed fan-out newly
    /// reveals; it never calls `markForgetSenderKey`, and it never touches the
    /// device table (`<notification type="devices">` is what keeps that fresh).
    /// Doing either here would cost a full fan-out, or a full re-resolve, on
    /// every message for as long as the divergence lasts.
    ///
    /// Drives `handle_phash_mismatch` directly rather than through the ack: the
    /// ack path spawns it detached, and polling for one of its effects would
    /// read the tracker before a later step could touch it.
    #[tokio::test]
    async fn a_group_phash_mismatch_forgets_no_sender_key_and_no_device_row() {
        let fixture = GroupSendFixture::new().await;
        let group_str = fixture.group.to_string();
        fixture.send_text("cold send").await;

        let before = fixture.client.skdm_device_map(&group_str).await;
        assert_eq!(
            before.device_has_key(&fixture.member.user, 0),
            Some(true),
            "the cold send keyed this member"
        );

        fixture
            .client
            .handle_phash_mismatch(&fixture.group, "2:ours", "2:theirs", true, None)
            .await;

        let after = fixture.client.skdm_device_map(&group_str).await;
        assert_eq!(
            after.device_has_key(&fixture.member.user, 0),
            Some(true),
            "a mismatch must not forget a member that already holds the key: \
             clearing the tracker costs a full fan-out per message while the \
             divergence lasts"
        );
        assert!(
            fixture
                .client
                .get_devices_from_registry(&fixture.member)
                .await
                .is_some(),
            "nor may it drop device rows: a device notification owns that, and \
             dropping them costs a full re-resolve per message instead"
        );
    }

    /// An ack that agrees is the ordinary case and must cost nothing: no device
    /// rows dropped, no re-query, no redistribution.
    #[tokio::test]
    async fn an_agreeing_ack_phash_leaves_the_group_warm() {
        let fixture = GroupSendFixture::new().await;
        let group_str = fixture.group.to_string();
        let message_id = "GROUPPHASHMATCH1";
        fixture.send_with_id(message_id).await;
        let sent = fixture.stanza(0).await;
        let on_wire = attr_value(&sent, "phash").expect("groups carry a phash");

        assert!(
            fixture
                .deliver_ack(message_id, Some(on_wire.as_str()))
                .await,
            "the send's waiter must claim its own ack"
        );

        assert!(
            fixture
                .client
                .get_devices_from_registry(&fixture.member)
                .await
                .is_some(),
            "an agreeing server must not cost a device re-resolve"
        );
        let group_info = fixture
            .client
            .get_group_cache()
            .get(&fixture.group)
            .await
            .expect("group metadata");
        assert!(
            fixture
                .client
                .resolve_skdm_targets_memoized(
                    &fixture.group,
                    &group_str,
                    &group_info,
                    &fixture.own_sending,
                )
                .await
                .expect("device resolution is cache-backed here")
                .1
                .is_empty(),
            "an agreeing server must not cost a redistribution"
        );
    }

    /// Non-regression for the group whose members all resolve: the cold send
    /// hands the key to every device and marks every device, the warm send that
    /// follows distributes nothing, and both carry a phash.
    #[tokio::test]
    async fn a_group_whose_members_all_resolve_sends_and_marks_exactly_as_before() {
        let fixture = GroupSendFixture::new().await;
        fixture.send_text("cold send").await;
        fixture.send_text("warm send").await;

        let cold = fixture.stanza(0).await;
        let warm = fixture.stanza(1).await;
        assert_eq!(
            skdm_targets(&cold),
            Some(fixture.recipient_devices),
            "a cold send hands the key to every resolvable device"
        );
        assert_eq!(
            skdm_targets(&warm),
            None,
            "the warm send distributes nothing"
        );
        for stanza in [&cold, &warm] {
            assert!(
                attr_value(stanza, "phash").is_some_and(|phash| !phash.is_empty()),
                "groups carry a phash on every send"
            );
        }

        let map = fixture
            .client
            .skdm_device_map(&fixture.group.to_string())
            .await;
        for index in 0..fixture.recipient_devices {
            let user = format!("55110000{:05}", 10 + index);
            assert_eq!(
                map.device_has_key(&user, 0),
                Some(true),
                "{user} received its distribution and stays marked"
            );
        }
    }

    /// `edit`, `phash` and the `skmsg` payload are built by the group path
    /// itself, with or without a distribution list, so a revoke that hands out
    /// no sender key still carries the whole structure.
    #[tokio::test]
    async fn warm_admin_revoke_keeps_the_full_group_stanza_structure() {
        let fixture = GroupSendFixture::new().await;
        fixture.send_text("warm the group").await;
        fixture
            .revoke("3EB0FAKEREVOKED03", fixture.admin_revoke())
            .await;

        let revoke = fixture.stanza(1).await;
        assert_eq!(attr_value(&revoke, "edit").as_deref(), Some("8"));
        assert!(
            attr_value(&revoke, "phash").is_some_and(|phash| !phash.is_empty()),
            "groups carry a phash on every send, distribution or not"
        );
        let enc = revoke
            .get()
            .get_optional_child_by_tag(&["enc"])
            .expect("the revoke payload itself is always one skmsg");
        assert_eq!(
            enc.get_attr("type")
                .map(|value| value.as_str().into_owned()),
            Some("skmsg".to_string())
        );
    }

    /// Neither revoke type forces distribution: both go out on the ordinary
    /// group path, like every other message.
    #[tokio::test]
    async fn no_revoke_type_forces_sender_key_redistribution() {
        let fixture = GroupSendFixture::new().await;
        fixture.send_text("warm the group").await;

        fixture
            .revoke("3EB0FAKEREVOKED04", RevokeType::Sender)
            .await;
        fixture
            .revoke("3EB0FAKEREVOKED05", fixture.admin_revoke())
            .await;

        let sender_revoke = fixture.stanza(1).await;
        let admin_revoke = fixture.stanza(2).await;
        assert_eq!(attr_value(&sender_revoke, "edit").as_deref(), Some("7"));
        assert_eq!(attr_value(&admin_revoke, "edit").as_deref(), Some("8"));
        assert_eq!(skdm_targets(&sender_revoke), None);
        assert_eq!(skdm_targets(&admin_revoke), None);
    }

    #[test]
    fn test_sender_revoke_message_key_structure() {
        // Sender revoke (edit="7"): from_me=true, participant=None
        // The sender is identified by from_me=true, no participant field needed
        let to = Jid::from_str("120363040237990503@g.us").unwrap();
        let message_id = "3EB0ABC123".to_string();

        let (from_me, participant, edit_attr) = match RevokeType::Sender {
            RevokeType::Sender => (true, None, EditAttribute::SenderRevoke),
            RevokeType::Admin { original_sender } => (
                false,
                Some(original_sender.to_non_ad_string()),
                EditAttribute::AdminRevoke,
            ),
        };

        assert!(from_me, "Sender revoke must have from_me=true");
        assert!(
            participant.is_none(),
            "Sender revoke must NOT set participant"
        );
        assert_eq!(edit_attr.to_string_val(), "7");

        let revoke_message = build_revoke_message(&to, from_me, message_id.clone(), participant);

        let proto_msg = revoke_message.protocol_message.into_option().unwrap();
        let key = proto_msg.key.into_option().unwrap();
        assert_eq!(key.from_me, Some(true));
        assert_eq!(key.participant, None);
        assert_eq!(key.id, Some(message_id));
    }

    #[test]
    fn test_admin_revoke_message_key_structure() {
        // Admin revoke (edit="8"): from_me=false, participant=original_sender
        // The participant field identifies whose message is being deleted
        let to = Jid::from_str("120363040237990503@g.us").unwrap();
        let message_id = "3EB0ABC123".to_string();
        let original_sender = Jid::from_str("236395184570386:22@lid").unwrap();

        let revoke_type = RevokeType::Admin {
            original_sender: original_sender.clone(),
        };
        let (from_me, participant, edit_attr) = match revoke_type {
            RevokeType::Sender => (true, None, EditAttribute::SenderRevoke),
            RevokeType::Admin { original_sender } => (
                false,
                Some(original_sender.to_non_ad_string()),
                EditAttribute::AdminRevoke,
            ),
        };

        assert!(!from_me, "Admin revoke must have from_me=false");
        assert!(
            participant.is_some(),
            "Admin revoke MUST set participant to original sender"
        );
        assert_eq!(edit_attr.to_string_val(), "8");

        let revoke_message =
            build_revoke_message(&to, from_me, message_id.clone(), participant.clone());

        let proto_msg = revoke_message.protocol_message.into_option().unwrap();
        let key = proto_msg.key.into_option().unwrap();
        assert_eq!(key.from_me, Some(false));
        // Participant should be the original sender with device number stripped
        assert_eq!(key.participant, Some("236395184570386@lid".to_string()));
        assert_eq!(key.id, Some(message_id));
    }

    #[test]
    fn test_build_revoke_and_edit_preserve_agent_while_stripping_device() {
        let bot_with_device: Jid = "12345.2:1@bot".parse().unwrap();
        let bot_without_device: Jid = "12345.2@bot".parse().unwrap();

        for jid in [&bot_with_device, &bot_without_device] {
            let revoke = build_revoke_message(jid, true, "MSG-ID".to_string(), None);
            let key = revoke
                .protocol_message
                .into_option()
                .unwrap()
                .key
                .into_option()
                .unwrap();
            assert_eq!(key.remote_jid.as_deref(), Some("12345.2@bot"));

            let mut edit_content = wa::Message::default();
            edit_content.conversation = Some("edited".to_string());
            let edit = build_edit_message(
                jid,
                "MSG-ID".to_string(),
                None,
                Box::new(edit_content),
                1000,
            );
            let key = edit
                .protocol_message
                .into_option()
                .unwrap()
                .key
                .into_option()
                .unwrap();
            assert_eq!(key.remote_jid.as_deref(), Some("12345.2@bot"));
        }
    }

    // Fictitious JIDs (not real PII):
    //   own PN user = "5500000000000"
    //   own LID user = "111111111111111"
    //   other LID user = "222222222222222"
    const SELF_PN: &str = "5500000000000";
    const SELF_LID: &str = "111111111111111";
    const SELF_DEVICE: u16 = 7;
    const OTHER_LID: &str = "222222222222222";
    const OTHER_PN: &str = "5500000000001";

    #[test]
    fn self_dm_lid_recipient_matches_own_lid() {
        let own_pn = Jid::pn_device(SELF_PN, SELF_DEVICE);
        let own_lid = Jid::lid_device(SELF_LID, SELF_DEVICE);
        let recipient = Jid::lid(SELF_LID);

        assert!(is_self_dm_recipient(&recipient, &own_pn, Some(&own_lid)));
    }

    #[test]
    fn self_dm_pn_recipient_matches_own_pn() {
        // Self-DM addressed in PN namespace (no LID mapping resolved yet).
        let own_pn = Jid::pn_device(SELF_PN, SELF_DEVICE);
        let own_lid = Jid::lid_device(SELF_LID, SELF_DEVICE);
        let recipient = Jid::pn(SELF_PN);

        assert!(is_self_dm_recipient(&recipient, &own_pn, Some(&own_lid)));
    }

    #[test]
    fn self_dm_pn_recipient_self_dm_even_without_own_lid() {
        // PN-keyed self-detection does not require an own_lid to be known.
        let own_pn = Jid::pn_device(SELF_PN, SELF_DEVICE);
        let recipient = Jid::pn(SELF_PN);

        assert!(is_self_dm_recipient(&recipient, &own_pn, None));
    }

    /// A note to self addressed in the legacy spelling is still a note to self.
    /// Read as a third party it takes the recipient path and asks the server
    /// for our own pre-key bundles, which is the shape the reporter of #1361
    /// saw on every failing send. Nothing here special-cases the spelling any
    /// more: parsing resolves it to the phone namespace, and this asserts the
    /// resolution actually reaches the check.
    #[test]
    fn self_dm_legacy_recipient_matches_own_pn() {
        let own_pn = Jid::pn_device(SELF_PN, SELF_DEVICE);
        let own_lid = Jid::lid_device(SELF_LID, SELF_DEVICE);
        let recipient: Jid = format!("{SELF_PN}@c.us").parse().unwrap();

        assert_eq!(recipient.server, Server::Pn);
        assert!(is_self_dm_recipient(&recipient, &own_pn, Some(&own_lid)));
    }

    #[test]
    fn non_self_legacy_recipient_is_not_self_dm() {
        let own_pn = Jid::pn_device(SELF_PN, SELF_DEVICE);
        let recipient: Jid = format!("{OTHER_PN}@c.us").parse().unwrap();

        assert!(!is_self_dm_recipient(&recipient, &own_pn, None));
    }

    #[test]
    fn non_self_lid_recipient_is_not_self_dm() {
        let own_pn = Jid::pn_device(SELF_PN, SELF_DEVICE);
        let own_lid = Jid::lid_device(SELF_LID, SELF_DEVICE);
        let recipient = Jid::lid(OTHER_LID);

        assert!(!is_self_dm_recipient(&recipient, &own_pn, Some(&own_lid)));
    }

    #[test]
    fn lid_recipient_without_own_lid_is_not_self_dm() {
        // WAWebUserPrefsMeUser.isMeAccount keys on isSameAccountAndAddressingMode;
        // PN-string equality across namespaces must NOT trigger.
        let own_pn = Jid::pn_device(SELF_PN, SELF_DEVICE);
        let recipient = Jid::lid(SELF_PN);

        assert!(!is_self_dm_recipient(&recipient, &own_pn, None));
    }

    #[test]
    fn group_or_broadcast_recipient_is_not_self_dm() {
        // Defensive: only PN/LID DMs ever take the self-DM short-circuit.
        let own_pn = Jid::pn_device(SELF_PN, SELF_DEVICE);
        let own_lid = Jid::lid_device(SELF_LID, SELF_DEVICE);

        assert!(!is_self_dm_recipient(
            &Jid::group("120363000000000000"),
            &own_pn,
            Some(&own_lid),
        ));
        assert!(!is_self_dm_recipient(
            &Jid::status_broadcast(),
            &own_pn,
            Some(&own_lid),
        ));
    }

    #[test]
    fn self_dm_with_no_recipient_cache_still_appends_own_devices() {
        // Edge case raised in PR review: if `recipient_cached` ends up `None`
        // (cache eviction + warmup failed), the self-DM short-circuit must
        // still let `own_cached` populate the fanout. Otherwise the bare-JID
        // fallback drops every companion device.
        let own_pn = Jid::pn_device(SELF_PN, SELF_DEVICE);
        let own_lid = Jid::lid_device(SELF_LID, SELF_DEVICE);
        let recipient_bare = Jid::lid(SELF_LID);
        assert!(is_self_dm_recipient(
            &recipient_bare,
            &own_pn,
            Some(&own_lid)
        ));

        let recipient_cached: Option<Vec<Jid>> = None;
        let own_cached_pn: Vec<Jid> = [0u16, 3, SELF_DEVICE]
            .into_iter()
            .map(|d| Jid::pn_device(SELF_PN, d))
            .collect();

        // Mirrors the call-site logic: we keep own_cached when recipient_cached is None
        // even in a self-DM.
        let keep_own = recipient_cached.is_none();
        assert!(keep_own);

        let mut all_dm_jids = match recipient_cached {
            Some(devices) => devices,
            None => vec![recipient_bare],
        };
        if keep_own {
            all_dm_jids.extend(own_cached_pn.iter().cloned());
        }
        all_dm_jids.retain(|j| {
            let is_sender = (j.is_same_user_as(&own_pn) && j.device == own_pn.device)
                || (j.is_same_user_as(&own_lid) && j.device == own_lid.device);
            !is_sender
        });
        wacore::types::jid::sort_dedup_by_device(&mut all_dm_jids);

        // Must contain the bare LID plus the two non-sender PN companion devices.
        assert!(
            all_dm_jids.iter().any(|j| j.is_lid()),
            "bare recipient LID must remain"
        );
        assert_eq!(
            all_dm_jids.iter().filter(|j| j.is_pn()).count(),
            2,
            "companion PN devices must survive when recipient_cached is None"
        );
    }

    #[test]
    fn old_merge_produced_lid_pn_duplicates_for_self_dm() {
        // Pinning regression: the OLD merge path (recipient_cached LID ++
        // own_cached PN, then sort_dedup_by_device) left every device listed
        // twice for a self-DM, which the server rejects with ack error="400".
        let own_pn = Jid::pn_device(SELF_PN, SELF_DEVICE);
        let own_lid = Jid::lid_device(SELF_LID, SELF_DEVICE);
        let recipient_bare = Jid::lid(SELF_LID);

        let devices = [0u16, 3, 5, SELF_DEVICE];
        let recipient_cached: Vec<Jid> = devices
            .iter()
            .map(|&d| Jid::lid_device(SELF_LID, d))
            .collect();
        let own_cached: Vec<Jid> = devices
            .iter()
            .map(|&d| Jid::pn_device(SELF_PN, d))
            .collect();

        let retain_non_sender = |j: &Jid| {
            let is_sender = (j.is_same_user_as(&own_pn) && j.device == own_pn.device)
                || (j.is_same_user_as(&own_lid) && j.device == own_lid.device);
            !is_sender
        };

        let mut buggy = recipient_cached.clone();
        buggy.extend(own_cached.clone());
        buggy.retain(retain_non_sender);
        wacore::types::jid::sort_dedup_by_device(&mut buggy);
        assert_eq!(buggy.len(), (devices.len() - 1) * 2);

        assert!(is_self_dm_recipient(
            &recipient_bare,
            &own_pn,
            Some(&own_lid)
        ));

        let mut fixed = recipient_cached;
        fixed.retain(retain_non_sender);
        wacore::types::jid::sort_dedup_by_device(&mut fixed);
        assert_eq!(fixed.len(), devices.len() - 1);
        for j in &fixed {
            assert!(j.is_lid());
        }
    }

    #[test]
    fn test_admin_revoke_preserves_lid_format() {
        // LID JIDs must NOT be converted to PN (phone number) format.
        // This was a bug that caused error 479 - the participant field must
        // preserve the original JID format exactly (with device stripped).
        let lid_sender = Jid::from_str("236395184570386:22@lid").unwrap();
        let participant_str = lid_sender.to_non_ad_string();

        // Must preserve @lid suffix, device number stripped
        assert_eq!(participant_str, "236395184570386@lid");
        assert!(
            participant_str.ends_with("@lid"),
            "LID participant must preserve @lid suffix"
        );
    }

    // SKDM Recipient Filtering Tests - validates DeviceKey-based filtering

    #[test]
    fn test_skdm_recipient_filtering_basic() {
        use std::collections::HashSet;

        let known_recipients: Vec<Jid> = [
            "1234567890:0@s.whatsapp.net",
            "1234567890:5@s.whatsapp.net",
            "9876543210:0@s.whatsapp.net",
        ]
        .into_iter()
        .map(|s| Jid::from_str(s).unwrap())
        .collect();

        let all_devices: Vec<Jid> = [
            "1234567890:0@s.whatsapp.net",
            "1234567890:5@s.whatsapp.net",
            "9876543210:0@s.whatsapp.net",
            "5555555555:0@s.whatsapp.net", // new
        ]
        .into_iter()
        .map(|s| Jid::from_str(s).unwrap())
        .collect();

        let known_set: HashSet<DeviceKey<'_>> =
            known_recipients.iter().map(|j| j.device_key()).collect();

        let new_devices: Vec<Jid> = all_devices
            .into_iter()
            .filter(|device| !known_set.contains(&device.device_key()))
            .collect();

        assert_eq!(new_devices.len(), 1);
        assert_eq!(new_devices[0].user, "5555555555");
    }

    #[test]
    fn test_skdm_recipient_filtering_lid_jids() {
        use std::collections::HashSet;

        let known_recipients: Vec<Jid> = [
            "236395184570386:91@lid",
            "129171292463295:0@lid",
            "45857667830004:14@lid",
        ]
        .into_iter()
        .map(|s| Jid::from_str(s).unwrap())
        .collect();

        let all_devices: Vec<Jid> = [
            "236395184570386:91@lid",
            "129171292463295:0@lid",
            "45857667830004:14@lid",
            "45857667830004:15@lid", // new
        ]
        .into_iter()
        .map(|s| Jid::from_str(s).unwrap())
        .collect();

        let known_set: HashSet<DeviceKey<'_>> =
            known_recipients.iter().map(|j| j.device_key()).collect();

        let new_devices: Vec<Jid> = all_devices
            .into_iter()
            .filter(|device| !known_set.contains(&device.device_key()))
            .collect();

        assert_eq!(new_devices.len(), 1);
        assert_eq!(new_devices[0].user, "45857667830004");
        assert_eq!(new_devices[0].device, 15);
    }

    #[test]
    fn test_skdm_recipient_filtering_all_known() {
        use std::collections::HashSet;

        let known_recipients: Vec<Jid> =
            ["1234567890:0@s.whatsapp.net", "1234567890:5@s.whatsapp.net"]
                .into_iter()
                .map(|s| Jid::from_str(s).unwrap())
                .collect();

        let all_devices: Vec<Jid> = ["1234567890:0@s.whatsapp.net", "1234567890:5@s.whatsapp.net"]
            .into_iter()
            .map(|s| Jid::from_str(s).unwrap())
            .collect();

        let known_set: HashSet<DeviceKey<'_>> =
            known_recipients.iter().map(|j| j.device_key()).collect();

        let new_devices: Vec<Jid> = all_devices
            .into_iter()
            .filter(|device| !known_set.contains(&device.device_key()))
            .collect();

        assert!(new_devices.is_empty());
    }

    #[test]
    fn test_skdm_recipient_filtering_all_new() {
        use std::collections::HashSet;

        let known_recipients: Vec<Jid> = vec![];

        let all_devices: Vec<Jid> = ["1234567890:0@s.whatsapp.net", "9876543210:0@s.whatsapp.net"]
            .into_iter()
            .map(|s| Jid::from_str(s).unwrap())
            .collect();

        let known_set: HashSet<DeviceKey<'_>> =
            known_recipients.iter().map(|j| j.device_key()).collect();

        let new_devices: Vec<Jid> = all_devices
            .clone()
            .into_iter()
            .filter(|device| !known_set.contains(&device.device_key()))
            .collect();

        assert_eq!(new_devices.len(), all_devices.len());
    }

    #[test]
    fn test_device_key_comparison() {
        // Jid parse/display normalizes :0 (omitted in Display, missing ':N' parses as device 0).
        // This test ensures DeviceKey comparisons work correctly under that normalization.
        let test_cases = [
            (
                "1234567890:0@s.whatsapp.net",
                "1234567890@s.whatsapp.net",
                true,
            ),
            (
                "1234567890:5@s.whatsapp.net",
                "1234567890:5@s.whatsapp.net",
                true,
            ),
            (
                "1234567890:5@s.whatsapp.net",
                "1234567890:6@s.whatsapp.net",
                false,
            ),
            ("236395184570386:91@lid", "236395184570386:91@lid", true),
            ("236395184570386:0@lid", "236395184570386@lid", true),
            ("user1@s.whatsapp.net", "user2@s.whatsapp.net", false),
        ];

        for (jid1_str, jid2_str, should_match) in test_cases {
            let jid1: Jid = jid1_str.parse().expect("should parse jid1");
            let jid2: Jid = jid2_str.parse().expect("should parse jid2");

            let key1 = jid1.device_key();
            let key2 = jid2.device_key();

            assert_eq!(
                key1 == key2,
                should_match,
                "DeviceKey comparison failed for '{}' vs '{}': expected match={}, got match={}",
                jid1_str,
                jid2_str,
                should_match,
                key1 == key2
            );

            assert_eq!(
                jid1.device_eq(&jid2),
                should_match,
                "device_eq failed for '{}' vs '{}'",
                jid1_str,
                jid2_str
            );
        }
    }

    #[test]
    fn empty_sender_key_device_map_marks_all_devices_for_skdm() {
        use crate::sender_key_device_cache::SenderKeyDeviceMap;

        let map = SenderKeyDeviceMap::from_db_rows(&[]);
        assert_eq!(map.device_has_key("271060335329480", 0), None);

        let all_resolved_devices: Vec<Jid> = [
            "271060335329480@lid",
            "77610646245392@lid",
            "276661023027320:5@lid",
        ]
        .into_iter()
        .map(|s| Jid::from_str(s).unwrap())
        .collect();

        let needs_skdm: Vec<&Jid> = all_resolved_devices
            .iter()
            .filter(|device| {
                !map.device_has_key(&device.user, device.device)
                    .unwrap_or(false)
                    || !map.device_has_key(&device.user, 0).unwrap_or(false)
            })
            .collect();

        assert_eq!(needs_skdm.len(), all_resolved_devices.len());
    }

    /// Fails if the empty-cache early-exit is reintroduced.
    #[tokio::test]
    async fn resolve_skdm_targets_distributes_when_cache_empty_but_devices_known() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        use wacore::types::message::AddressingMode;

        let client = crate::test_utils::create_test_client().await;
        let group_jid = "120363161500776365@g.us";
        let own_lid = Jid::from_str("193832511623409:13@lid").unwrap();

        let participant_users = ["271060335329480", "77610646245392", "276661023027320"];

        // Pre-populate so `resolve_devices` succeeds without a transport.
        for user in &participant_users {
            let record = DeviceListRecord {
                user: (*user).into(),
                devices: [DeviceInfo::new(0, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            };
            client
                .device_registry_cache
                .raw_insert_for_tests((*user).into(), Arc::new(record))
                .await;
        }

        let participants: Vec<Jid> = participant_users
            .iter()
            .map(|u| Jid::from_str(&format!("{u}@lid")).unwrap())
            .collect();

        let group_info = GroupRoutingInfo::new(participants.clone(), AddressingMode::Lid);

        let needs_skdm = client
            .resolve_status_skdm_targets(
                group_jid,
                &group_info,
                StatusSender {
                    phone: &Jid::pn("15550103198"),
                    lid: &own_lid,
                    revision: 0,
                },
                crate::cache::Freshness::CachePreferred,
                false,
            )
            .await
            .expect("device resolution must succeed")
            .expect("missing targets means device resolution failed");

        // Empty cache → every participant needs SKDM, and the full set equals
        // the target set on this cold path.
        assert_eq!(needs_skdm.len(), participants.len());
        for user in &participant_users {
            assert!(needs_skdm.iter().any(|j| j.user == *user));
        }
    }

    #[test]
    fn single_forgotten_row_keeps_full_distribution() {
        use crate::sender_key_device_cache::SenderKeyDeviceMap;

        let map = SenderKeyDeviceMap::from_db_rows(&[("271060335329480@lid".to_string(), false)]);
        assert_eq!(map.device_has_key("271060335329480", 0), Some(false));

        let all_resolved_devices: Vec<Jid> = [
            "271060335329480@lid",
            "77610646245392@lid",
            "276661023027320:5@lid",
        ]
        .into_iter()
        .map(|s| Jid::from_str(s).unwrap())
        .collect();

        let needs_skdm: Vec<&Jid> = all_resolved_devices
            .iter()
            .filter(|device| {
                !map.device_has_key(&device.user, device.device)
                    .unwrap_or(false)
                    || !map.device_has_key(&device.user, 0).unwrap_or(false)
            })
            .collect();

        assert_eq!(
            needs_skdm.len(),
            3,
            "after retry inserts one row, ALL devices correctly flagged for SKDM \
             (this is what unblocks redistribution on the SECOND message)"
        );
    }

    /// WA Web primary-device gate (ParticipantStore.js): a companion is warm only
    /// when it AND its primary (device 0) hold the key. A forgotten companion
    /// redistributes only itself (no per-user amplification); a forgotten primary
    /// redistributes the whole user. Drives the real `filter_skdm_targets`.
    #[tokio::test]
    async fn filter_skdm_targets_uses_primary_device_gate() {
        use crate::sender_key_device_cache::SenderKeyDeviceMap;

        let client = crate::test_utils::create_test_client().await;
        let group = "120363161500776365@g.us";
        let own = Jid::from_str("999999999999999:1@lid").unwrap();

        // Companion forgotten, primary warm: only the companion redistributes.
        let map = SenderKeyDeviceMap::from_db_rows(&[
            ("100100100100100@lid".to_string(), true),
            ("100100100100100:5@lid".to_string(), false),
        ]);
        let devices = [
            Jid::from_str("100100100100100@lid").unwrap(),
            Jid::from_str("100100100100100:5@lid").unwrap(),
        ];
        let needs = client.filter_skdm_targets(group, &devices, &map, &own);
        assert_eq!(needs.len(), 1, "warm primary keeps the keyed companion out");
        assert_eq!(needs[0].device, 5);

        // Primary forgotten, companion warm: the whole user redistributes (WA Web
        // marks a companion cold when its primary is cold).
        let map = SenderKeyDeviceMap::from_db_rows(&[
            ("200200200200200@lid".to_string(), false),
            ("200200200200200:5@lid".to_string(), true),
        ]);
        let devices = [
            Jid::from_str("200200200200200@lid").unwrap(),
            Jid::from_str("200200200200200:5@lid").unwrap(),
        ];
        let needs = client.filter_skdm_targets(group, &devices, &map, &own);
        assert_eq!(needs.len(), 2, "cold primary redistributes the whole user");

        // Companion warm but the primary row is absent (None): WA Web's `?? false`
        // treats a missing primary as cold, so the companion still redistributes.
        let map = SenderKeyDeviceMap::from_db_rows(&[("300300300300300:5@lid".to_string(), true)]);
        let devices = [Jid::from_str("300300300300300:5@lid").unwrap()];
        let needs = client.filter_skdm_targets(group, &devices, &map, &own);
        assert_eq!(
            needs.len(),
            1,
            "absent primary is cold, companion redistributes"
        );
    }

    /// End-to-end: after a send marks its SKDM targets, our own companion is NOT
    /// memoized (WA Web `!isMeDevice` guard on `markHasSenderKey`), so the next send
    /// re-distributes its SKDM — it can't be orphaned by a one-off encryption
    /// failure (the retry/forget path also excludes own devices). An external member
    /// stays warm and is not re-targeted.
    #[tokio::test]
    async fn own_companion_is_never_memoized_so_it_redistributes_every_send() {
        use crate::sender_key_device_cache::SenderKeyDeviceMap;

        let client = crate::test_utils::create_test_client().await;
        let own_lid = Jid::from_str("888000888000888:1@lid").unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(own_lid.clone())))
            .await;

        let group = "120363000000000009@g.us";
        let own_companion = Jid::from_str("888000888000888:5@lid").unwrap();
        let member = Jid::from_str("111000111000111@lid").unwrap();

        // A send marks its full target set warm (own companion + external member).
        client
            .update_sender_key_devices(
                group,
                &[own_companion.clone(), member.clone()],
                client.device_topology.current(),
                None,
            )
            .await;

        // Persisted: the external member is warm; our own companion was skipped.
        let rows = client
            .persistence_manager
            .get_sender_key_devices(group)
            .await
            .unwrap();
        let map = SenderKeyDeviceMap::from_db_rows(&rows);
        assert_eq!(
            map.device_has_key("111000111000111", 0),
            Some(true),
            "external member is memoized warm"
        );
        assert_eq!(
            map.device_has_key("888000888000888", 5),
            None,
            "own companion is never memoized (re-distributed every send)"
        );

        // Next send: only the own companion is re-targeted; the member stays warm.
        let devices = [own_companion.clone(), member];
        let needs = client.filter_skdm_targets(group, &devices, &map, &own_lid);
        assert_eq!(
            needs,
            vec![own_companion],
            "own companion redistributes; external member stays warm"
        );
    }

    /// One recipient changed since the send resolved its devices, so that
    /// recipient stays unmarked and redistributes next send. Every untouched
    /// recipient keeps its mark instead of losing the whole batch.
    #[tokio::test]
    async fn sender_key_marking_keeps_untouched_recipients_when_one_member_changed() {
        let client = crate::test_utils::create_test_client().await;
        let group = "120363000000000011@g.us";
        let stable = Jid::from_str("155500000101@s.whatsapp.net").unwrap();
        let changed = Jid::from_str("155500000102@s.whatsapp.net").unwrap();
        let devices = [
            stable.clone(),
            stable.with_device(7),
            changed.clone(),
            changed.with_device(7),
        ];

        let generation = client.device_topology.current();
        {
            let registry = client.device_topology.lock_registry().await;
            client
                .device_topology
                .record_registry(&registry, [changed.user.as_str()]);
        }
        client
            .update_sender_key_devices(group, &devices, generation, None)
            .await;

        let map = client.skdm_device_map(group).await;
        assert_eq!(
            map.device_has_key(&stable.user, 0),
            Some(true),
            "untouched recipient keeps its primary mark"
        );
        assert_eq!(
            map.device_has_key(&stable.user, 7),
            Some(true),
            "untouched recipient keeps its companion mark"
        );
        assert_ne!(
            map.device_has_key(&changed.user, 0),
            Some(true),
            "changed recipient must redistribute, not stay warm"
        );
        assert_ne!(
            map.device_has_key(&changed.user, 7),
            Some(true),
            "changed recipient companion must redistribute, not stay warm"
        );

        // Log overflow proves nothing about who changed, so marking fails
        // closed for the whole batch as before.
        let overflow_group = "120363000000000012@g.us";
        let generation = client.device_topology.current();
        client.device_topology.record_global();
        client
            .update_sender_key_devices(
                overflow_group,
                std::slice::from_ref(&stable),
                generation,
                None,
            )
            .await;
        assert_ne!(
            client
                .skdm_device_map(overflow_group)
                .await
                .device_has_key(&stable.user, 0),
            Some(true),
            "an unprovable touched set marks nothing"
        );
    }

    /// The own-only re-distribution set is the warm steady state (WA Web:
    /// `getGroupSenderKeyList` reads the in-memory map with no storage
    /// re-read), so marking it after a send must NOT drop the cached device
    /// map. A set with an external member writes a new warm mark and must.
    #[tokio::test]
    async fn own_only_skdm_mark_keeps_device_map_cached() {
        use crate::sender_key_device_cache::SenderKeyDeviceMap;
        use std::sync::Arc;

        let client = crate::test_utils::create_test_client().await;
        let own_lid = Jid::from_str("888000888000888:1@lid").unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(own_lid.clone())))
            .await;

        let group = "120363000000000010@g.us";
        let own_primary = Jid::from_str("888000888000888:0@lid").unwrap();
        let member = Jid::from_str("111000111000111:0@lid").unwrap();

        client
            .sender_key_device_cache
            .get_or_init(group, async {
                Arc::new(SenderKeyDeviceMap::from_db_rows(&[]))
            })
            .await;

        // Own-only mark (the every-send steady state): nothing written, cache kept.
        client
            .update_sender_key_devices(
                group,
                std::slice::from_ref(&own_primary),
                client.device_topology.current(),
                None,
            )
            .await;
        client
            .sender_key_device_cache
            .get_or_init(group, async {
                panic!("own-only SKDM mark must not invalidate the device map")
            })
            .await;

        // An external member writes a warm mark: the cached map must drop so
        // the next send re-reads the new state.
        client
            .update_sender_key_devices(
                group,
                &[own_primary, member],
                client.device_topology.current(),
                None,
            )
            .await;
        let rebuilt = std::sync::atomic::AtomicBool::new(false);
        client
            .sender_key_device_cache
            .get_or_init(group, async {
                rebuilt.store(true, std::sync::atomic::Ordering::Relaxed);
                Arc::new(SenderKeyDeviceMap::from_db_rows(&[]))
            })
            .await;
        assert!(
            rebuilt.load(std::sync::atomic::Ordering::Relaxed),
            "a new external warm mark must invalidate the device map"
        );
    }

    /// `skdm_needs_only_own_devices` gates the warm fast path in
    /// `send_group_branch`: own-only sets qualify, anything external (or an
    /// empty set, which has its own arm) does not.
    #[test]
    fn skdm_needs_only_own_devices_classification() {
        let own_pn = Jid::from_str("5511999990000:2@s.whatsapp.net").unwrap();
        let own_lid = Jid::from_str("888000888000888:2@lid").unwrap();
        let own_primary_lid = Jid::from_str("888000888000888:0@lid").unwrap();
        let own_primary_pn = Jid::from_str("5511999990000:0@s.whatsapp.net").unwrap();
        let member = Jid::from_str("111000111000111:0@lid").unwrap();

        assert!(skdm_needs_only_own_devices(
            &[own_primary_lid.clone(), own_primary_pn],
            Some(&own_pn),
            Some(&own_lid)
        ));
        assert!(
            !skdm_needs_only_own_devices(
                &[own_primary_lid, member.clone()],
                Some(&own_pn),
                Some(&own_lid)
            ),
            "an external member must take the cold path"
        );
        assert!(
            !skdm_needs_only_own_devices(&[], Some(&own_pn), Some(&own_lid)),
            "the empty set is handled by its own (fully warm) arm"
        );
        assert!(
            !skdm_needs_only_own_devices(&[member], Some(&own_pn), Some(&own_lid)),
            "external-only must take the cold path"
        );
    }

    #[test]
    fn test_skdm_filtering_large_group() {
        use std::collections::HashSet;

        let mut known_recipients: Vec<Jid> = Vec::with_capacity(1000);
        let mut all_devices: Vec<Jid> = Vec::with_capacity(1010);

        for i in 0..1000i64 {
            let jid_str = format!("{}:1@lid", 100000000000000i64 + i);
            let jid = Jid::from_str(&jid_str).unwrap();
            known_recipients.push(jid.clone());
            all_devices.push(jid);
        }

        for i in 1000i64..1010i64 {
            let jid_str = format!("{}:1@lid", 100000000000000i64 + i);
            all_devices.push(Jid::from_str(&jid_str).unwrap());
        }

        let known_set: HashSet<DeviceKey<'_>> =
            known_recipients.iter().map(|j| j.device_key()).collect();

        let new_devices: Vec<Jid> = all_devices
            .into_iter()
            .filter(|device| !known_set.contains(&device.device_key()))
            .collect();

        assert_eq!(new_devices.len(), 10);
    }

    mod infer_stanza {
        use super::*;

        #[test]
        fn regular_message_returns_none() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.conversation = Some("hello".into());
                proto
            };
            let (edit, node) = infer_stanza_metadata(&msg);
            assert!(edit.is_none());
            assert!(node.is_none());
        }

        #[test]
        fn pin_returns_edit_attribute() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.pin_in_chat_message =
                    waproto::protobuf::MessageField::some(Default::default());
                proto
            };
            let (edit, node) = infer_stanza_metadata(&msg);
            assert_eq!(edit, Some(EditAttribute::PinInChat));
            assert!(node.is_none());
        }

        #[test]
        fn poll_creation_v3_returns_meta_node() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.poll_creation_message_v3 =
                    waproto::protobuf::MessageField::some(Default::default());
                proto
            };
            let (edit, node) = infer_stanza_metadata(&msg);
            assert!(edit.is_none());
            let node = node.expect("should have meta node");
            assert_eq!(node.tag, "meta");
            let mut attrs = node.attrs();
            assert_eq!(
                attrs.optional_string("polltype").unwrap().as_ref(),
                "creation"
            );
        }

        #[test]
        fn event_returns_meta_node() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.event_message = waproto::protobuf::MessageField::some(Default::default());
                proto
            };
            let (edit, node) = infer_stanza_metadata(&msg);
            assert!(edit.is_none());
            let node = node.expect("should have meta node");
            assert_eq!(node.tag, "meta");
            let mut attrs = node.attrs();
            assert_eq!(
                attrs.optional_string("event_type").unwrap().as_ref(),
                "creation"
            );
        }

        #[test]
        fn empty_message_returns_none() {
            let (edit, node) = infer_stanza_metadata(&wa::Message::default());
            assert!(edit.is_none());
            assert!(node.is_none());
        }

        #[test]
        fn member_label_set_returns_member_tag_user_update() {
            let msg = wacore::send::build_member_label_message("VIP".to_string(), 1_700_000_000);
            let (_, node) = infer_stanza_metadata(&msg);
            let node = node.expect("member_label should have meta node");
            let mut attrs = node.attrs();
            assert_eq!(
                attrs.optional_string("appdata").unwrap().as_ref(),
                "member_tag"
            );
            assert_eq!(
                attrs.optional_string("tag_reason").unwrap().as_ref(),
                "user_update"
            );
        }

        #[test]
        fn member_label_clear_returns_user_delete() {
            // Empty label = clearing the tag → tag_reason "user_delete".
            let msg = wacore::send::build_member_label_message(String::new(), 1_700_000_000);
            let (_, node) = infer_stanza_metadata(&msg);
            let node = node.expect("member_label should have meta node");
            let mut attrs = node.attrs();
            assert_eq!(
                attrs.optional_string("appdata").unwrap().as_ref(),
                "member_tag"
            );
            assert_eq!(
                attrs.optional_string("tag_reason").unwrap().as_ref(),
                "user_delete"
            );
        }

        #[test]
        fn poll_creation_v1_returns_meta_node() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.poll_creation_message =
                    waproto::protobuf::MessageField::some(Default::default());
                proto
            };
            let (edit, node) = infer_stanza_metadata(&msg);
            assert!(edit.is_none());
            let node = node.expect("should have meta node");
            assert_eq!(node.tag, "meta");
            let mut attrs = node.attrs();
            assert_eq!(
                attrs.optional_string("polltype").unwrap().as_ref(),
                "creation"
            );
        }

        #[test]
        fn poll_creation_v2_returns_meta_node() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.poll_creation_message_v2 =
                    waproto::protobuf::MessageField::some(Default::default());
                proto
            };
            let (edit, node) = infer_stanza_metadata(&msg);
            assert!(edit.is_none());
            let node = node.expect("should have meta node");
            assert_eq!(node.tag, "meta");
            let mut attrs = node.attrs();
            assert_eq!(
                attrs.optional_string("polltype").unwrap().as_ref(),
                "creation"
            );
        }

        #[test]
        fn poll_vote_returns_meta_node() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.poll_update_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::PollUpdateMessage::default();
                    proto.vote =
                        waproto::protobuf::MessageField::some(wa::message::PollEncValue::default());
                    proto
                });
                proto
            };
            let (edit, node) = infer_stanza_metadata(&msg);
            assert!(edit.is_none());
            let node = node.expect("should have meta node");
            assert_eq!(node.tag, "meta");
            let mut attrs = node.attrs();
            assert_eq!(attrs.optional_string("polltype").unwrap().as_ref(), "vote");
        }

        #[test]
        fn view_once_image_emits_view_once_meta() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.image_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::ImageMessage::default();
                    proto.view_once = Some(true);
                    proto
                });
                proto
            };
            let (_, node) = infer_stanza_metadata(&msg);
            let node = node.expect("view-once image should emit meta");
            assert_eq!(node.tag, "meta");
            assert_eq!(
                node.attrs().optional_string("view_once").unwrap().as_ref(),
                "true"
            );
        }

        #[test]
        fn plain_image_emits_no_meta() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.image_message =
                    waproto::protobuf::MessageField::some(wa::message::ImageMessage::default());
                proto
            };
            assert!(infer_stanza_metadata(&msg).1.is_none());
        }

        #[test]
        fn event_response_returns_meta_node() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.enc_event_response_message =
                    waproto::protobuf::MessageField::some(Default::default());
                proto
            };
            let (edit, node) = infer_stanza_metadata(&msg);
            assert!(edit.is_none());
            let node = node.expect("should have meta node");
            assert_eq!(node.tag, "meta");
            let mut attrs = node.attrs();
            assert_eq!(
                attrs.optional_string("event_type").unwrap().as_ref(),
                "response"
            );
        }

        #[test]
        fn poll_update_without_vote_returns_none() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.poll_update_message = waproto::protobuf::MessageField::some(
                    wa::message::PollUpdateMessage::default(),
                );
                proto
            };
            let (edit, node) = infer_stanza_metadata(&msg);
            assert!(edit.is_none());
            assert!(node.is_none());
        }

        #[test]
        fn revoked_reaction_returns_sender_revoke() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.reaction_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::ReactionMessage::default();
                    proto.text = Some(String::new());
                    proto
                });
                proto
            };
            let (edit, _) = infer_stanza_metadata(&msg);
            assert_eq!(edit, Some(EditAttribute::SenderRevoke));
        }

        #[test]
        fn keep_in_chat_undo_returns_sender_revoke() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.keep_in_chat_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::KeepInChatMessage::default();
                    proto.key = waproto::protobuf::MessageField::some({
                        let mut proto = wa::MessageKey::default();
                        proto.from_me = Some(true);
                        proto
                    });
                    proto.keep_type = Some(wa::KeepType::UndoKeepForAll);
                    proto
                });
                proto
            };
            let (edit, _) = infer_stanza_metadata(&msg);
            assert_eq!(edit, Some(EditAttribute::SenderRevoke));
        }

        #[test]
        fn secret_encrypted_message_edit_returns_message_edit() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.secret_encrypted_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::SecretEncryptedMessage::default();
                    proto.secret_enc_type =
                        Some(wa::message::secret_encrypted_message::SecretEncType::MessageEdit);
                    proto
                });
                proto
            };
            let (edit, _) = infer_stanza_metadata(&msg);
            assert_eq!(edit, Some(EditAttribute::MessageEdit));
        }

        #[test]
        fn secret_encrypted_event_edit_emits_both_edit_attr_and_meta_node() {
            // EVENT_EDIT is the one case where the edit attribute AND the
            // meta node both fire: `event_type=edit` meta + `edit="1"` attr.
            let msg = {
                let mut proto = wa::Message::default();
                proto.secret_encrypted_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::SecretEncryptedMessage::default();
                    proto.secret_enc_type =
                        Some(wa::message::secret_encrypted_message::SecretEncType::EventEdit);
                    proto
                });
                proto
            };
            let (edit, node) = infer_stanza_metadata(&msg);
            assert_eq!(edit, Some(EditAttribute::MessageEdit));
            let node = node.expect("should have meta node");
            assert_eq!(
                node.attrs().optional_string("event_type").unwrap().as_ref(),
                "edit"
            );
        }

        #[test]
        fn top_level_edited_message_returns_message_edit() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.edited_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::FutureProofMessage::default();
                    proto.message = waproto::protobuf::MessageField::some(wa::Message::default());
                    proto
                });
                proto
            };
            let (edit, _) = infer_stanza_metadata(&msg);
            assert_eq!(edit, Some(EditAttribute::MessageEdit));
        }

        #[test]
        fn build_edit_message_uses_top_level_protocol_message() {
            use std::str::FromStr;
            let to = Jid::from_str("5511999999999@s.whatsapp.net").unwrap();
            let new_content = {
                let mut proto = wa::Message::default();
                proto.conversation = Some("edited".to_string());
                proto
            };
            let msg = build_edit_message(
                &to,
                "ORIG_ID".to_string(),
                None,
                Box::new(new_content),
                1_700_000_000_000,
            );

            // Canonical WA Web shape: top-level protocolMessage(type=MESSAGE_EDIT),
            // not the Message.editedMessage FutureProofMessage history wrapper.
            assert!(
                msg.edited_message.is_unset(),
                "edit must not use the FutureProofMessage wrapper"
            );
            let pm = msg
                .protocol_message
                .as_option()
                .expect("top-level protocol_message");
            assert_eq!(
                pm.r#type,
                Some(wa::message::protocol_message::Type::MessageEdit)
            );
            assert_eq!(
                pm.key.as_option().and_then(|k| k.id.as_deref()),
                Some("ORIG_ID")
            );
            assert_eq!(pm.key.as_option().and_then(|k| k.from_me), Some(true));
            assert_eq!(
                pm.edited_message
                    .as_option()
                    .and_then(|m| m.conversation.as_deref()),
                Some("edited")
            );
            // The send path still derives the edit attribute from this shape.
            assert_eq!(
                infer_stanza_metadata(&msg).0,
                Some(EditAttribute::MessageEdit)
            );
        }
    }

    mod biz_node_tests {
        use super::*;
        use std::str::FromStr;
        use wa::message::interactive_message::{
            self, NativeFlowMessage, native_flow_message::NativeFlowButton,
        };

        // Fixed unix seconds for deterministic privacy_mode_ts assertions.
        const FIXED_NOW: u64 = 1_700_000_000;
        // FIXED_NOW - BIZ_PRIVACY_MODE_TS_OFFSET = 1_700_000_000 - 77_980_457
        const EXPECTED_PRIVACY_TS: &str = "1622019543";

        fn msg_with_native_flow_button(button_name: &str) -> wa::Message {
            {
                let mut proto = wa::Message::default();
                proto.interactive_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::InteractiveMessage::default();
                    proto.interactive_message = Some(
                        interactive_message::InteractiveMessage::NativeFlowMessage(Box::new({
                            let mut proto = NativeFlowMessage::default();
                            proto.buttons = vec![{
                                let mut proto = NativeFlowButton::default();
                                proto.name = Some(button_name.to_string());
                                proto.button_params_json = None;
                                proto
                            }];
                            proto.message_version = Some(1);
                            proto.message_params_json = None;
                            proto
                        })),
                    );
                    proto
                });
                proto
            }
        }

        fn assert_biz_common_attrs(node: &Node, ctx: &str) {
            assert_eq!(node.tag, "biz", "{ctx}");
            let mut a = node.attrs();
            assert_eq!(
                a.optional_string("actual_actors").unwrap().as_ref(),
                "2",
                "{ctx}"
            );
            assert_eq!(
                a.optional_string("host_storage").unwrap().as_ref(),
                "2",
                "{ctx}"
            );
            assert_eq!(
                a.optional_string("privacy_mode_ts").unwrap().as_ref(),
                EXPECTED_PRIVACY_TS,
                "{ctx}"
            );
        }

        fn assert_nested_biz(node: &Node, expected_flow_name: &str, ctx: &str) {
            assert_biz_common_attrs(node, ctx);
            assert!(
                node.attrs().optional_string("native_flow_name").is_none(),
                "{ctx}: nested form has no native_flow_name attr"
            );
            let interactive = node
                .get_optional_child("interactive")
                .unwrap_or_else(|| panic!("{ctx}: missing <interactive>"));
            let mut ia = interactive.attrs();
            assert_eq!(
                ia.optional_string("type").unwrap().as_ref(),
                "native_flow",
                "{ctx}"
            );
            assert_eq!(ia.optional_string("v").unwrap().as_ref(), "1", "{ctx}");

            let nf = interactive
                .get_optional_child("native_flow")
                .unwrap_or_else(|| panic!("{ctx}: missing <native_flow>"));
            let mut nfa = nf.attrs();
            assert_eq!(nfa.optional_string("v").unwrap().as_ref(), "9", "{ctx}");
            assert_eq!(
                nfa.optional_string("name").unwrap().as_ref(),
                expected_flow_name,
                "{ctx}"
            );

            let qc = node
                .get_optional_child("quality_control")
                .unwrap_or_else(|| panic!("{ctx}: missing <quality_control>"));
            assert_eq!(
                qc.attrs().optional_string("source_type").unwrap().as_ref(),
                "third_party",
                "{ctx}"
            );
        }

        /// Payment-family buttons emit the flat `<biz>` form with
        /// `native_flow_name` as an attr and NO children.
        #[test]
        fn payment_simple_form() {
            let cases: &[(&str, &str)] = &[
                ("payment_info", "payment_info"),
                ("review_and_pay", "order_details"),
                ("review_order", "order_status"),
                ("order_status", "order_status"),
                ("payment_status", "payment_status"),
                ("payment_method", "payment_method"),
                ("payment_reminder", "payment_reminder"),
            ];
            for (button, expected_flow) in cases {
                let biz = infer_biz_node(&msg_with_native_flow_button(button), FIXED_NOW)
                    .unwrap_or_else(|| panic!("{button}: should produce biz"));
                assert_biz_common_attrs(&biz, button);
                assert_eq!(
                    biz.attrs()
                        .optional_string("native_flow_name")
                        .unwrap()
                        .as_ref(),
                    *expected_flow,
                    "{button}: native_flow_name attr"
                );
                assert!(
                    biz.children().unwrap_or(&[]).is_empty(),
                    "{button}: PaymentSimple has no children"
                );
            }
        }

        /// Every non-payment button name announces itself as `mixed`. The
        /// eight names that used to keep their own flow name are the ones
        /// #1132 measured as universally refused (473/405), so they must not
        /// regain a bespoke shape without fresh live evidence.
        #[test]
        fn formerly_named_buttons_now_route_through_mixed() {
            let cases: &[&str] = &[
                "cta_url",
                "cta_catalog",
                "catalog_message",
                "galaxy_message",
                "booking_confirmation",
                "call_permission_request",
                "open_webview",
                "message_with_link_status",
            ];
            for button in cases {
                let biz = infer_biz_node(&msg_with_native_flow_button(button), FIXED_NOW)
                    .unwrap_or_else(|| panic!("{button}: should produce biz"));
                assert_nested_biz(&biz, "mixed", button);
            }
        }

        /// quick_reply / cta_copy / cta_call / single_select and unknown future
        /// button names route through `name="mixed"`.
        #[test]
        fn mixed_form_for_dropped_buttons() {
            let cases: &[&str] = &[
                "quick_reply",
                "cta_copy",
                "cta_call",
                "single_select",
                "future_button_xyz",
            ];
            for button in cases {
                let biz = infer_biz_node(&msg_with_native_flow_button(button), FIXED_NOW)
                    .unwrap_or_else(|| panic!("{button}: should produce biz"));
                assert_nested_biz(&biz, "mixed", button);
            }
        }

        /// A location request keeps its own flow name and version.
        #[test]
        fn send_location_keeps_its_flow_name() {
            let biz = infer_biz_node(&msg_with_native_flow_button("send_location"), FIXED_NOW)
                .expect("send_location should produce biz");
            assert_biz_common_attrs(&biz, "send_location");
            let flow = biz
                .get_optional_child("interactive")
                .and_then(|node| node.get_optional_child("native_flow"))
                .expect("missing <native_flow>");
            let mut attrs = flow.attrs();
            assert_eq!(attrs.optional_string("v").as_deref(), Some("2"));
            assert_eq!(
                attrs.optional_string("name").as_deref(),
                Some("send_location")
            );
            assert!(biz.get_optional_child("quality_control").is_some());
        }

        /// Non-interactive messages produce no `<biz>` (no fan-out into the
        /// extra_stanza_nodes path).
        #[test]
        fn no_interactive_returns_none() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.conversation = Some("hello".into());
                proto
            };
            assert!(infer_biz_node(&msg, FIXED_NOW).is_none());
        }

        fn carousel_msg(im: wa::message::InteractiveMessage) -> wa::Message {
            {
                let mut proto = wa::Message::default();
                proto.interactive_message = waproto::protobuf::MessageField::some({
                    let mut proto = im;
                    proto.interactive_message = Some(
                        interactive_message::InteractiveMessage::CarouselMessage(Default::default()),
                    );
                    proto
                });
                proto
            }
        }

        fn body(text: &str) -> waproto::protobuf::MessageField<interactive_message::Body> {
            waproto::protobuf::MessageField::some({
                let mut proto = interactive_message::Body::default();
                proto.text = Some(text.to_string());
                proto
            })
        }

        /// #1133: a carousel's buttons live on its cards, so the button rule
        /// never fires. Without this the message left with no `<biz>` at all —
        /// accepted, acked, and then invisible on the recipient's handset.
        #[test]
        fn carousel_with_body_emits_mixed_biz() {
            let msg = carousel_msg({
                let mut proto = wa::message::InteractiveMessage::default();
                proto.body = body("pick a plan");
                proto
            });
            let biz = infer_biz_node(&msg, FIXED_NOW).expect("carousel should produce biz");
            assert_nested_biz(&biz, "mixed", "carousel");
        }

        /// A header title alone is enough, and so is a footer — WA Web's rule
        /// is a disjunction over body / title / footer / header image.
        #[test]
        fn carousel_envelope_variants_emit_mixed_biz() {
            let title = carousel_msg({
                let mut proto = wa::message::InteractiveMessage::default();
                proto.header = waproto::protobuf::MessageField::some({
                    let mut proto = interactive_message::Header::default();
                    proto.title = Some("Our menu".into());
                    proto
                });
                proto
            });
            assert_nested_biz(
                &infer_biz_node(&title, FIXED_NOW).expect("title should produce biz"),
                "mixed",
                "header title",
            );

            let footer = carousel_msg({
                let mut proto = wa::message::InteractiveMessage::default();
                proto.footer = waproto::protobuf::MessageField::some({
                    let mut proto = interactive_message::Footer::default();
                    proto.text = Some("tap to order".into());
                    proto
                });
                proto
            });
            assert_nested_biz(
                &infer_biz_node(&footer, FIXED_NOW).expect("footer should produce biz"),
                "mixed",
                "footer",
            );

            let image = carousel_msg({
                let mut proto = wa::message::InteractiveMessage::default();
                proto.header = waproto::protobuf::MessageField::some({
                    let mut proto = interactive_message::Header::default();
                    proto.media = Some(interactive_message::header::Media::ImageMessage(
                        Default::default(),
                    ));
                    proto
                });
                proto
            });
            assert_nested_biz(
                &infer_biz_node(&image, FIXED_NOW).expect("header image should produce biz"),
                "mixed",
                "header image",
            );
        }

        /// An empty envelope announces nothing, so there is nothing to mark.
        #[test]
        fn carousel_without_envelope_returns_none() {
            assert!(infer_biz_node(&carousel_msg(Default::default()), FIXED_NOW).is_none());
        }

        /// An empty-string body is not an envelope: WA Web tests `length > 0`,
        /// not presence.
        #[test]
        fn empty_body_text_is_not_an_envelope() {
            let msg = carousel_msg({
                let mut proto = wa::message::InteractiveMessage::default();
                proto.body = body("");
                proto
            });
            assert!(infer_biz_node(&msg, FIXED_NOW).is_none());
        }

        /// Storefronts are excluded from the envelope rule, as in WA Web.
        #[test]
        fn shop_storefront_returns_none() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.interactive_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::InteractiveMessage::default();
                    proto.body = body("visit our shop");
                    proto.interactive_message = Some(
                        interactive_message::InteractiveMessage::ShopStorefrontMessage(
                            Default::default(),
                        ),
                    );
                    proto
                });
                proto
            };
            assert!(infer_biz_node(&msg, FIXED_NOW).is_none());
        }

        /// Interactive but not native-flow (e.g. CollectionMessage) yields None.
        #[test]
        fn interactive_without_native_flow_returns_none() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.interactive_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::InteractiveMessage::default();
                    proto.interactive_message =
                        Some(interactive_message::InteractiveMessage::CollectionMessage(
                            Default::default(),
                        ));
                    proto
                });
                proto
            };
            assert!(infer_biz_node(&msg, FIXED_NOW).is_none());
        }

        /// NativeFlow with empty button list yields None — no signal to classify.
        #[test]
        fn native_flow_without_buttons_returns_none() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.interactive_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::InteractiveMessage::default();
                    proto.interactive_message = Some(
                        interactive_message::InteractiveMessage::NativeFlowMessage(Box::new({
                            let mut proto = NativeFlowMessage::default();
                            proto.buttons = vec![];
                            proto.message_version = Some(1);
                            proto.message_params_json = None;
                            proto
                        })),
                    );
                    proto
                });
                proto
            };
            assert!(infer_biz_node(&msg, FIXED_NOW).is_none());
        }

        /// Button with `name = None` is treated as missing classifier → None.
        #[test]
        fn button_without_name_returns_none() {
            let msg = {
                let mut proto = wa::Message::default();
                proto.interactive_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::InteractiveMessage::default();
                    proto.interactive_message = Some(
                        interactive_message::InteractiveMessage::NativeFlowMessage(Box::new({
                            let mut proto = NativeFlowMessage::default();
                            proto.buttons = vec![{
                                let mut proto = NativeFlowButton::default();
                                proto.name = None;
                                proto.button_params_json = None;
                                proto
                            }];
                            proto.message_version = Some(1);
                            proto.message_params_json = None;
                            proto
                        })),
                    );
                    proto
                });
                proto
            };
            assert!(infer_biz_node(&msg, FIXED_NOW).is_none());
        }

        /// Messages wrapped in `documentWithCaptionMessage` still pick up the
        /// native_flow payload from the inner message.
        #[test]
        fn document_with_caption_wrapper() {
            let inner = {
                let mut proto = wa::Message::default();
                proto.interactive_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::InteractiveMessage::default();
                    proto.interactive_message = Some(
                        interactive_message::InteractiveMessage::NativeFlowMessage(Box::new({
                            let mut proto = NativeFlowMessage::default();
                            proto.buttons = vec![{
                                let mut proto = NativeFlowButton::default();
                                proto.name = Some("quick_reply".into());
                                proto.button_params_json = None;
                                proto
                            }];
                            proto.message_version = Some(1);
                            proto.message_params_json = None;
                            proto
                        })),
                    );
                    proto
                });
                proto
            };
            let msg = {
                let mut proto = wa::Message::default();
                proto.document_with_caption_message = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::FutureProofMessage::default();
                    proto.message = waproto::protobuf::MessageField::some(inner);
                    proto
                });
                proto
            };
            let biz = infer_biz_node(&msg, FIXED_NOW)
                .expect("doc-with-caption wrapper should propagate the inner native_flow");
            assert_nested_biz(&biz, "mixed", "doc-with-caption/quick_reply");
        }

        /// An interactive message inside a view-once or ephemeral wrapper still
        /// gets its <biz> node; losing it drops the buttons on the phone while
        /// the server still acks the send.
        #[test]
        fn wrapped_interactive_messages_keep_their_biz_node() {
            fn future_proof(
                inner: wa::Message,
            ) -> waproto::protobuf::MessageField<wa::message::FutureProofMessage> {
                let mut proto = wa::message::FutureProofMessage::default();
                proto.message = waproto::protobuf::MessageField::some(inner);
                waproto::protobuf::MessageField::some(proto)
            }

            let inner = || msg_with_native_flow_button("quick_reply");

            let mut view_once_v2 = wa::Message::default();
            view_once_v2.view_once_message_v2 = future_proof(inner());
            let mut view_once = wa::Message::default();
            view_once.view_once_message = future_proof(inner());
            let mut ephemeral = wa::Message::default();
            ephemeral.ephemeral_message = future_proof(inner());

            for (label, msg) in [
                ("view_once_message_v2", view_once_v2),
                ("view_once_message", view_once),
                ("ephemeral_message", ephemeral),
            ] {
                let biz = infer_biz_node(&msg, FIXED_NOW)
                    .unwrap_or_else(|| panic!("{label} wrapper should keep the biz node"));
                assert_nested_biz(&biz, "mixed", label);
            }
        }

        #[test]
        fn wrappers_nested_in_either_order_keep_their_biz_node() {
            fn future_proof(
                inner: wa::Message,
            ) -> waproto::protobuf::MessageField<wa::message::FutureProofMessage> {
                let mut proto = wa::message::FutureProofMessage::default();
                proto.message = waproto::protobuf::MessageField::some(inner);
                waproto::protobuf::MessageField::some(proto)
            }

            let mut ephemeral = wa::Message::default();
            ephemeral.ephemeral_message = future_proof(msg_with_native_flow_button("quick_reply"));
            let mut view_once_around_ephemeral = wa::Message::default();
            view_once_around_ephemeral.view_once_message_v2 = future_proof(ephemeral);

            let mut view_once = wa::Message::default();
            view_once.view_once_message_v2 =
                future_proof(msg_with_native_flow_button("quick_reply"));
            let mut ephemeral_around_view_once = wa::Message::default();
            ephemeral_around_view_once.ephemeral_message = future_proof(view_once);

            for (label, msg) in [
                ("view_once_v2 around ephemeral", view_once_around_ephemeral),
                ("ephemeral around view_once_v2", ephemeral_around_view_once),
            ] {
                let biz = infer_biz_node(&msg, FIXED_NOW)
                    .unwrap_or_else(|| panic!("{label} should keep the biz node"));
                assert_nested_biz(&biz, "mixed", label);
            }
        }

        // -- build_extra_stanza_nodes assembly tests --

        fn quick_reply_biz() -> Node {
            infer_biz_node(&msg_with_native_flow_button("quick_reply"), FIXED_NOW)
                .expect("quick_reply produces biz")
        }

        fn payment_biz() -> Node {
            infer_biz_node(&msg_with_native_flow_button("payment_info"), FIXED_NOW)
                .expect("payment_info produces biz")
        }

        fn jid(s: &str) -> Jid {
            Jid::from_str(s).expect("valid jid in test")
        }

        fn assemble(
            to: &Jid,
            inferred_meta: Option<Node>,
            biz: Option<Node>,
            user_nodes: Vec<Node>,
        ) -> Vec<Node> {
            build_extra_stanza_nodes(to, inferred_meta, biz, user_nodes)
                .expect("no caller node conflicts here")
        }

        /// DM payment flow: `<bot biz_bot="1"/>` is prepended before the
        /// `<biz>`. The order matters because it is part of the wire shape.
        #[test]
        fn dm_payment_emits_bot_before_biz() {
            let nodes = assemble(
                &jid("5511999999999@s.whatsapp.net"),
                None,
                Some(payment_biz()),
                vec![],
            );
            assert_eq!(nodes.len(), 2, "expected [<bot>, <biz>]");
            assert_eq!(nodes[0].tag, "bot");
            assert_eq!(
                nodes[0]
                    .attrs()
                    .optional_string("biz_bot")
                    .unwrap()
                    .as_ref(),
                "1"
            );
            assert_eq!(nodes[1].tag, "biz");
        }

        /// DM buttons and lists: no `<bot>`. With it the phone drops the
        /// whole message (#1881); groups never needed it.
        #[test]
        fn dm_buttons_omit_bot() {
            for to in ["5511999999999@s.whatsapp.net", "100000000000001@lid"] {
                for button in ["quick_reply", "single_select", "cta_url"] {
                    let biz = infer_biz_node(&msg_with_native_flow_button(button), FIXED_NOW)
                        .expect("native flow produces biz");
                    let nodes = assemble(&jid(to), None, Some(biz), vec![]);
                    assert_eq!(nodes.len(), 1, "{to} {button}");
                    assert_eq!(nodes[0].tag, "biz", "{to} {button}");
                }
            }
        }

        /// Group: `<bot>` is NOT emitted; only `<biz>`.
        #[test]
        fn group_omits_bot() {
            let nodes = assemble(
                &jid("120363000000000001@g.us"),
                None,
                Some(quick_reply_biz()),
                vec![],
            );
            assert_eq!(nodes.len(), 1);
            assert_eq!(nodes[0].tag, "biz");
        }

        /// LID DM payment flow (non-group): `<bot>` is still emitted.
        #[test]
        fn lid_dm_emits_bot() {
            let nodes = assemble(
                &jid("100000000000001@lid"),
                None,
                Some(payment_biz()),
                vec![],
            );
            assert_eq!(nodes.len(), 2);
            assert_eq!(nodes[0].tag, "bot");
        }

        /// No biz + no meta → user nodes pass through untouched.
        #[test]
        fn no_biz_no_meta_passthrough() {
            let user_nodes = vec![NodeBuilder::new("custom").build()];
            let nodes = assemble(&jid("X@s.whatsapp.net"), None, None, user_nodes.clone());
            assert_eq!(nodes.len(), 1);
            assert_eq!(nodes[0].tag, "custom");
        }

        /// Full ordering: [meta, bot, biz, user_nodes...].
        #[test]
        fn full_ordering_meta_bot_biz_user() {
            let meta = NodeBuilder::new("meta").attr("appdata", "default").build();
            let user_a = NodeBuilder::new("user_a").build();
            let user_b = NodeBuilder::new("user_b").build();
            let nodes = assemble(
                &jid("X@s.whatsapp.net"),
                Some(meta),
                Some(payment_biz()),
                vec![user_a, user_b],
            );
            assert_eq!(nodes.len(), 5);
            assert_eq!(nodes[0].tag, "meta");
            assert_eq!(nodes[1].tag, "bot");
            assert_eq!(nodes[2].tag, "biz");
            assert_eq!(nodes[3].tag, "user_a");
            assert_eq!(nodes[4].tag, "user_b");
        }

        /// Meta-only (no biz) preserves order: meta then user nodes; no bot.
        #[test]
        fn meta_only_preserves_order() {
            let meta = NodeBuilder::new("meta").build();
            let user = NodeBuilder::new("u").build();
            let nodes = assemble(&jid("X@s.whatsapp.net"), Some(meta), None, vec![user]);
            assert_eq!(nodes.len(), 2);
            assert_eq!(nodes[0].tag, "meta");
            assert_eq!(nodes[1].tag, "u");
        }

        fn conflict(to: &str, user_nodes: Vec<Node>) -> SendError {
            build_extra_stanza_nodes(&jid(to), None, Some(payment_biz()), user_nodes)
                .expect_err("caller node duplicating a derived one must be refused")
        }

        /// A caller that hands us its own `<biz>` next to the one we derive
        /// used to get both on the wire, and the button rendered nowhere.
        #[test]
        fn caller_biz_next_to_derived_biz_is_refused() {
            for to in ["120363000000000001@g.us", "5511999999999@s.whatsapp.net"] {
                let error = conflict(
                    to,
                    vec![
                        NodeBuilder::new("biz")
                            .attr("native_flow_name", "payment_info")
                            .build(),
                    ],
                );
                assert!(matches!(error, SendError::InvalidRequest(_)), "{to}");
                assert!(error.to_string().contains("<biz>"), "{to}: {error}");
            }
        }

        /// A caller asking for a different flow name than the button implies is
        /// the same conflict: we cannot tell which one the server honours, so
        /// the send is refused rather than picking a winner.
        #[test]
        fn caller_biz_with_a_diverging_flow_name_is_refused() {
            let error = conflict(
                "120363000000000001@g.us",
                vec![
                    NodeBuilder::new("biz")
                        .attr("native_flow_name", "review_and_pay")
                        .build(),
                ],
            );
            assert!(error.to_string().contains("<biz>"), "{error}");
        }

        /// DM: the derived `<bot biz_bot="1"/>` collides the same way.
        #[test]
        fn caller_bot_next_to_derived_bot_is_refused() {
            let error = conflict(
                "5511999999999@s.whatsapp.net",
                vec![NodeBuilder::new("bot").attr("biz_bot", "1").build()],
            );
            assert!(error.to_string().contains("<bot>"), "{error}");
        }

        /// Groups get no `<bot>`, so a caller's own `<bot>` collides with
        /// nothing and still reaches the stanza.
        #[test]
        fn caller_bot_reaches_a_group_stanza() {
            let nodes = assemble(
                &jid("120363000000000001@g.us"),
                None,
                Some(payment_biz()),
                vec![NodeBuilder::new("bot").build()],
            );
            assert_eq!(nodes.len(), 2);
            assert_eq!(nodes[0].tag, "biz");
            assert_eq!(nodes[1].tag, "bot");
        }

        /// Nothing derived means nothing to collide with: a caller driving a
        /// shape we do not infer keeps its escape hatch.
        #[test]
        fn caller_biz_alone_passes_through() {
            let nodes = assemble(
                &jid("5511999999999@s.whatsapp.net"),
                None,
                None,
                vec![NodeBuilder::new("biz").attr("campaign_id", "x").build()],
            );
            assert_eq!(nodes.len(), 1);
            assert_eq!(nodes[0].tag, "biz");
        }

        /// The case that already worked: derived `<biz>` alone, attrs intact,
        /// exactly one on the stanza.
        #[test]
        fn derived_biz_alone_is_unchanged() {
            let nodes = assemble(
                &jid("120363000000000001@g.us"),
                None,
                Some(payment_biz()),
                vec![],
            );
            assert_eq!(nodes.iter().filter(|node| node.tag == "biz").count(), 1);
            assert_biz_common_attrs(&nodes[0], "derived biz");
            assert_eq!(
                nodes[0]
                    .attrs()
                    .optional_string("native_flow_name")
                    .unwrap()
                    .as_ref(),
                "payment_info"
            );
        }

        /// A caller node on a tag we do not emit keeps its slot after the
        /// derived ones.
        #[test]
        fn non_colliding_caller_node_keeps_its_position() {
            let nodes = assemble(
                &jid("5511999999999@s.whatsapp.net"),
                Some(NodeBuilder::new("meta").build()),
                Some(payment_biz()),
                vec![NodeBuilder::new("custom-extension").build()],
            );
            assert_eq!(nodes.len(), 4);
            assert_eq!(nodes[3].tag, "custom-extension");
        }

        /// `<meta>` is not part of the rule: WA Web itself puts two of them on
        /// one message, so a caller adding one is not a conflict.
        #[test]
        fn caller_meta_is_not_a_conflict() {
            let nodes = assemble(
                &jid("120363000000000001@g.us"),
                Some(NodeBuilder::new("meta").attr("appdata", "default").build()),
                Some(payment_biz()),
                vec![NodeBuilder::new("meta").attr("origin", "x").build()],
            );
            assert_eq!(nodes.iter().filter(|node| node.tag == "meta").count(), 2);
        }
    }

    #[test]
    fn structural_extra_children_are_rejected_before_send_work() {
        for tag in RESERVED_EXTRA_STANZA_CHILDREN {
            let error = validate_extra_stanza_nodes(&[NodeBuilder::new(tag).build()])
                .expect_err("send-owned child must be rejected");
            assert!(error.to_string().contains(tag));
        }

        validate_extra_stanza_nodes(&[
            NodeBuilder::new("meta").build(),
            NodeBuilder::new("biz").build(),
            NodeBuilder::new("custom-extension").build(),
        ])
        .expect("non-structural protocol extensions remain available");
    }

    /// Regression tests for #462: send path session lock keys must match decrypt path.
    mod session_lock_regression {
        use super::*;

        #[tokio::test]
        async fn per_device_lock_keys_cover_all_devices() {
            let client = crate::test_utils::create_test_client().await;

            let devices: Vec<Jid> = [
                "100000012345678@lid",
                "100000012345678:5@lid",
                "100000012345678:33@lid",
            ]
            .iter()
            .map(|s| Jid::from_str(s).unwrap())
            .collect();

            // Uses the production helper (resolve_encryption_jid + sort + dedup)
            let send_lock_keys = client.build_session_lock_keys(&devices).await;

            assert_eq!(send_lock_keys.len(), 3);
            // Sorted by (server, user, device_numeric): 0, 5, 33
            assert_eq!(send_lock_keys[0].device, 0);
            assert_eq!(send_lock_keys[1].device, 5);
            assert_eq!(send_lock_keys[2].device, 33);

            // Send keys must cover every device
            for device_jid in &devices {
                assert!(
                    send_lock_keys.contains(device_jid),
                    "device {device_jid} not in send keys: {send_lock_keys:?}"
                );
            }

            // Bare JID key alone wouldn't protect linked devices
            let bare_key = devices[0].to_protocol_address_string();
            let device5_key = devices[1].to_protocol_address_string();
            assert_ne!(bare_key, device5_key);
        }

        #[tokio::test]
        async fn per_device_lock_serializes_concurrent_session_access() {
            use std::sync::Arc;
            use std::sync::atomic::{AtomicU32, Ordering};

            let session_locks: crate::cache::Cache<String, Arc<async_lock::Mutex<()>>> =
                crate::cache::Cache::builder().max_capacity(100).build();

            let lock_key = "100000012345678:5@lid.0".to_string();
            let access_counter = Arc::new(AtomicU32::new(0));
            let max_concurrent = Arc::new(AtomicU32::new(0));

            let mut handles = Vec::new();
            for _ in 0..10 {
                let locks = session_locks.clone();
                let key = lock_key.clone();
                let counter = access_counter.clone();
                let max = max_concurrent.clone();

                handles.push(tokio::spawn(async move {
                    let mutex: Arc<async_lock::Mutex<()>> = locks
                        .get_with_by_ref(&key, async { Arc::new(async_lock::Mutex::new(())) })
                        .await;
                    // lock_arc() needed: guard must own the Arc since mutex is a local
                    // (production uses lock() with a separate Vec keeping Arcs alive)
                    let _guard = mutex.lock_arc().await;

                    let active = counter.fetch_add(1, Ordering::SeqCst) + 1;
                    max.fetch_max(active, Ordering::SeqCst);
                    tokio::task::yield_now().await;
                    counter.fetch_sub(1, Ordering::SeqCst);
                }));
            }

            for handle in handles {
                handle.await.unwrap();
            }

            assert_eq!(max_concurrent.load(Ordering::SeqCst), 1);
        }

        /// Planning upgrades a PN device only through a reciprocal
        /// mapping, so a forward-only row leaves the group fan-out on the
        /// PN session: the lock set must cover that session too, not only
        /// the LID resolution follows.
        #[tokio::test]
        async fn forward_only_mapping_locks_both_namespaces() {
            let client = crate::test_utils::create_test_client().await;
            let pn = Jid::pn("12025550123");
            let lid = Jid::lid("100000000000123");
            client
                .add_lid_pn_mapping(
                    &lid.user,
                    &pn.user,
                    crate::lid_pn_cache::LearningSource::Usync,
                )
                .await
                .unwrap();
            client.lid_pn_cache.evict_reverse_for_tests(&lid.user).await;
            assert_eq!(
                <Client as wacore::client::context::SendContextResolver>::get_lid_for_phone(
                    &client, &pn.user
                )
                .await,
                None,
                "setup: planning must reject the non-reciprocal mapping"
            );

            let device = pn.with_device(7);
            let keys = client
                .build_session_lock_keys(std::slice::from_ref(&device))
                .await;
            assert!(keys.contains(&device), "PN session unlocked: {keys:?}");
            assert!(
                keys.contains(&lid.with_device(7)),
                "LID session unlocked: {keys:?}"
            );
            client.signal_shutdown_sync();
        }

        #[tokio::test]
        async fn different_device_locks_are_independent() {
            use std::sync::Arc;
            use std::sync::atomic::{AtomicU32, Ordering};

            let session_locks: crate::cache::Cache<String, Arc<async_lock::Mutex<()>>> =
                crate::cache::Cache::builder().max_capacity(100).build();

            let max_concurrent = Arc::new(AtomicU32::new(0));
            let counter = Arc::new(AtomicU32::new(0));
            let barrier = Arc::new(tokio::sync::Barrier::new(2));

            let keys = ["100000012345678@lid.0", "100000012345678:5@lid.0"];

            let mut handles = Vec::new();
            for key in keys {
                let locks = session_locks.clone();
                let key = key.to_string();
                let c = counter.clone();
                let m = max_concurrent.clone();
                let b = barrier.clone();

                handles.push(tokio::spawn(async move {
                    let mutex: Arc<async_lock::Mutex<()>> = locks
                        .get_with_by_ref(&key, async { Arc::new(async_lock::Mutex::new(())) })
                        .await;
                    // lock_arc(): same reason as above
                    let _guard = mutex.lock_arc().await;

                    let active = c.fetch_add(1, Ordering::SeqCst) + 1;
                    m.fetch_max(active, Ordering::SeqCst);
                    b.wait().await;
                    c.fetch_sub(1, Ordering::SeqCst);
                }));
            }

            for handle in handles {
                handle.await.unwrap();
            }

            assert_eq!(max_concurrent.load(Ordering::SeqCst), 2);
        }

        /// Regression: 1:1 DM recipient must use bare Signal address matching
        /// the receive path. Starts from device-specific JID and verifies
        /// to_non_ad() normalization produces the correct bare key.
        #[tokio::test]
        async fn dm_recipient_uses_bare_address() {
            let client = crate::test_utils::create_test_client().await;

            // Start from device-specific JID, exercise the production path
            let recipient_device33 = Jid::from_str("100000012345678:33@lid").unwrap();
            let own_device_5 = Jid::from_str("999999999999:5@s.whatsapp.net").unwrap();

            // Same normalization as send_message_impl
            let recipient_bare = client
                .resolve_encryption_jid(&recipient_device33)
                .await
                .to_non_ad();

            let all_dm_jids = vec![recipient_bare.clone(), own_device_5.clone()];
            let lock_jids = client.build_session_lock_keys(&all_dm_jids).await;

            // Recipient lock key must be BARE (device 0), matching decrypt path
            assert_eq!(
                recipient_bare.to_protocol_address_string(),
                "100000012345678@lid.0"
            );
            assert!(lock_jids.contains(&recipient_bare));

            // Own device lock key must be device-specific
            assert!(lock_jids.contains(&own_device_5));

            // Device-specific recipient key must NOT be present
            assert!(
                !lock_jids.contains(&recipient_device33),
                "recipient must NOT use device-specific address"
            );
        }

        /// Verify bare normalization deduplicates multiple recipient devices.
        #[test]
        fn bare_normalization_deduplicates_recipient_devices() {
            let devices: Vec<Jid> = [
                "100000012345678@lid",
                "100000012345678:5@lid",
                "100000012345678:33@lid",
            ]
            .iter()
            .map(|s| Jid::from_str(s).unwrap())
            .collect();

            // All collapse to the same bare JID
            let bare: Vec<Jid> = devices.iter().map(|j| j.to_non_ad()).collect();
            assert!(bare.windows(2).all(|w| w[0] == w[1]));
            assert_eq!(
                bare[0].to_protocol_address_string(),
                "100000012345678@lid.0"
            );
        }

        /// Every key handed in ends up locked, and every one is released when
        /// the guards are dropped. The device counts are the three the DM path
        /// actually produces: none (a fan-out that resolved to nothing), one
        /// (a steady 1:1) and several (companion devices in play).
        #[tokio::test]
        async fn taking_guards_locks_every_key_and_releasing_them_frees_every_key() {
            let client = crate::test_utils::create_test_client_with_name("guards_cover").await;

            for count in [0usize, 1, 3] {
                let devices: Vec<Jid> = (0..count)
                    .map(|i| Jid::from_str(&format!("10000001234567{i}:5@lid")).unwrap())
                    .collect();
                let keys = client.build_session_lock_keys(&devices).await;
                assert_eq!(keys.len(), count * 2, "device and primary at count {count}");
                let mutexes = client.session_mutexes_for(&keys).await;

                let guards = client.session_guards_for(&keys).await;
                assert_eq!(
                    guards.len(),
                    keys.len(),
                    "one guard per key at count {count}"
                );
                for (i, mutex) in mutexes.iter().enumerate() {
                    assert!(
                        mutex.try_lock().is_none(),
                        "key {i} of {count} must be held while the guards live"
                    );
                }

                drop(guards);
                for (i, mutex) in mutexes.iter().enumerate() {
                    assert!(
                        mutex.try_lock().is_some(),
                        "key {i} of {count} must be free once the guards are dropped"
                    );
                }
            }
        }

        /// The keys are locked in the order given, which is the sorted order
        /// `build_session_lock_keys` produces. That single global order is the
        /// only thing keeping two sends that overlap on a device from
        /// deadlocking, so acquiring out of order must be observable.
        ///
        /// Blocking the SECOND key and then waiting for the FIRST to become
        /// contended is what pins the order down: a taker that went second-first
        /// would park on the blocked key and never touch the first one.
        #[tokio::test]
        async fn keys_are_locked_in_the_order_they_are_given() {
            let client = crate::test_utils::create_test_client_with_name("guards_order").await;

            let devices: Vec<Jid> = ["100000012345670:5@lid", "100000012345671:5@lid"]
                .iter()
                .map(|s| Jid::from_str(s).unwrap())
                .collect();
            let keys = client.build_session_lock_keys(&devices).await;
            assert_eq!(keys.len(), 4);
            let mutexes = client.session_mutexes_for(&keys).await;

            let blocker = mutexes[1].lock_arc().await;

            let mut taker = tokio::spawn({
                let client = client.clone();
                let keys = keys.clone();
                async move { client.session_guards_for(&keys).await.len() }
            });

            // Bounded work, not a deadline: yield until the first key is taken.
            let mut polls = 0;
            while mutexes[0].try_lock().is_some() {
                polls += 1;
                assert!(
                    polls < 10_000,
                    "the first key was never taken, so acquisition did not start there"
                );
                tokio::task::yield_now().await;
            }
            assert!(
                futures::poll!(&mut taker).is_pending(),
                "the taker must still be parked on the second key"
            );

            drop(blocker);
            assert_eq!(taker.await.expect("taker finishes"), 4);
        }
    }

    // ---- outbound messageSecret capture ---------------------------------

    use crate::store::commands::DeviceCommand;
    use std::sync::Arc;

    async fn seed_pn(client: &Arc<Client>, pn: &str) {
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(pn.parse().expect("pn"))))
            .await;
    }

    async fn seed_pn_and_lid(client: &Arc<Client>, pn: &str, lid: &str) {
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(pn.parse().expect("pn"))))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(lid.parse().expect("lid"))))
            .await;
    }

    pub(super) fn peer_test_account_proto() -> wa::ADVSignedDeviceIdentity {
        {
            let mut proto = wa::ADVSignedDeviceIdentity::default();
            proto.details = Some(vec![0u8; 32]);
            proto.account_signature_key = Some(vec![0u8; 32]);
            proto.account_signature = Some(vec![0u8; 64]);
            proto.device_signature = Some(vec![0u8; 64]);
            proto
        }
    }

    async fn seed_peer_send_state(client: &Arc<Client>, peer: &Jid) {
        use wacore::libsignal::protocol::{
            IdentityKeyPair, KeyPair, PreKeyBundle, SignalProtocolError, UsePQRatchet,
            process_prekey_bundle,
        };

        client
            .persistence_manager
            .process_command(DeviceCommand::SetAccount(Some(peer_test_account_proto())))
            .await;

        let bundle =
            tokio::task::spawn_blocking(|| -> Result<PreKeyBundle, SignalProtocolError> {
                let mut rng = rand::make_rng::<rand::rngs::StdRng>();
                let receiver = IdentityKeyPair::generate(&mut rng);
                let spk = KeyPair::generate(&mut rng);
                let opk = KeyPair::generate(&mut rng);
                let sig = receiver
                    .private_key()
                    .calculate_signature(&spk.public_key.serialize(), &mut rng)?;

                PreKeyBundle::new(
                    1,
                    1u32.into(),
                    Some((1u32.into(), opk.public_key)),
                    1u32.into(),
                    spk.public_key,
                    sig,
                    *receiver.identity_key(),
                )
            })
            .await
            .expect("prekey bundle task")
            .expect("prekey bundle");

        let mut adapter = client.signal_adapter();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        process_prekey_bundle(
            &peer.to_protocol_address(),
            &mut adapter.session_store,
            &mut adapter.identity_store,
            &bundle,
            &mut rng,
            UsePQRatchet::No,
        )
        .await
        .expect("peer session");
    }

    #[tokio::test]
    async fn proven_peer_identity_is_rechecked_after_lock_wait_without_advancing_ratchet() {
        use wacore::libsignal::protocol::{
            IdentityKey, IdentityKeyStore as _, KeyPair, SessionStore as _,
        };
        let client = crate::test_utils::create_test_client_with_name("peer-proof-race").await;
        let peer: Jid = "100000000000009:2@s.whatsapp.net".parse().unwrap();
        seed_peer_send_state(&client, &peer).await;
        let address = peer.to_protocol_address();
        let snapshot = client.persistence_manager.get_device_snapshot();
        let expected = IdentityKeyBytes::from_bytes(
            client
                .signal_cache
                .get_identity(&address, snapshot.backend.as_ref())
                .await
                .unwrap()
                .unwrap()
                .as_ref()
                .try_into()
                .unwrap(),
        );
        let mut adapter = client.signal_adapter();
        let before = adapter
            .session_store
            .load_session(&address)
            .await
            .unwrap()
            .unwrap()
            .serialize()
            .unwrap();
        let session_lock = client.session_lock_for(address.as_str()).await;
        let guard = session_lock.lock().await;
        let message =
            pdo_request_message(wa::message::PeerDataOperationRequestType::HistorySyncOnDemand);
        let mut preparing =
            Box::pin(client.send_peer_branch(&peer, &message, "proof-race", Some(expected)));
        assert!(futures::poll!(&mut preparing).is_pending());
        // A different canonical session owner completes an identity replacement
        // after the primary's preliminary proof check and before encryption.
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        let replacement = KeyPair::generate(&mut rng);
        adapter
            .identity_store
            .save_identity(&address, &IdentityKey::new(replacement.public_key))
            .await
            .unwrap();
        drop(guard);
        let error = match preparing.await {
            Ok(_) => panic!("changed identity must reject before encryption"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("peer identity changed"));
        assert_eq!(
            before,
            adapter
                .session_store
                .load_session(&address)
                .await
                .unwrap()
                .unwrap()
                .serialize()
                .unwrap()
        );

        // Cache equality alone is insufficient: the active SessionRecord may
        // still belong to a different remote identity after replacement.
        let old_key =
            wacore::libsignal::protocol::PublicKey::from_djb_public_key_bytes(expected.as_bytes())
                .unwrap();
        seed_peer_send_state(&client, &peer).await;
        adapter
            .identity_store
            .save_identity(&address, &IdentityKey::new(old_key))
            .await
            .unwrap();
        let before = adapter
            .session_store
            .load_session(&address)
            .await
            .unwrap()
            .unwrap()
            .serialize()
            .unwrap();
        let mut sent = Box::pin(client.wait_for_sent_node(
            crate::client::NodeFilter::tag("message").attr("id", "proof-session-mismatch"),
        ));
        assert!(futures::poll!(&mut sent).is_pending());
        let error = client
            .send_message_impl(
                peer,
                &message,
                SendPipelineOptions {
                    peer: true,
                    expected_peer_identity: Some(expected),
                    request_id: Some("proof-session-mismatch"),
                    ..Default::default()
                },
            )
            .await
            .expect_err("session identity must be checked by the full peer pipeline");
        assert!(error.to_string().contains("peer identity changed"));
        assert!(
            futures::poll!(&mut sent).is_pending(),
            "no wire stanza may be captured"
        );
        assert_eq!(
            before,
            adapter
                .session_store
                .load_session(&address)
                .await
                .unwrap()
                .unwrap()
                .serialize()
                .unwrap()
        );
    }

    fn pdo_request_message(request_type: wa::message::PeerDataOperationRequestType) -> wa::Message {
        {
            let mut proto_ = wa::Message::default();
            proto_.protocol_message = waproto::protobuf::MessageField::some({
                let mut proto_ = wa::message::ProtocolMessage::default();
                proto_.r#type =
                    Some(wa::message::protocol_message::Type::PeerDataOperationRequestMessage);
                proto_.peer_data_operation_request_message =
                    waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::PeerDataOperationRequestMessage::default();
                        proto.peer_data_operation_request_type = Some(request_type);
                        proto
                    });
                proto_
            });
            proto_
        }
    }

    #[tokio::test]
    async fn peer_pdo_send_path_stamps_history_sync_options() {
        let client = crate::test_utils::create_test_client_with_name("peer_pdo_attrs").await;
        let peer: Jid = "100000000000001@s.whatsapp.net".parse().unwrap();
        seed_peer_send_state(&client, &peer).await;

        let request_id = "PDO_PEER_ATTRS_1";
        let waiter = client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", request_id));
        let msg =
            pdo_request_message(wa::message::PeerDataOperationRequestType::HistorySyncOnDemand);

        let result = client
            .send_message_impl(
                peer,
                &msg,
                SendPipelineOptions {
                    request_id: Some(request_id),
                    peer: true,
                    ..Default::default()
                },
            )
            .await;
        assert!(
            result.is_err(),
            "test client has no socket; send should fail after stanza capture"
        );

        let node = tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("sent node should be captured")
            .expect("sent node waiter should resolve");
        assert_eq!(
            node.attrs().optional_string("category").unwrap().as_ref(),
            "peer"
        );
        assert_eq!(
            node.attrs()
                .optional_string("push_priority")
                .unwrap()
                .as_ref(),
            "high_force"
        );
        assert_eq!(
            node.attrs()
                .optional_string("privacy_sensitive")
                .unwrap()
                .as_ref(),
            "1"
        );
    }

    #[tokio::test]
    async fn full_history_sync_sends_a_peer_request_to_the_primary() {
        let client = crate::test_utils::create_test_client_with_name("full_history_sync").await;
        let peer: Jid = "12025550123@s.whatsapp.net".parse().unwrap();
        seed_pn(&client, "12025550123:2@s.whatsapp.net").await;
        seed_peer_send_state(&client, &peer).await;
        client.enter_live_mode_for_tests();

        let request_id = client.generate_message_id();
        let waiter = client.wait_for_sent_node(
            crate::client::NodeFilter::tag("message").attr("id", request_id.as_str()),
        );
        assert!(
            client
                .request_full_history_sync_with_id(None, None, &request_id)
                .await
                .is_err()
        );

        let node = tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("sent node should be captured")
            .expect("sent node waiter should resolve");
        assert_eq!(node.attrs().optional_jid("to").unwrap(), peer);
        assert_eq!(
            node.attrs().optional_string("category").unwrap().as_ref(),
            "peer"
        );
        assert_eq!(
            node.attrs()
                .optional_string("push_priority")
                .unwrap()
                .as_ref(),
            "high"
        );
        assert!(node.attrs().optional_string("privacy_sensitive").is_none());
    }

    #[tokio::test]
    async fn stanza_type_override_sets_wire_type_attr() {
        let client = crate::test_utils::create_test_client_with_name("stanza_type_override").await;
        let peer: Jid = "100000000000003@s.whatsapp.net".parse().unwrap();
        seed_peer_send_state(&client, &peer).await;

        let request_id = "STANZA_TYPE_OVERRIDE_1";
        let waiter = client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", request_id));
        let msg =
            pdo_request_message(wa::message::PeerDataOperationRequestType::HistorySyncOnDemand);

        // Poll is never the type for this message; it can only come from the override.
        let result = client
            .send_message_impl(
                peer,
                &msg,
                SendPipelineOptions {
                    request_id: Some(request_id),
                    peer: true,
                    stanza_type: Some(StanzaType::Poll),
                    ..Default::default()
                },
            )
            .await;
        assert!(
            result.is_err(),
            "test client has no socket; send should fail after stanza capture"
        );

        let node = tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("sent node should be captured")
            .expect("sent node waiter should resolve");
        assert_eq!(
            node.attrs().optional_string("type").unwrap().as_ref(),
            StanzaType::Poll.as_wire()
        );
    }

    /// Shared setup for the DM wire-namespace regression tests: own PN/LID +
    /// account, the peer's LID mapping, device-registry entries for both peer
    /// namespaces and self, offline-sync completion, and a seeded Signal
    /// session for the peer's LID device so the offline fanout can encrypt
    /// without a socket. Returns `(peer_pn, peer_lid)`.
    async fn seed_dm_wire_namespace_state(client: &Arc<Client>) -> (Jid, Jid) {
        let peer_lid: Jid = "555000000000777@lid".parse().unwrap();
        seed_dm_wire_namespace_state_for_peer_lid(client, peer_lid).await
    }

    #[tokio::test]
    async fn a_dm_waits_for_its_own_signal_reservation() {
        use wacore::store::InMemoryBackend;

        let backend = Arc::new(InMemoryBackend::new());
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(backend.clone()).await;
        let (peer, lid) = seed_dm_wire_namespace_state(&client).await;
        client
            .send_message(peer.clone(), wa::Message::text("warm"))
            .await
            .expect("warm DM");

        let target = lid.to_protocol_address();
        let session = client
            .signal_cache
            .peek_session(&target, &*backend)
            .await
            .unwrap()
            .unwrap();
        let mut pending = (*session).clone();
        pending.reserve_sender_chain_counters(pending.reserved_sender_chain_index());
        let unrelated = Jid::new("12025550199", Server::Pn).to_protocol_address();
        client
            .signal_cache
            .put_session(&unrelated, pending.clone())
            .await;

        backend.set_fail_session_writes(true);
        client
            .send_message(peer.clone(), wa::Message::text("covered DM"))
            .await
            .expect("another conversation's reservation must not delay the send");

        client.signal_cache.put_session(&target, pending).await;
        let frames_before = transport.sent_count();
        assert!(
            client
                .send_message(peer, wa::Message::text("needs flush"))
                .await
                .is_err()
        );
        assert_eq!(transport.sent_count(), frames_before);
    }

    async fn seed_dm_wire_namespace_state_for_peer_lid(
        client: &Arc<Client>,
        peer_lid: Jid,
    ) -> (Jid, Jid) {
        use wacore::libsignal::protocol::{
            IdentityKeyPair, KeyPair, PreKeyBundle, SignalProtocolError, UsePQRatchet,
            process_prekey_bundle,
        };

        // A LID-addressed DM requires the device's own PN and LID to be known.
        let own_pn: Jid = "111111111111@s.whatsapp.net".parse().unwrap();
        let own_lid: Jid = "222222222222@lid".parse().unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(own_pn.clone())))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(own_lid)))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetAccount(Some(peer_test_account_proto())))
            .await;

        // The peer is LID-mapped: the wire namespace is then decided solely by
        // the account's migration state.
        let peer_pn: Jid = "100000000000777@s.whatsapp.net".parse().unwrap();
        client
            .add_lid_pn_mapping(
                peer_lid.user.as_str(),
                peer_pn.user.as_str(),
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .expect("seed lid mapping");

        // Pre-seed the device registry for the peer (both namespaces) and self
        // so the offline send resolves the fanout from cache instead of
        // blocking on a network device-list fetch (which would time out with
        // no socket).
        for user in [
            Arc::from(peer_lid.user.as_str()),
            Arc::from(peer_pn.user.as_str()),
            Arc::<str>::from(own_pn.user.as_str()),
        ] {
            client
                .update_device_list(wacore::store::traits::DeviceListRecord {
                    user,
                    devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                })
                .await
                .expect("seed device registry");
        }

        // The test client never connects, so the send's `ensure_e2e_sessions`
        // would otherwise block on `wait_for_offline_delivery_end` until
        // timeout. Enter live state synchronously (the real finisher now runs
        // as a spawned task).
        client.enter_live_mode_for_tests();

        // Seed a Signal session for the peer's LID device so the offline fanout
        // can encrypt without fetching prekeys over the (absent) socket. The
        // session lives under the LID address in both tests: Signal addressing
        // is LID-first regardless of the wire namespace (WAWebSignalAddress).
        let lid_addr = peer_lid.to_non_ad();
        let bundle =
            tokio::task::spawn_blocking(|| -> Result<PreKeyBundle, SignalProtocolError> {
                let mut rng = rand::make_rng::<rand::rngs::StdRng>();
                let receiver = IdentityKeyPair::generate(&mut rng);
                let spk = KeyPair::generate(&mut rng);
                let opk = KeyPair::generate(&mut rng);
                let sig = receiver
                    .private_key()
                    .calculate_signature(&spk.public_key.serialize(), &mut rng)?;
                PreKeyBundle::new(
                    1,
                    1u32.into(),
                    Some((1u32.into(), opk.public_key)),
                    1u32.into(),
                    spk.public_key,
                    sig,
                    *receiver.identity_key(),
                )
            })
            .await
            .expect("prekey bundle task")
            .expect("prekey bundle");
        {
            let mut adapter = client.signal_adapter();
            let mut rng = rand::make_rng::<rand::rngs::StdRng>();
            process_prekey_bundle(
                &lid_addr.to_protocol_address(),
                &mut adapter.session_store,
                &mut adapter.identity_store,
                &bundle,
                &mut rng,
                UsePQRatchet::No,
            )
            .await
            .expect("peer lid session");
        }

        (peer_pn, peer_lid)
    }

    /// Regression for #730: on a 1:1-LID-migrated account, a DM to a
    /// LID-mapped peer must address the outer `<message to>` by LID, matching
    /// the LID `<participants>`. Pre-fix the outer `to` kept the caller's PN,
    /// so a PN-to over LID participants was rejected wholesale by the server
    /// with `ack error="400"` and never delivered (while the send still
    /// returned Ok). WAWebSendMsgCreateFanoutStanza builds the whole stanza
    /// from one CHAT_JID (the LID after migration).
    #[tokio::test]
    async fn dm_to_lid_mapped_peer_addresses_outer_to_by_lid() {
        let client = crate::test_utils::create_test_client_with_name("lid_dm_to").await;
        let (peer_pn, peer_lid) = seed_dm_wire_namespace_state(&client).await;

        // LID wire addressing is gated on the account being 1:1-LID-migrated.
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLidMigrated(true))
            .await;

        let request_id = "LID_DM_TO_1";
        let waiter = client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", request_id));
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };
        // Caller passes the PN form; the resolved namespace must win on the wire.
        let result = client
            .send_message_impl(
                peer_pn.clone(),
                &msg,
                SendPipelineOptions {
                    request_id: Some(request_id),
                    ..Default::default()
                },
            )
            .await;
        assert!(
            result.is_err(),
            "test client has no socket; send captures the stanza then errors"
        );

        let node = tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("sent node should be captured")
            .expect("sent node waiter should resolve");

        // The fix: outer `<message to>` is the LID, not the caller's PN.
        let to_str = node
            .attrs()
            .optional_string("to")
            .expect("message has a to")
            .into_owned();
        let to_jid: Jid = to_str.parse().expect("to parses");
        assert!(
            to_jid.is_lid(),
            "outer <message to> must be LID to match the LID participants, got {to_str}"
        );
        assert_eq!(
            to_jid.user.as_str(),
            peer_lid.user.as_str(),
            "outer to user must be the peer LID"
        );
        // #1924: the number the caller addressed rides along, so our other
        // devices can name the new LID chat.
        assert_eq!(
            node.attrs().optional_string("peer_recipient_pn").as_deref(),
            Some(peer_pn.to_non_ad().to_string().as_str()),
            "a LID-addressed DM must carry the peer's number"
        );

        // Uniformity guard: every <participants>/<to> is LID too (no mix).
        let participants = node
            .get_optional_child("participants")
            .expect("stanza has participants");
        let entries = participants.children().expect("participants has children");
        assert!(
            !entries.is_empty(),
            "fanout must target at least the recipient"
        );
        for entry in entries {
            let pj: Jid = entry
                .attrs()
                .optional_string("jid")
                .expect("participant jid")
                .parse()
                .expect("participant jid parses");
            assert!(
                pj.is_lid(),
                "participant {pj} must be LID (uniform namespace)"
            );
        }
    }

    /// #1924: a caller that already holds the LID still gets the peer's number
    /// on the stanza, from the stored LID-PN mapping, as WA Web resolves it
    /// with `getPhoneNumber(chatJid)`.
    #[tokio::test]
    async fn dm_addressed_by_lid_carries_mapped_peer_recipient_pn() {
        let client = crate::test_utils::create_test_client_with_name("lid_dm_peer_pn").await;
        let (peer_pn, peer_lid) = seed_dm_wire_namespace_state(&client).await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLidMigrated(true))
            .await;

        let request_id = "LID_DM_PEER_PN_1";
        let waiter = client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", request_id));
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };
        let result = client
            .send_message_impl(
                peer_lid.to_non_ad(),
                &msg,
                SendPipelineOptions {
                    request_id: Some(request_id),
                    ..Default::default()
                },
            )
            .await;
        assert!(
            result.is_err(),
            "test client has no socket; send captures the stanza then errors"
        );

        let node = tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("sent node should be captured")
            .expect("sent node waiter should resolve");
        assert_eq!(
            node.attrs().optional_string("peer_recipient_pn").as_deref(),
            Some(peer_pn.to_non_ad().to_string().as_str()),
        );
    }

    /// Regression for #941: an account that is NOT 1:1-LID-migrated must keep
    /// DM wire addressing on PN even with a cached LID mapping — the server
    /// 400-nacks LID-addressed DMs from unmigrated accounts. WA Web only
    /// addresses 1:1 chats by LID once `Lid1X1MigrationUtils.isLidMigrated()`.
    #[tokio::test]
    async fn dm_from_unmigrated_account_addresses_outer_to_by_pn() {
        let client = crate::test_utils::create_test_client_with_name("pn_dm_to").await;
        let (peer_pn, _peer_lid) = seed_dm_wire_namespace_state(&client).await;

        let request_id = "PN_DM_TO_1";
        let waiter = client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", request_id));
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };
        let result = client
            .send_message_impl(
                peer_pn.clone(),
                &msg,
                SendPipelineOptions {
                    request_id: Some(request_id),
                    ..Default::default()
                },
            )
            .await;
        assert!(
            result.is_err(),
            "test client has no socket; send captures the stanza then errors"
        );

        let node = tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("sent node should be captured")
            .expect("sent node waiter should resolve");

        let to_str = node
            .attrs()
            .optional_string("to")
            .expect("message has a to")
            .into_owned();
        let to_jid: Jid = to_str.parse().expect("to parses");
        assert!(
            to_jid.is_pn(),
            "outer <message to> must stay PN on an unmigrated account, got {to_str}"
        );
        assert!(
            node.attrs().optional_string("peer_recipient_pn").is_none(),
            "a PN-addressed DM already names the number"
        );
        assert_eq!(
            to_jid.user.as_str(),
            peer_pn.user.as_str(),
            "outer to user must be the peer PN"
        );

        // Uniformity guard: every <participants>/<to> is PN too (no mix).
        let participants = node
            .get_optional_child("participants")
            .expect("stanza has participants");
        let entries = participants.children().expect("participants has children");
        assert!(
            !entries.is_empty(),
            "fanout must target at least the recipient"
        );
        for entry in entries {
            let pj: Jid = entry
                .attrs()
                .optional_string("jid")
                .expect("participant jid")
                .parse()
                .expect("participant jid parses");
            assert!(
                pj.is_pn(),
                "participant {pj} must be PN (uniform namespace)"
            );
        }
    }

    /// Newsletter JIDs must be rejected at the E2E send path root (covers the
    /// mis-routed pin/edit/revoke producers that call send_message_impl directly).
    #[tokio::test]
    async fn newsletter_jid_rejected_on_e2e_send_path() {
        let client = crate::test_utils::create_test_client_with_name("newsletter_e2e_guard").await;
        let channel: Jid = "120363000000000001@newsletter".parse().unwrap();
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("x".to_string());
            proto
        };
        let err = client
            .send_message_impl(channel, &msg, SendPipelineOptions::default())
            .await
            .expect_err("newsletter JID must be rejected on the E2E send path");
        assert!(
            err.to_string().to_lowercase().contains("newsletter"),
            "error should name the newsletter mis-route, got: {err}"
        );
    }

    /// The pin producer routes through send_message_impl, so a newsletter pin is
    /// rejected rather than building an encrypted fanout against a channel.
    #[tokio::test]
    async fn pin_message_rejects_newsletter() {
        let client = crate::test_utils::create_test_client_with_name("newsletter_pin_guard").await;
        let channel: Jid = "120363000000000002@newsletter".parse().unwrap();
        let key = {
            let mut proto = wa::MessageKey::default();
            proto.remote_jid = Some(channel.to_string());
            proto.from_me = Some(true);
            proto.id = Some("MID".to_string());
            proto.participant = None;
            proto
        };
        let err = client
            .pin_message_raw(channel, key, PinDuration::Days7)
            .await
            .expect_err("pinning a newsletter message must be rejected");
        assert!(
            err.to_string().to_lowercase().contains("newsletter"),
            "error should name the newsletter mis-route, got: {err}"
        );
    }

    /// Newsletter edit: plaintext `<message edit="3">` keyed by server_id, with the
    /// new content in `<plaintext>`. Keyed by the message id STRING (not server_id),
    /// and a text edit carries no mediatype.
    #[test]
    fn build_newsletter_edit_node_emits_plaintext_edit() {
        use waproto::protobuf::Message as _;
        let to: Jid = "120363000000000001@newsletter".parse().unwrap();
        let content = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("edited text".to_string());
            proto
        };
        let node =
            build_newsletter_edit_node(&to, "3EB0EDITTARGET", NewsletterEdit::Edit(&content));

        let mut a = node.attrs();
        assert_eq!(a.optional_string("id").unwrap().as_ref(), "3EB0EDITTARGET");
        assert_eq!(a.optional_string("type").unwrap().as_ref(), "text");
        assert_eq!(a.optional_string("edit").unwrap().as_ref(), "3");

        let pt = node
            .get_optional_child("plaintext")
            .expect("plaintext child");
        assert!(
            pt.attrs().optional_string("mediatype").is_none(),
            "a text edit must not carry a mediatype attr"
        );
        let bytes = match pt.content.as_ref() {
            Some(NodeContent::Bytes(b)) => b.clone(),
            other => panic!("expected plaintext bytes, got {other:?}"),
        };
        let decoded = wa::Message::decode_from_slice(bytes.as_slice()).expect("decode plaintext");
        assert_eq!(decoded.conversation.as_deref(), Some("edited text"));
    }

    /// Media newsletter edit: type="media" + `<plaintext mediatype="image">`.
    #[test]
    fn build_newsletter_edit_node_media_edit() {
        let to: Jid = "120363000000000001@newsletter".parse().unwrap();
        let content = {
            let mut proto = wa::Message::default();
            proto.image_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ImageMessage::default();
                proto.caption = Some("new caption".to_string());
                proto
            });
            proto
        };
        let node = build_newsletter_edit_node(&to, "3EB0MEDIA", NewsletterEdit::Edit(&content));

        let mut a = node.attrs();
        assert_eq!(a.optional_string("id").unwrap().as_ref(), "3EB0MEDIA");
        assert_eq!(a.optional_string("type").unwrap().as_ref(), "media");
        assert_eq!(a.optional_string("edit").unwrap().as_ref(), "3");
        let pt = node
            .get_optional_child("plaintext")
            .expect("plaintext child");
        assert_eq!(
            pt.attrs().optional_string("mediatype").unwrap().as_ref(),
            "image"
        );
    }

    /// Newsletter revoke: plaintext `<message type="text" edit="8">` keyed by the
    /// message id STRING, with an empty `<plaintext>`.
    #[test]
    fn build_newsletter_edit_node_revoke_is_empty_plaintext() {
        let to: Jid = "120363000000000002@newsletter".parse().unwrap();
        let node = build_newsletter_edit_node(&to, "3EB0REVOKETARGET", NewsletterEdit::Revoke);

        let mut a = node.attrs();
        assert_eq!(
            a.optional_string("id").unwrap().as_ref(),
            "3EB0REVOKETARGET"
        );
        assert_eq!(a.optional_string("type").unwrap().as_ref(), "text");
        assert_eq!(a.optional_string("edit").unwrap().as_ref(), "8");

        let pt = node
            .get_optional_child("plaintext")
            .expect("plaintext child");
        let empty = match pt.content.as_ref() {
            None => true,
            Some(NodeContent::Bytes(b)) => b.is_empty(),
            _ => false,
        };
        assert!(empty, "revoke must carry an empty plaintext");
    }

    /// The public newsletter().edit_message wrapper emits the plaintext edit stanza
    /// keyed by the message id it was given.
    #[tokio::test]
    async fn newsletter_edit_message_wrapper_sends_plaintext_edit() {
        let client = crate::test_utils::create_test_client_with_name("nl_edit_wrap").await;
        let channel: Jid = "120363000000000001@newsletter".parse().unwrap();
        let waiter =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("edit", "3"));
        let content = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("edited".to_string());
            proto
        };
        // No socket on the test client: send_node captures the node, then errors.
        let _ = client
            .newsletter()
            .edit_message_raw(&channel, "TARGETMID", content)
            .await;

        let node = tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("sent node captured")
            .expect("waiter resolves");
        let mut a = node.attrs();
        assert_eq!(a.optional_string("id").unwrap().as_ref(), "TARGETMID");
        assert_eq!(a.optional_string("edit").unwrap().as_ref(), "3");
    }

    /// The newsletter edit/revoke methods reject non-newsletter JIDs, so a misuse
    /// cannot send plaintext content to a DM/group (it would not be E2E-encrypted).
    #[tokio::test]
    async fn newsletter_edit_revoke_reject_non_newsletter_jid() {
        let client = crate::test_utils::create_test_client_with_name("nl_reject_nonchannel").await;
        let dm: Jid = "5511999999999@s.whatsapp.net".parse().unwrap();
        let group: Jid = "120363000000000009@g.us".parse().unwrap();

        let e1 = client
            .newsletter()
            .edit_message_raw(&dm, "MID", {
                let mut proto = wa::Message::default();
                proto.conversation = Some("x".to_string());
                proto
            })
            .await
            .expect_err("edit_message must reject a DM JID");
        assert!(e1.to_string().to_lowercase().contains("newsletter"));

        let e2 = client
            .newsletter()
            .revoke_message_raw(&group, "MID")
            .await
            .expect_err("revoke_message must reject a group JID");
        assert!(e2.to_string().to_lowercase().contains("newsletter"));
    }

    /// An empty message_id (NewsletterMessage.message_id may be empty if the server
    /// omitted the id) is rejected rather than sending a target-less id="" stanza.
    #[tokio::test]
    async fn newsletter_edit_revoke_reject_empty_message_id() {
        let client = crate::test_utils::create_test_client_with_name("nl_reject_empty_id").await;
        let channel: Jid = "120363000000000001@newsletter".parse().unwrap();

        let e1 = client
            .newsletter()
            .edit_message_raw(&channel, "", {
                let mut proto = wa::Message::default();
                proto.conversation = Some("x".to_string());
                proto
            })
            .await
            .expect_err("edit_message must reject an empty message_id");
        assert!(e1.to_string().to_lowercase().contains("message_id"));

        let e2 = client
            .newsletter()
            .revoke_message_raw(&channel, "")
            .await
            .expect_err("revoke_message must reject an empty message_id");
        assert!(e2.to_string().to_lowercase().contains("message_id"));
    }

    #[tokio::test]
    async fn persist_outbound_msg_secret_writes_under_chat_sender_id() {
        let client = crate::test_utils::create_test_client_with_name("secret_chat_id").await;
        seed_pn(&client, "5511000000001:0@s.whatsapp.net").await;
        let chat: Jid = "5511777776666@s.whatsapp.net".parse().unwrap();
        let sender: Jid = "5511000000001:0@s.whatsapp.net".parse().unwrap();
        let secret = crate::MessageSecret::from_bytes([0x55u8; 32]);
        client
            .persist_outbound_msg_secret(
                &chat,
                &sender,
                "MID_1",
                &secret,
                wacore::msg_secret::RetentionClass::Text,
                SendInstant::now(),
            )
            .await;
        client.msg_secret_buffer.wait_flushed().await;
        let got = client
            .persistence_manager
            .backend()
            .get_msg_secret(
                "5511777776666@s.whatsapp.net",
                "5511000000001@s.whatsapp.net",
                "MID_1",
            )
            .await
            .expect("get");
        assert_eq!(got.as_ref().map(|s| s.as_slice()), Some(secret.as_slice()));
    }

    #[tokio::test]
    async fn persist_outbound_msg_secret_strips_devices_in_key() {
        let client = crate::test_utils::create_test_client_with_name("secret_strip").await;
        let chat_with_dev: Jid = "5511777776666:7@s.whatsapp.net".parse().unwrap();
        let sender_with_dev: Jid = "5511000000001:3@s.whatsapp.net".parse().unwrap();
        client
            .persist_outbound_msg_secret(
                &chat_with_dev,
                &sender_with_dev,
                "MID_4",
                &crate::MessageSecret::from_bytes([2u8; 32]),
                wacore::msg_secret::RetentionClass::Text,
                SendInstant::now(),
            )
            .await;
        client.msg_secret_buffer.wait_flushed().await;
        let got = client
            .persistence_manager
            .backend()
            .get_msg_secret(
                "5511777776666@s.whatsapp.net",
                "5511000000001@s.whatsapp.net",
                "MID_4",
            )
            .await
            .unwrap();
        assert_eq!(
            got.as_ref().map(|s| s.as_slice()),
            Some(&[2u8; 32][..]),
            "chat and sender must be stored non-AD"
        );
    }

    #[tokio::test]
    async fn dm_sender_identity_picks_lid_for_bot_else_pn() {
        let client = crate::test_utils::create_test_client_with_name("dm_id_pick").await;
        seed_pn_and_lid(
            &client,
            "5511000000001:0@s.whatsapp.net",
            "999888777666555:0@lid",
        )
        .await;
        let bot_chat: Jid = "867051314767696@bot".parse().unwrap();
        let pn_chat: Jid = "5511777776666@s.whatsapp.net".parse().unwrap();
        let lid_chat: Jid = "111222333444555@lid".parse().unwrap();
        assert_eq!(
            client
                .dm_sender_identity_for(&bot_chat)
                .await
                .map(|j| j.to_non_ad_string()),
            Some("999888777666555@lid".to_string()),
            "bot chats must resolve to our LID"
        );
        assert_eq!(
            client
                .dm_sender_identity_for(&pn_chat)
                .await
                .map(|j| j.to_non_ad_string()),
            Some("5511000000001@s.whatsapp.net".to_string()),
            "PN chats must resolve to our PN"
        );
        // LID-DM is presently routed under PN; flagged as a follow-up only
        // because production hasn't surfaced it. Documented behaviour.
        assert_eq!(
            client
                .dm_sender_identity_for(&lid_chat)
                .await
                .map(|j| j.to_non_ad_string()),
            Some("5511000000001@s.whatsapp.net".to_string()),
        );
    }

    /// Regression for Codex P2 (LID-mode group bot replies): the persisted
    /// sender must match whatever `prepare_group_stanza` picked for the
    /// group's addressing_mode, surfaced via `PreparedGroupStanza.sender_identity`.
    #[tokio::test]
    async fn persist_uses_group_sender_identity_for_lid_mode_groups() {
        let client = crate::test_utils::create_test_client_with_name("secret_lid_group").await;
        seed_pn_and_lid(
            &client,
            "5511000000001:0@s.whatsapp.net",
            "999888777666555:0@lid",
        )
        .await;
        // Simulate a LID-mode group: addressing identity is our LID, not PN.
        let group_chat: Jid = "120363021033254949@g.us".parse().unwrap();
        let lid_sender: Jid = "999888777666555:0@lid".parse().unwrap();
        let secret = crate::MessageSecret::from_bytes([0x4Du8; 32]);
        client
            .persist_outbound_msg_secret(
                &group_chat,
                &lid_sender,
                "GROUP_MID",
                &secret,
                wacore::msg_secret::RetentionClass::Text,
                SendInstant::now(),
            )
            .await;
        client.msg_secret_buffer.wait_flushed().await;
        let got = client
            .persistence_manager
            .backend()
            .get_msg_secret(
                "120363021033254949@g.us",
                "999888777666555@lid",
                "GROUP_MID",
            )
            .await
            .unwrap();
        assert_eq!(
            got.as_ref().map(|s| s.as_slice()),
            Some(secret.as_slice()),
            "LID-mode group secrets must key under our LID, not PN"
        );
        let under_pn = client
            .persistence_manager
            .backend()
            .get_msg_secret(
                "120363021033254949@g.us",
                "5511000000001@s.whatsapp.net",
                "GROUP_MID",
            )
            .await
            .unwrap();
        assert!(
            under_pn.is_none(),
            "LID-mode group must NOT key under our PN"
        );
    }

    /// Regression: `wacore::send::prepare_dm_stanza` mints the
    /// `message_secret` on a CLONE of the caller's message. Verify the secret
    /// is surfaced via `PreparedDmStanza.message_secret` so the post-send hook
    /// can persist it -- without this an original-message-based check would
    /// miss every ordinary outbound bot prompt.
    #[test]
    fn prepared_dm_stanza_exposes_generated_message_secret() {
        use wacore::reporting_token::generate_reporting_token;

        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi bot".into());
            proto
        };
        let to: Jid = "867051314767696@bot".parse().unwrap();
        let result = generate_reporting_token(&msg, "MID_X", &to, &to, None);
        assert!(
            result.is_some(),
            "ordinary text messages must produce a reporting token + secret"
        );
        let result = result.unwrap();
        // PreparedDmStanza/PreparedGroupStanza carry this exact array through to
        // send_message_impl, which calls persist_outbound_msg_secret with it.
        assert_eq!(result.message_secret.as_bytes().len(), 32);
    }

    /// A send names its message once and every downstream stage reads that same
    /// name: the wire stanza, the phash ack-waiter, the outbound messageSecret
    /// and the returned `SendResult`. A non-ASCII id is used on purpose — a
    /// truncating or byte-indexing copy anywhere in that chain would show up
    /// here and nowhere else.
    #[tokio::test]
    async fn one_id_names_the_stanza_the_waiter_the_secret_and_the_result() {
        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        let (peer_pn, _peer_lid) = seed_dm_wire_namespace_state(&client).await;

        let message_id = "ID_ünïcødé_✅_ONE";
        let result = client
            .send_message_with_options(
                peer_pn.clone(),
                {
                    let mut proto = wa::Message::default();
                    proto.conversation = Some("hi".into());
                    proto
                },
                SendOptions::default().with_message_id(crate::MessageId::new(message_id).unwrap()),
            )
            .await
            .expect("connected test client should complete the send");

        assert_eq!(
            result.message_id, message_id,
            "result carries the caller id"
        );
        assert_eq!(result.to, peer_pn, "result carries the caller target");

        let waiters = client.response_waiters_guard();
        assert!(
            waiters.contains_key(message_id),
            "the phash ack-waiter must be keyed by the send's own id"
        );
        assert_eq!(waiters.len(), 1, "no second entry under another spelling");
        drop(waiters);

        let secret = client.msg_secret_buffer.lookup(
            &peer_pn.to_non_ad_string(),
            &client.pn().expect("own pn").to_non_ad_string(),
            message_id,
        );
        assert!(
            secret.is_some(),
            "the outbound messageSecret must be bound to the same id"
        );
    }

    /// A DM's `SendResult` carries the recipient fan-out; every other send
    /// shape leaves it `None` rather than reporting a DM's numbers for a
    /// question it did not ask. The count itself is covered in wacore, against
    /// the real fan-out; what this pins is that it survives the trip out
    /// through `send_message_impl` instead of being dropped at the boundary.
    #[tokio::test]
    async fn a_dm_result_carries_its_recipient_fanout() {
        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        let (peer_pn, _peer_lid) = seed_dm_wire_namespace_state(&client).await;

        let result = client
            .send_message(peer_pn.clone(), {
                let mut proto = wa::Message::default();
                proto.conversation = Some("hi".into());
                proto
            })
            .await
            .expect("connected test client should complete the send");

        let fanout = result
            .recipient_fanout
            .expect("a DM must report what its recipient half reached");
        assert_eq!(
            fanout.encrypted, fanout.addressed,
            "this fixture keys every device, so nothing was lost"
        );
        assert!(!fanout.is_partial());
        assert!(!fanout.skipped_primary);
    }

    /// A status reaction borrows the DM branch but keeps `status@broadcast` as
    /// the result's chat, so the fan-out it happens to compute describes the
    /// status author's devices and not the send the caller made. Reporting it
    /// would invite a caller to apply a DM's delivery policy to a status.
    #[tokio::test]
    async fn a_status_reaction_reports_no_recipient_fanout() {
        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        let (peer_pn, _peer_lid) = seed_dm_wire_namespace_state(&client).await;

        let reaction = {
            let mut proto = wa::Message::default();
            proto.reaction_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ReactionMessage::default();
                proto.key = waproto::protobuf::MessageField::some({
                    let mut proto = wa::MessageKey::default();
                    proto.remote_jid = Some(Jid::status_broadcast().to_string());
                    proto.from_me = Some(false);
                    proto.id = Some("STATUSPOST1".into());
                    proto.participant = Some(peer_pn.to_string());
                    proto
                });
                proto.text = Some("\u{1f44d}".into());
                proto
            });
            proto
        };

        let result = client
            .send_message(Jid::status_broadcast(), reaction)
            .await
            .expect("a status reaction fans out to the author's devices");

        assert_eq!(result.to, Jid::status_broadcast(), "the chat is the status");
        assert!(
            result.recipient_fanout.is_none(),
            "a status send must not describe itself in a DM's terms"
        );
    }

    /// A status reaction to status@broadcast excludes hosted devices (:99@hosted / :99@hosted.lid)
    /// from the fanout, even when the author's device list includes them.
    #[tokio::test]
    async fn a_status_reaction_excludes_hosted_devices() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let (peer_pn, _peer_lid) = seed_dm_wire_namespace_state(&client).await;

        client
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user: peer_pn.user.clone().into(),
                devices: [
                    wacore::store::traits::DeviceInfo::new(0, None),
                    wacore::store::traits::DeviceInfo::new(99, None).with_hosting(true),
                ]
                .into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .expect("seed peer device list with hosted device");

        let reaction = {
            let mut proto = wa::Message::default();
            proto.reaction_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ReactionMessage::default();
                proto.key = waproto::protobuf::MessageField::some({
                    let mut proto = wa::MessageKey::default();
                    proto.remote_jid = Some(Jid::status_broadcast().to_string());
                    proto.from_me = Some(false);
                    proto.id = Some("STATUSPOST_HOSTED".into());
                    proto.participant = Some(peer_pn.to_string());
                    proto
                });
                proto.text = Some("\u{1f44d}".into());
                proto
            });
            proto
        };

        let result = client
            .send_message(Jid::status_broadcast(), reaction)
            .await
            .expect("a status reaction fans out to author devices excluding hosted");

        assert_eq!(result.to, Jid::status_broadcast());
        assert!(result.recipient_fanout.is_none());

        let last_index = transport.sent_count() - 1;
        let stanza = crate::test_utils::decode_sent_iq(&transport, last_index).await;
        let node = stanza.get();
        let participants = node
            .get_optional_child("participants")
            .expect("status stanza must carry participants");
        let children = participants
            .children()
            .expect("participants must list fanout entries");
        assert!(!children.is_empty(), "participants must not be empty");
        // Real wire shape: bare `<to jid="peer@s.whatsapp.net"/>` user
        // entries (plus any device-level `<participant>` SKDM entries).
        // The seeded primary must appear as a non-hosted entry for the
        // peer user, and no entry may be a hosted device.
        let mut primary_seen = false;
        for child in children {
            let Some(jid) = child.attrs().optional_jid("jid") else {
                continue;
            };
            assert!(
                !jid.is_hosted(),
                "status fanout must not include hosted devices: {jid}"
            );
            assert!(
                !(jid.is_same_user_as(&peer_pn) && jid.device() == 99),
                "status fanout must not include the hosted device: {jid}"
            );
            if jid.device() == 0
                && !jid.is_hosted()
                && (jid.is_same_user_as(&peer_pn) || jid.is_same_user_as(&_peer_lid))
            {
                primary_seen = true;
            }
        }
        assert!(
            primary_seen,
            "status fanout must include the seeded primary device"
        );
    }

    /// `SendResult::message` is the message as the pipeline encoded it: the
    /// caller's content plus what the send applied on the caller's behalf
    /// (here the expiration from `SendOptions`), and without the
    /// reporting-token context the wire plaintext gains, which the outbound
    /// secret buffer holds instead. A host that shares one client between
    /// several consumers reads this to show the others what one of them sent,
    /// because WhatsApp echoes a send to every device except the sending one.
    #[tokio::test]
    async fn a_result_carries_the_message_as_the_send_encoded_it() {
        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        let (peer_pn, _peer_lid) = seed_dm_wire_namespace_state(&client).await;

        let result = client
            .send_message_with_options(
                peer_pn.clone(),
                {
                    let mut proto = wa::Message::default();
                    proto.extended_text_message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::ExtendedTextMessage::default();
                        proto.text = Some("hi".into());
                        proto
                    });
                    proto
                },
                SendOptions::default().with_ephemeral_expiration(86_400),
            )
            .await
            .expect("connected test client should complete the send");

        let sent = result
            .message
            .extended_text_message
            .as_option()
            .expect("the content the caller passed");
        assert_eq!(sent.text.as_deref(), Some("hi"));
        assert_eq!(
            sent.context_info.as_option().and_then(|c| c.expiration),
            Some(86_400),
            "what the send applied on the caller's behalf is part of what it reports"
        );
        assert!(
            result.message.message_context_info.is_unset(),
            "the reporting-token context is spliced onto the wire plaintext, \
             not onto the reported message"
        );
        assert!(
            client
                .msg_secret_buffer
                .lookup(
                    &peer_pn.to_non_ad_string(),
                    &client.pn().expect("own pn").to_non_ad_string(),
                    result.message_id.as_str(),
                )
                .is_some(),
            "the secret the wire copy carries is still held for the message's add-ons"
        );
    }

    /// An edit's result describes the edit: the stanza it went out under and
    /// the protocol message this crate wrapped the caller's content in. The
    /// stanza id is the edit's own (the original's would be deduplicated away
    /// by the server) unless the caller borrowed one through `EditOptions`.
    #[tokio::test]
    async fn an_edit_reports_its_own_stanza_and_the_container_it_built() {
        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        let (peer_pn, _peer_lid) = seed_dm_wire_namespace_state(&client).await;
        let waiter = client.wait_for_sent_node(
            crate::client::NodeFilter::tag("message")
                .attr("edit", EditAttribute::MessageEdit.to_string_val()),
        );

        let result = client
            .edit_message_raw(
                peer_pn.clone(),
                "ORIGINAL",
                wa::Message::text("new"),
                EditOptions::default(),
            )
            .await
            .expect("connected test client should complete the edit");

        let stanza = tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("the edit reaches the wire")
            .expect("sent node waiter resolves");
        assert_eq!(
            stanza.attrs().optional_string("id").as_deref(),
            Some(result.message_id.as_str()),
            "the result is named by the stanza the edit went out under"
        );
        assert_ne!(
            result.message_id, "ORIGINAL",
            "an edit is named by its own id, or the server drops it as a duplicate"
        );
        assert_eq!(result.to, peer_pn);
        let container = result
            .message
            .protocol_message
            .as_option()
            .expect("the edit is a protocol message");
        assert_eq!(
            container.r#type,
            Some(wa::message::protocol_message::Type::MessageEdit)
        );
        assert_eq!(
            container.key.as_option().and_then(|k| k.id.as_deref()),
            Some("ORIGINAL"),
            "keyed by the message being edited"
        );
        assert_eq!(
            container
                .edited_message
                .as_option()
                .and_then(|m| m.conversation.as_deref()),
            Some("new"),
            "carrying the caller's replacement content"
        );

        let borrowed = client
            .edit_message_raw(
                peer_pn.clone(),
                "ORIGINAL",
                wa::Message::text("newer"),
                EditOptions {
                    stanza_id: Some(crate::StanzaId::new("BORROWED").unwrap()),
                },
            )
            .await
            .expect("connected test client should complete the edit");
        assert_eq!(
            borrowed.message_id, "BORROWED",
            "a borrowed stanza id is what the edit was named with"
        );
    }

    /// The sends that build their whole message inside this crate (a revoke,
    /// a pin, a poll) report it the same way, so a caller sees what each put in
    /// the chat without re-implementing the builder that made it.
    #[tokio::test]
    async fn a_revoke_a_pin_and_a_poll_report_the_message_this_crate_built() {
        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        let (peer_pn, _peer_lid) = seed_dm_wire_namespace_state(&client).await;

        let revoke = client
            .revoke_message_raw(peer_pn.clone(), "TARGET", RevokeType::Sender)
            .await
            .expect("connected test client should complete the revoke");
        assert_ne!(
            revoke.message_id, "TARGET",
            "a revoke is named by its own id, not the target's"
        );
        assert_eq!(revoke.to, peer_pn);
        let container = revoke
            .message
            .protocol_message
            .as_option()
            .expect("the revoke is a protocol message");
        assert_eq!(
            container.r#type,
            Some(wa::message::protocol_message::Type::Revoke)
        );
        let key = container.key.as_option().expect("keyed by the target");
        assert_eq!(key.id.as_deref(), Some("TARGET"));
        assert_eq!(key.from_me, Some(true));
        assert_eq!(
            key.remote_jid.as_deref(),
            Some(peer_pn.to_string().as_str())
        );

        let target = {
            let mut proto = wa::MessageKey::default();
            proto.remote_jid = Some(peer_pn.to_string());
            proto.from_me = Some(true);
            proto.id = Some("TARGET".into());
            proto.participant = None;
            proto
        };
        let pin = client
            .pin_message_raw(peer_pn.clone(), target.clone(), PinDuration::Days30)
            .await
            .expect("connected test client should complete the pin");
        let pinned = pin
            .message
            .pin_in_chat_message
            .as_option()
            .expect("the pin is a pinInChatMessage");
        assert_eq!(
            pinned.r#type,
            Some(wa::message::pin_in_chat_message::Type::PinForAll)
        );
        assert_eq!(pinned.key.as_option(), Some(&target));
        assert_eq!(
            pin.message
                .message_context_info
                .as_option()
                .and_then(|c| c.message_add_on_duration_in_secs),
            Some(PinDuration::Days30.as_secs()),
            "the duration the pin was sent with"
        );

        let options = ["yes".to_string(), "no".to_string()];
        let created = client
            .polls()
            .create(peer_pn.clone(), "lunch?", &options, 1)
            .await
            .expect("connected test client should complete the poll");
        let poll = created.send_result();
        let secret = created.secret();
        let creation = poll
            .message
            .poll_creation_message_v3
            .as_option()
            .expect("a single-select poll is the v3 shape");
        assert_eq!(creation.name.as_deref(), Some("lunch?"));
        assert_eq!(creation.options.len(), 2);
        assert_eq!(
            poll.message
                .message_context_info
                .as_option()
                .and_then(|c| c.message_secret.as_deref()),
            Some(secret.as_bytes().as_slice()),
            "a poll's own secret is part of the message it built, so the wire \
             copy and the reported one agree on it"
        );
    }

    /// `@c.us` is a spelling of the phone namespace; a caller that names a
    /// recipient that way is naming a PN user, and the send must treat it as
    /// one end to end. Left alone it misses `is_pn()` everywhere that matters,
    /// most damagingly in the pre-key fetch, whose response is matched back by
    /// whole jid and so reports every bundle as absent.
    #[tokio::test]
    async fn a_legacy_namespace_recipient_is_sent_as_a_phone_user() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let (peer_pn, _peer_lid) = seed_dm_wire_namespace_state(&client).await;
        let legacy: Jid = format!("{}@c.us", peer_pn.user).parse().unwrap();

        let message_id = "LEGACYNSDM1";
        client
            .send_message_with_options(
                legacy,
                {
                    let mut proto = wa::Message::default();
                    proto.conversation = Some("hi".into());
                    proto
                },
                SendOptions::default().with_message_id(crate::MessageId::new(message_id).unwrap()),
            )
            .await
            .expect("a legacy-spelled recipient is a recipient");

        let stanza = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let stanza = stanza.get();
        assert_eq!(stanza.tag, "message");
        // The raw attribute, before parsing: `optional_jid` would resolve
        // `@c.us` back to `Server::Pn` and pass on a stanza that still spelled
        // it the old way, which is the regression this is here to catch.
        let to_raw = stanza
            .attrs()
            .optional_string("to")
            .expect("the stanza names its chat")
            .to_string();
        assert_eq!(
            to_raw,
            format!("{}@s.whatsapp.net", peer_pn.user),
            "the legacy spelling must not reach the wire"
        );
    }

    /// The exclude list: only what the refresh added is resent. A device the
    /// send reached has its copy, and one the refresh dropped is not worth a
    /// second attempt, so neither belongs in the delta.
    #[test]
    fn only_the_devices_a_refresh_adds_are_resent() {
        let peer_primary: Jid = "5511900000090:0@s.whatsapp.net".parse().unwrap();
        let peer_new: Jid = "5511900000090:4@s.whatsapp.net".parse().unwrap();
        let peer_gone: Jid = "5511900000090:9@s.whatsapp.net".parse().unwrap();
        let own_companion: Jid = "5511900000091:2@s.whatsapp.net".parse().unwrap();

        let addressed = [peer_primary.clone(), peer_gone.clone()];
        let fresh = [
            peer_primary.clone(),
            peer_new.clone(),
            own_companion.clone(),
        ];

        assert_eq!(
            devices_missed_by_send(&addressed, &[], &fresh, None),
            vec![peer_new, own_companion],
            "a device the send reached stays out, and one it lost is not chased"
        );
        assert!(
            devices_missed_by_send(&addressed, &[], &addressed, None).is_empty(),
            "an unchanged list resends nothing"
        );
        assert!(
            devices_missed_by_send(&fresh, &[], &[], None).is_empty(),
            "a refresh that found nothing resends nothing"
        );
    }

    /// Addressed is not reached. A device the fan-out named but could not
    /// encrypt for holds no copy of the message, so excluding it from the
    /// delta would leave it with nothing on exactly the send this PR exists
    /// to make visible.
    #[test]
    fn a_device_the_fanout_could_not_encrypt_for_is_still_resent() {
        let peer_primary: Jid = "5511900000092:0@s.whatsapp.net".parse().unwrap();
        let peer_companion: Jid = "5511900000092:5@s.whatsapp.net".parse().unwrap();

        let addressed = [peer_primary.clone(), peer_companion.clone()];
        let unreached = [peer_primary.clone()];

        assert_eq!(
            devices_missed_by_send(&addressed, &unreached, &addressed, None),
            vec![peer_primary],
            "the device that never got ciphertext is the one to resend to"
        );
        assert!(
            devices_missed_by_send(&addressed, &[], &addressed, None).is_empty(),
            "and it is excluded again once it has encrypted"
        );
    }

    /// A DM whose ack disagrees on the phash re-resolves the peer's device list
    /// from the server, which is the first half of the repair: WA Web answers
    /// the same ack with `fetchResendMissingKeys` + `syncDeviceListJob` before
    /// enqueueing its resend. Before this the mismatch only dropped caches, so
    /// the divergence was not acted on until some later send happened to
    /// re-resolve.
    #[tokio::test]
    async fn a_dm_phash_mismatch_re_resolves_the_peer_device_list() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let (peer_pn, _peer_lid) = seed_dm_wire_namespace_state(&client).await;

        let message_id = "DMPHASHMISMATCH1";
        client
            .send_message_with_options(
                peer_pn.clone(),
                {
                    let mut proto = wa::Message::default();
                    proto.conversation = Some("hi".into());
                    proto
                },
                SendOptions::default().with_message_id(crate::MessageId::new(message_id).unwrap()),
            )
            .await
            .expect("the send itself succeeds");

        let frames_before_ack = transport.sent_count();
        assert!(
            deliver_dm_ack(&client, message_id, "2:notwhatwesent"),
            "the send's waiter must claim its own ack"
        );

        let usync = wait_for_peer_device_query(&transport, frames_before_ack, &peer_pn).await;
        assert!(
            usync,
            "a disagreeing phash must ask the server for the device list again"
        );
    }

    #[tokio::test]
    async fn scheduled_dm_phash_mismatch_refreshes_devices_when_the_caller_gets_the_ack() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(
                    wacore::iq::abprops::web::SCHEDULED_MESSAGES_SENDER_ENABLED.code,
                    "true".into(),
                )]
                .into_iter(),
            )
            .await;
        let capture =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").with_child("meta"));
        let send_at = client.runtime.wall_time_secs_u64() + 7200;
        let expected_peer = peer.clone();
        let mut prepared = client
            .scheduled()
            .prepare(peer, wa::Message::text("later"), send_at)
            .unwrap();
        let frames_before_ack = std::cell::Cell::new(transport.sent_count());
        let (result, ()) = tokio::join!(prepared.publish(), async {
            let stanza = tokio::time::timeout(std::time::Duration::from_secs(3), capture)
                .await
                .unwrap()
                .unwrap();
            let id = stanza.attrs().optional_string("id").unwrap();
            frames_before_ack.set(transport.sent_count());
            let ack = NodeBuilder::new("ack")
                .attr("class", "message")
                .attr("id", id.as_ref())
                .attr("phash", "2:delta")
                .build();
            assert!(client.handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&ack)));
        },);
        assert_eq!(
            result.unwrap().acknowledgement,
            crate::ScheduledAcknowledgement::Indeterminate
        );
        assert!(
            wait_for_peer_device_query(&transport, frames_before_ack.get(), &expected_peer).await
        );
    }

    #[tokio::test]
    async fn scheduled_group_phash_repair_keeps_the_reveal_key_off_the_repair_stanza() {
        use crate::client::NodeFilter;
        use wacore::iq::abprops::web;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let fixture = GroupSendFixture::new().await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = &fixture.client;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let initial = client.wait_for_sent_node(
            NodeFilter::tag("message")
                .attr("id", id.as_str())
                .with_child("meta"),
        );
        let repair = client.wait_for_sent_node(
            NodeFilter::tag("message")
                .attr("id", id.as_str())
                .attr("device_fanout", "false"),
        );
        let missed = fixture.member.with_device(2);
        crate::test_utils::seed_peer_session(client, &missed).await;

        let timeout = std::time::Duration::from_secs(3);
        let (result, ()) = tokio::join!(prepared.publish(), async {
            tokio::time::timeout(timeout, initial)
                .await
                .unwrap()
                .unwrap();
            let user: Arc<str> = fixture.member.user.as_str().into();
            client
                .device_registry_cache
                .raw_insert_for_tests(
                    user.clone(),
                    Arc::new(DeviceListRecord {
                        user,
                        devices: [DeviceInfo::new(0, None), DeviceInfo::new(2, None)].into(),
                        timestamp: wacore::time::now_secs(),
                        phash: None,
                        raw_id: None,
                    }),
                )
                .await;
            let generation = client
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire);
            *client
                .pending_group_device_resync
                .refresh(generation, &fixture.group)
                .lock()
                .await = Some(true);
            assert!(fixture.deliver_ack(id.as_str(), Some("2:delta")).await);
        });
        assert_eq!(
            result.unwrap().acknowledgement,
            crate::ScheduledAcknowledgement::Indeterminate
        );

        let stanza = tokio::time::timeout(timeout, repair)
            .await
            .unwrap()
            .unwrap();
        assert!(stanza.get_optional_child("meta").is_none());
        let participants = stanza.get_optional_child("participants").unwrap();
        let Some(NodeContent::Nodes(targets)) = participants.content.as_ref() else {
            panic!("repair participants must contain the missed device");
        };
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].attrs().optional_jid("jid"), Some(missed));
    }

    #[tokio::test]
    async fn scheduled_unschedule_preserves_repairs_until_it_can_reach_the_wire() {
        use crate::{MessageId, MessageRef, ScheduledAcknowledgement};

        for fail_during_write in [false, true] {
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
            crate::test_utils::authenticate_iq_test_client(&client);
            let (peer, _) = seed_dm_wire_namespace_state(&client).await;
            let id = MessageId::new("SCHEDULE-TO-CANCEL").unwrap();
            let generation = client
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire);
            let (_, repair) =
                client
                    .pending_group_device_resync
                    .start_message(generation, &peer, id.as_str());
            let target = MessageRef::new(&peer, id, None, true).unwrap();

            if fail_during_write {
                transport.fail_next_sends(1);
            } else {
                *client.noise_socket.lock().unwrap() = None;
            }

            let outcome = client.scheduled().unschedule(&target, "test-key").await;
            if fail_during_write {
                assert_eq!(
                    outcome.unwrap().acknowledgement,
                    ScheduledAcknowledgement::Indeterminate
                );
                assert_eq!(transport.failed_sends(), 1);
            } else {
                assert!(outcome.is_err());
            }
            assert_eq!(repair.is_aborted(), fail_during_write);
        }
    }

    #[tokio::test]
    async fn scheduled_unschedule_cancels_repairs_before_its_ack_and_survives_caller_drop() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        let id = crate::MessageId::new("SCHEDULE-WAITING-FOR-CANCEL-ACK").unwrap();
        let generation = client
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let (_, repair) =
            client
                .pending_group_device_resync
                .start_message(generation, &peer, id.as_str());

        let index = transport.sent_count();
        let task = tokio::spawn(async move {
            let target = crate::MessageRef::new(&peer, id, None, true).unwrap();
            client.scheduled().unschedule(&target, "test-key").await
        });
        let wire = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            crate::test_utils::decode_sent_iq(&transport, index),
        )
        .await
        .unwrap();
        assert_eq!(
            wire.get().attrs().optional_string("edit").as_deref(),
            Some("7")
        );
        assert!(!task.is_finished());
        assert!(repair.is_aborted());
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
    }

    #[tokio::test]
    async fn scheduled_dm_phash_resend_preserves_publication_and_targets_only_the_missed_device() {
        use crate::features::scheduled::{ScheduledKind, ScheduledRetry, ScheduledWire};

        let (client, _) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, peer_lid) = seed_dm_wire_namespace_state(&client).await;
        let own_companion = client
            .persistence_manager
            .get_device_snapshot()
            .lid
            .as_ref()
            .unwrap()
            .with_device(2);
        for (id, missed) in [
            ("SCHEDULE-DELTA-PEER", peer_lid.with_device(2)),
            ("SCHEDULE-DELTA-OWN", own_companion),
        ] {
            crate::test_utils::seed_peer_session(&client, &missed).await;
            let key_id = "synthetic-reveal-id";
            let mut message = wa::Message::default();
            message.image_message.get_or_insert_default().caption = Some("later".into());
            let sealed = wacore::scheduled::seal(message, key_id.into(), &mut rand::rng()).unwrap();
            let scheduled_at = client.runtime.wall_time_secs() + 7200;
            let key = sealed.reveal_key;
            let repair = ScheduledDmRepair {
                generation: client
                    .connection_generation
                    .load(std::sync::atomic::Ordering::Acquire),
                identity: group_repair::GroupIdentitySnapshot::capture(&client),
                message: Arc::new(sealed.message),
                meta: ScheduledDmRepairMeta::Publish {
                    wire: ScheduledWire::new(
                        ScheduledRetry {
                            kind: ScheduledKind::Image,
                            scheduled_at,
                        },
                        sealed.reporting_content,
                        sealed.message_secret,
                    ),
                    key: key.clone(),
                },
            };
            let capture =
                client.wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id));
            client
                .resend_scheduled_dm(
                    &peer,
                    id,
                    DmRepairTargets {
                        recipient: peer_lid.clone(),
                        uncovered: vec![missed.clone()],
                        cold_outcome: None,
                        original_peer: Some(DmOriginalPeer {
                            address: peer_lid.clone(),
                            primary: None,
                        }),
                        upgrade: None,
                    },
                    repair,
                    Arc::new(futures::future::AbortHandle::new_pair().0),
                )
                .await
                .unwrap();
            let stanza = tokio::time::timeout(std::time::Duration::from_secs(3), capture)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                stanza.attrs().optional_string("type").as_deref(),
                Some("media")
            );
            assert_eq!(
                stanza.attrs().optional_string("device_fanout").as_deref(),
                Some("false")
            );
            assert_eq!(stanza.attrs().optional_jid("to"), Some(peer_lid.clone()));
            assert_eq!(
                stanza.attrs().optional_jid("peer_recipient_pn"),
                Some(peer.clone())
            );
            let participants = stanza
                .get_optional_child("participants")
                .unwrap()
                .children()
                .unwrap();
            assert_eq!(participants.len(), 1);
            assert_eq!(participants[0].attrs().optional_jid("jid"), Some(missed));
            let enc = participants[0].get_optional_child("enc").unwrap();
            assert_eq!(
                enc.attrs().optional_string("mediatype").as_deref(),
                Some("image")
            );
            let meta = stanza.get_optional_child("meta").unwrap();
            assert_eq!(meta.attrs().optional_u64("st"), Some(scheduled_at as u64));
            let node = meta.get_optional_child("key").unwrap();
            assert_eq!(
                node.attrs().optional_string("rkid").as_deref(),
                Some(key_id)
            );
            let NodeContent::Bytes(bytes) = node.content.as_ref().unwrap() else {
                panic!("expected a binary key");
            };
            assert_eq!(bytes.as_slice(), key.as_bytes());
        }
    }

    /// #2252: a DM unschedule repair resends the cancel itself: `edit="7"`
    /// plus the unschedule meta (rkid only, no key bytes, no `st`), exactly
    /// the extra node the original cancel stanza carried.
    #[tokio::test]
    async fn scheduled_dm_cancel_resend_carries_unschedule_meta_and_edit() {
        let (client, _) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, peer_lid) = seed_dm_wire_namespace_state(&client).await;
        let missed = peer_lid.with_device(2);
        crate::test_utils::seed_peer_session(&client, &missed).await;
        let mut message = wa::Message::default();
        let mut protocol = wa::message::ProtocolMessage::default();
        protocol.r#type = Some(wa::message::protocol_message::Type::MESSAGE_UNSCHEDULE);
        message.protocol_message = Some(protocol).into();
        let repair = ScheduledDmRepair {
            generation: client
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire),
            identity: group_repair::GroupIdentitySnapshot::capture(&client),
            message: Arc::new(message),
            meta: ScheduledDmRepairMeta::Cancel {
                reveal_key_id: "synthetic-reveal-id".into(),
            },
        };
        let id = "SCHEDULE-CANCEL-DELTA";
        let capture =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id));
        client
            .resend_scheduled_dm(
                &peer,
                id,
                DmRepairTargets {
                    recipient: peer_lid.clone(),
                    uncovered: vec![missed.clone()],
                    cold_outcome: None,
                    original_peer: Some(DmOriginalPeer {
                        address: peer_lid.clone(),
                        primary: None,
                    }),
                    upgrade: None,
                },
                repair,
                Arc::new(futures::future::AbortHandle::new_pair().0),
            )
            .await
            .unwrap();
        let stanza = tokio::time::timeout(std::time::Duration::from_secs(3), capture)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stanza.attrs().optional_string("edit").as_deref(), Some("7"));
        assert_eq!(
            stanza.attrs().optional_string("device_fanout").as_deref(),
            Some("false")
        );
        assert_eq!(stanza.attrs().optional_jid("to"), Some(peer_lid.clone()));
        let participants = stanza
            .get_optional_child("participants")
            .unwrap()
            .children()
            .unwrap();
        assert_eq!(participants.len(), 1);
        assert_eq!(participants[0].attrs().optional_jid("jid"), Some(missed));
        let meta = stanza.get_optional_child("meta").unwrap();
        assert_eq!(
            meta.attrs().optional_string("type").as_deref(),
            Some("scheduled_message")
        );
        assert_eq!(
            meta.attrs().optional_u64("st"),
            None,
            "an unschedule meta carries no scheduled-at stamp"
        );
        let node = meta.get_optional_child("key").unwrap();
        assert_eq!(
            node.attrs().optional_string("rkid").as_deref(),
            Some("synthetic-reveal-id")
        );
        assert!(
            node.content.is_none(),
            "an unschedule meta key carries no key bytes"
        );
    }

    /// #2252: a DM unschedule owns its ack like a publish does, so a phash
    /// mismatch settles Indeterminate and drives the DM device refresh
    /// instead of reporting a plain Accepted.
    #[tokio::test]
    async fn a_dm_unschedule_phash_mismatch_goes_indeterminate_and_refreshes_devices() {
        use crate::ScheduledAcknowledgement;
        use wacore::iq::abprops::web;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;

        let target = crate::MessageRef::new(
            &peer,
            crate::MessageId::new("SCHEDULED-DM-ORIGINAL").unwrap(),
            None,
            true,
        )
        .unwrap();
        let capture =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("edit", "7"));
        let scheduled = client.scheduled();
        let frames_before_ack = std::cell::Cell::new(transport.sent_count());
        let (cancelled, ()) =
            tokio::join!(scheduled.unschedule(&target, "test-reveal-id"), async {
                let stanza = tokio::time::timeout(std::time::Duration::from_secs(3), capture)
                    .await
                    .unwrap()
                    .unwrap();
                let meta = stanza.get_optional_child("meta").unwrap();
                let key = meta.get_optional_child("key").unwrap();
                assert_eq!(
                    key.attrs().optional_string("rkid").as_deref(),
                    Some("test-reveal-id"),
                    "the original cancel carries the unschedule meta"
                );
                let id = stanza.attrs().optional_string("id").unwrap();
                frames_before_ack.set(transport.sent_count());
                let ack = NodeBuilder::new("ack")
                    .attr("class", "message")
                    .attr("id", id.as_ref())
                    .attr("phash", "2:delta")
                    .build();
                assert!(
                    client.handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&ack))
                );
            });
        assert_eq!(
            cancelled.unwrap().acknowledgement,
            ScheduledAcknowledgement::Indeterminate
        );
        assert!(
            wait_for_peer_device_query(&transport, frames_before_ack.get(), &peer).await,
            "the mismatch drives the DM device refresh that finds missed devices"
        );
    }

    /// Group repair retains a group snapshot rather than taking the DM retry route.
    #[tokio::test]
    async fn a_group_phash_mismatch_arms_no_dm_resend() {
        let fixture = GroupSendFixture::new().await;
        let message_id = "GROUPPHASHNODMRESEND";
        fixture.send_with_id(message_id).await;

        let waiter = fixture
            .client
            .response_waiters_guard()
            .remove(message_id)
            .expect("the group send registered its phash waiter");
        let crate::client::ResponseWaiter::GroupPhash(waiter, devices) = waiter else {
            panic!("a phash send registers a phash waiter");
        };
        assert!(
            waiter.dm_devices.is_none(),
            "a group send must not carry a DM exclude list"
        );
        assert!(!devices.devices.devices().is_empty());
    }

    /// WA Web (`WAWebSendGroupSkmsgJob`) returns before `markHasSenderKey`
    /// when the ack carries 420 or 421: the stanza, SKDM included, was
    /// rejected, so its recipients must be re-targeted by the next send.
    #[tokio::test]
    async fn a_rejected_group_send_unmarks_its_skdm_recipients() {
        let fixture = GroupSendFixture::new().await;
        let message_id = "GROUPSKDMNACK421";
        fixture.send_with_id(message_id).await;
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(true),
            "the cold send distributed and marked the member"
        );

        assert!(fixture.deliver_nack(message_id, "421"));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while fixture.member_has_sender_key().await == Some(true) {
            assert!(
                std::time::Instant::now() < deadline,
                "a 421-rejected SKDM must not leave its recipients marked"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            fixture
                .client
                .get_group_cache()
                .get(&fixture.group)
                .await
                .is_none(),
            "a stale addressing mode must force a full group re-query"
        );
    }

    /// Issue #2388: a LID-mode group whose roster carries a legacy
    /// PN-addressed participant resolves that member's devices in the PN
    /// namespace. Refreshing the group metadata does not change the roster
    /// shape, so the PN devices rode every stanza under
    /// `addressing_mode="lid"` and the server nacked 421 forever, with a
    /// full SKDM redistribution on each attempt. WA Web drops the
    /// unconvertible devices before sending; the stanza must therefore
    /// carry only LID recipients, and the follow-up send must be warm
    /// (no `<participants>` redistribution at all).
    #[tokio::test]
    async fn lid_group_send_never_emits_pn_recipients() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let fixture = GroupSendFixture::new_lid(2).await;
        let client = &fixture.client;
        let legacy_pn = Jid::pn("5511000099999");
        client
            .device_registry_cache
            .raw_insert_for_tests(
                Arc::from(legacy_pn.user.as_str()),
                Arc::new(DeviceListRecord {
                    user: Arc::from(legacy_pn.user.as_str()),
                    devices: [DeviceInfo::new(0, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                }),
            )
            .await;
        crate::test_utils::seed_peer_session(client, &legacy_pn).await;

        let cached = client
            .get_group_cache()
            .get(&fixture.group)
            .await
            .expect("group metadata");
        let mut lid_to_pn_map = std::collections::HashMap::new();
        for participant in &cached.participants {
            if let Some(pn) = cached.phone_jid_for_lid_user(&participant.user) {
                lid_to_pn_map.insert(participant.user.clone(), pn.clone());
            }
        }
        let mut participants = cached.participants.clone();
        participants.push(legacy_pn.clone());
        client
            .get_group_cache()
            .insert(
                fixture.group.clone(),
                Arc::new(GroupRoutingInfo::with_lid_to_pn_map(
                    participants,
                    AddressingMode::Lid,
                    lid_to_pn_map,
                )),
            )
            .await;

        let capture = client.wait_for_sent_node(
            crate::client::NodeFilter::tag("message").attr("id", "LIDGROUPMIXED1"),
        );
        let send = fixture.send_with_id("LIDGROUPMIXED1");
        let stanza = tokio::join!(
            send,
            tokio::time::timeout(std::time::Duration::from_secs(5), capture)
        )
        .1
        .expect("stanza must reach the wire")
        .expect("capture must resolve");
        assert_eq!(
            stanza.attrs().optional_string("addressing_mode").as_deref(),
            Some("lid")
        );
        let participants = stanza
            .get_optional_child("participants")
            .expect("cold send distributes");
        let targets = participants.children().expect("participant targets");
        assert!(!targets.is_empty(), "cold send targets the LID members");
        for target in targets {
            let jid = target.attrs().optional_jid("jid").expect("target jid");
            assert!(
                jid.is_lid(),
                "LID-mode stanza must not carry PN recipients, got {jid}"
            );
            assert_ne!(jid.user, legacy_pn.user);
        }
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(true),
            "the cold send distributed and marked the LID member"
        );

        let capture = client.wait_for_sent_node(
            crate::client::NodeFilter::tag("message").attr("id", "LIDGROUPMIXED2"),
        );
        let send = fixture.send_with_id("LIDGROUPMIXED2");
        let warm = tokio::join!(
            send,
            tokio::time::timeout(std::time::Duration::from_secs(5), capture)
        )
        .1
        .expect("warm stanza must reach the wire")
        .expect("capture must resolve");
        assert!(
            warm.get_optional_child("participants").is_none(),
            "the follow-up send is warm: no SKDM redistribution storm"
        );
    }

    /// PR #2392 review thread: in a PN-mode group, a roster member addressed
    /// by LID whose pair verifies reciprocally (`Lold`/`P`) is normalized to
    /// its PN wire device at resolve time. A remap of `P` to a newer LID
    /// landing between that verification and session planning must not
    /// rebind the member: the SKDM stays encrypted under the verified
    /// `Lold` session, while the wire `<to>` keeps the PN roster form.
    /// Split into the same steps a send performs (resolve, remap, prepare)
    /// so the interleaving is deterministic.
    #[tokio::test]
    async fn pn_group_converted_member_keeps_verified_lid_session_after_remap() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::libsignal::protocol::SessionStore as _;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        async fn session_bytes(client: &Arc<Client>, jid: &Jid) -> Vec<u8> {
            let adapter = client.signal_adapter();
            adapter
                .session_store
                .load_session(&jid.to_protocol_address())
                .await
                .unwrap()
                .expect("seeded peer session")
                .serialize()
                .unwrap()
        }

        let fixture = GroupSendFixture::new().await;
        let client = &fixture.client;
        let snapshot = client.persistence_manager.get_device_snapshot();
        let own_pn = snapshot.pn.clone().expect("fixture own pn");
        let own_lid = snapshot.lid.clone().expect("fixture own lid");

        let lold = Jid::lid("200000000000099");
        let lnew = Jid::lid("200000000000100");
        let phone = Jid::pn("5511000099998");
        client
            .lid_pn_cache
            .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                lold.user.to_string(),
                phone.user.to_string(),
                1,
                crate::lid_pn_cache::LearningSource::Usync,
            ))
            .await;
        client
            .device_registry_cache
            .raw_insert_for_tests(
                Arc::from(lold.user.as_str()),
                Arc::new(DeviceListRecord {
                    user: Arc::from(lold.user.as_str()),
                    devices: [DeviceInfo::new(0, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                }),
            )
            .await;
        crate::test_utils::seed_peer_session(client, &lold).await;
        crate::test_utils::seed_peer_session(client, &lnew).await;

        let cached = client
            .get_group_cache()
            .get(&fixture.group)
            .await
            .expect("group metadata");
        let mut participants = cached.participants.clone();
        participants.push(lold.clone());
        let info = Arc::new(GroupRoutingInfo::new(participants, AddressingMode::Pn));
        client
            .get_group_cache()
            .insert(fixture.group.clone(), Arc::clone(&info))
            .await;

        let resolved = client
            .resolve_group_devices_memoized(&fixture.group, &info, &own_pn)
            .await
            .expect("resolve should succeed");
        let wire_phone = phone.with_device(0);
        assert!(
            resolved.devices().contains(&wire_phone),
            "verified member resolves to its PN wire device, got {:?}",
            resolved.devices()
        );
        assert!(
            resolved.devices().iter().all(|d| !d.is_lid()),
            "PN-mode fan-out stays PN on the wire, got {:?}",
            resolved.devices()
        );

        let lold_before = session_bytes(client, &lold).await;
        let lnew_before = session_bytes(client, &lnew).await;

        // The remap lands after verification, before planning.
        client
            .lid_pn_cache
            .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                lnew.user.to_string(),
                phone.user.to_string(),
                2,
                crate::lid_pn_cache::LearningSource::Usync,
            ))
            .await;

        let message = wa::Message::text("hi");
        let mut adapter = client.signal_adapter();
        let mut stores = adapter.as_signal_stores();
        let prepared = wacore::send::prepare_group_stanza(
            &*client.runtime,
            &mut stores,
            &**client,
            wacore::send::GroupStanzaRequest {
                group: &info,
                own_jid: &own_pn,
                own_lid: &own_lid,
                account: snapshot.account.as_deref(),
                to: &fixture.group,
                message: &message,
                message_id: "REMAPRACE1",
                force_distribution: false,
                distribution_targets: Some(vec![wire_phone.clone()]),
                distribution_policy: wacore::send::SenderKeyDistributionPolicy::PrimaryRequired,
                phash_devices: Some(&resolved),
                edit: None,
                extra_nodes: &[],
                pre_encoded: None,
            },
        )
        .await
        .expect("prepare should reach the SKDM fan-out");

        let participants = prepared
            .node
            .get_optional_child("participants")
            .expect("SKDM distribution node");
        let targets = participants.children().expect("participant targets");
        assert_eq!(targets.len(), 1);
        assert_eq!(
            targets[0].attrs().optional_jid("jid"),
            Some(wire_phone),
            "wire addressing keeps the PN roster form"
        );
        assert_ne!(
            session_bytes(client, &lold).await,
            lold_before,
            "SKDM must encrypt under the verified Lold session"
        );
        assert_eq!(
            session_bytes(client, &lnew).await,
            lnew_before,
            "a post-verification remap must not rebind the member to Lnew"
        );
    }

    /// Same verified member, wider distribution list: an uncovered plain PN
    /// device rides along in the same SKDM fan-out. Its presence must not
    /// discard the converted member's frozen binding, and the uncovered
    /// device itself keeps planning's per-device LID upgrade lookup.
    #[tokio::test]
    async fn pn_group_frozen_binding_survives_an_uncovered_distribution_target() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::libsignal::protocol::SessionStore as _;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        async fn session_bytes(client: &Arc<Client>, jid: &Jid) -> Vec<u8> {
            let adapter = client.signal_adapter();
            adapter
                .session_store
                .load_session(&jid.to_protocol_address())
                .await
                .unwrap()
                .expect("seeded peer session")
                .serialize()
                .unwrap()
        }

        async fn has_session(client: &Arc<Client>, jid: &Jid) -> bool {
            let adapter = client.signal_adapter();
            adapter
                .session_store
                .load_session(&jid.to_protocol_address())
                .await
                .unwrap()
                .is_some()
        }

        let fixture = GroupSendFixture::new().await;
        let client = &fixture.client;
        let snapshot = client.persistence_manager.get_device_snapshot();
        let own_pn = snapshot.pn.clone().expect("fixture own pn");
        let own_lid = snapshot.lid.clone().expect("fixture own lid");

        let lold = Jid::lid("200000000000099");
        let lnew = Jid::lid("200000000000100");
        let phone = Jid::pn("5511000099998");
        let extra_lid = Jid::lid("200000000000098");
        let extra_phone = Jid::pn("5511000099997");
        for (lid, pn, ts) in [
            (lold.user.to_string(), phone.user.to_string(), 1),
            (extra_lid.user.to_string(), extra_phone.user.to_string(), 1),
        ] {
            client
                .lid_pn_cache
                .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                    lid,
                    pn,
                    ts,
                    crate::lid_pn_cache::LearningSource::Usync,
                ))
                .await;
        }
        client
            .device_registry_cache
            .raw_insert_for_tests(
                Arc::from(lold.user.as_str()),
                Arc::new(DeviceListRecord {
                    user: Arc::from(lold.user.as_str()),
                    devices: [DeviceInfo::new(0, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                }),
            )
            .await;
        crate::test_utils::seed_peer_session(client, &lold).await;
        crate::test_utils::seed_peer_session(client, &lnew).await;
        crate::test_utils::seed_peer_session(client, &extra_lid).await;

        let cached = client
            .get_group_cache()
            .get(&fixture.group)
            .await
            .expect("group metadata");
        let mut participants = cached.participants.clone();
        participants.push(lold.clone());
        let info = Arc::new(GroupRoutingInfo::new(participants, AddressingMode::Pn));
        client
            .get_group_cache()
            .insert(fixture.group.clone(), Arc::clone(&info))
            .await;

        let resolved = client
            .resolve_group_devices_memoized(&fixture.group, &info, &own_pn)
            .await
            .expect("resolve should succeed");
        let wire_phone = phone.with_device(0);
        let extra_wire = extra_phone.with_device(0);
        assert!(
            resolved.devices().contains(&wire_phone),
            "verified member resolves to its PN wire device, got {:?}",
            resolved.devices()
        );
        assert!(
            !resolved.devices().contains(&extra_wire),
            "the uncovered device is outside the resolved phash set"
        );
        assert_eq!(
            resolved.frozen_signal_for(&wire_phone),
            Some(&lold),
            "the converted member froze its verified LID at resolve time"
        );
        assert_eq!(resolved.frozen_signal_for(&extra_wire), None);

        let lold_before = session_bytes(client, &lold).await;
        let lnew_before = session_bytes(client, &lnew).await;
        let extra_before = session_bytes(client, &extra_lid).await;

        client
            .lid_pn_cache
            .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                lnew.user.to_string(),
                phone.user.to_string(),
                2,
                crate::lid_pn_cache::LearningSource::Usync,
            ))
            .await;

        let message = wa::Message::text("hi");
        let mut adapter = client.signal_adapter();
        let mut stores = adapter.as_signal_stores();
        let prepared = wacore::send::prepare_group_stanza(
            &*client.runtime,
            &mut stores,
            &**client,
            wacore::send::GroupStanzaRequest {
                group: &info,
                own_jid: &own_pn,
                own_lid: &own_lid,
                account: snapshot.account.as_deref(),
                to: &fixture.group,
                message: &message,
                message_id: "REMAPRACE2",
                force_distribution: false,
                distribution_targets: Some(vec![extra_wire.clone(), wire_phone.clone()]),
                distribution_policy: wacore::send::SenderKeyDistributionPolicy::PrimaryRequired,
                phash_devices: Some(&resolved),
                edit: None,
                extra_nodes: &[],
                pre_encoded: None,
            },
        )
        .await
        .expect("prepare should reach the SKDM fan-out");

        let participants = prepared
            .node
            .get_optional_child("participants")
            .expect("SKDM distribution node");
        let targets = participants.children().expect("participant targets");
        assert_eq!(targets.len(), 2);
        let mut wire_targets: Vec<Jid> = targets
            .iter()
            .map(|target| target.attrs().optional_jid("jid").expect("target jid"))
            .collect();
        wire_targets.sort_by(|a, b| a.user.cmp(&b.user));
        let mut expected = vec![extra_wire.clone(), wire_phone.clone()];
        expected.sort_by(|a, b| a.user.cmp(&b.user));
        assert_eq!(wire_targets, expected, "wire addressing is unchanged");
        assert_ne!(
            session_bytes(client, &lold).await,
            lold_before,
            "the uncovered target must not discard the frozen Lold binding"
        );
        assert_eq!(
            session_bytes(client, &lnew).await,
            lnew_before,
            "a post-verification remap must not rebind the member to Lnew"
        );
        assert_ne!(
            session_bytes(client, &extra_lid).await,
            extra_before,
            "the uncovered PN device keeps its LID upgrade lookup"
        );
        assert!(
            !has_session(client, &extra_phone).await,
            "the uncovered device encrypts under its LID session, not a new PN one"
        );
    }

    /// #2244: a cancel owns its ack and carries no `ScheduledWire`, so it used
    /// to get no repair context. A cold cancel that distributes an SKDM and is
    /// rejected with 421 must still un-mark its recipients.
    #[tokio::test]
    async fn a_rejected_unschedule_unmarks_its_skdm_recipients() {
        use crate::ScheduledAcknowledgement;
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let fixture = GroupSendFixture::new().await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = &fixture.client;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let target = crate::MessageRef::new(
            &fixture.group,
            crate::MessageId::new("SCHEDULED-ORIGINAL").unwrap(),
            None,
            true,
        )
        .unwrap();
        let scheduled = client.scheduled();
        let capture =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("edit", "7"));
        let (cancelled, ()) = tokio::join!(scheduled.unschedule(&target, "test-key"), async {
            let stanza = tokio::time::timeout(Duration::from_secs(3), capture)
                .await
                .unwrap()
                .unwrap();
            assert!(
                stanza.get_optional_child("participants").is_some(),
                "the cold cancel distributes the sender key"
            );
            // The epilogue marks after the write; the real ack can only
            // follow it, so wait for the marking before rejecting.
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while fixture.member_has_sender_key().await != Some(true) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the cold cancel marks its SKDM recipients"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let id = stanza.attrs().optional_string("id").unwrap();
            assert!(fixture.deliver_nack(&id, "421"));
        });
        assert_eq!(
            cancelled.unwrap().acknowledgement,
            ScheduledAcknowledgement::Rejected { code: "421".into() }
        );

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while fixture.member_has_sender_key().await == Some(true) {
            assert!(
                std::time::Instant::now() < deadline,
                "a 421-rejected cancel must not leave its SKDM recipients marked"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            client.get_group_cache().get(&fixture.group).await.is_none(),
            "a stale addressing mode must force a full group re-query"
        );
    }

    /// #2244: WA Web's group skmsg job resends on any phash mismatch, an
    /// unschedule included, with scheduled metadata left off the resend.
    /// The repair stanza carries the cancel's `edit="7"` and no `<meta>`, so
    /// a device that missed the original cancel still gets the protocol
    /// message its receive path dispatches on.
    #[tokio::test]
    async fn a_group_unschedule_phash_mismatch_resends_the_cancel() {
        use crate::ScheduledAcknowledgement;
        use crate::client::NodeFilter;
        use std::time::Duration;
        use wacore::iq::abprops::web;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let fixture = GroupSendFixture::new().await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = &fixture.client;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let target = crate::MessageRef::new(
            &fixture.group,
            crate::MessageId::new("SCHEDULED-ORIGINAL").unwrap(),
            None,
            true,
        )
        .unwrap();
        let missed = fixture.member.with_device(2);
        crate::test_utils::seed_peer_session(client, &missed).await;

        let initial = client.wait_for_sent_node(NodeFilter::tag("message").attr("edit", "7"));
        let repair =
            client.wait_for_sent_node(NodeFilter::tag("message").attr("device_fanout", "false"));
        let timeout = Duration::from_secs(5);
        let scheduled = client.scheduled();
        let (cancelled, cancel_id) =
            tokio::join!(scheduled.unschedule(&target, "test-key"), async {
                let stanza = tokio::time::timeout(Duration::from_secs(3), initial)
                    .await
                    .unwrap()
                    .unwrap();
                let id = stanza.attrs().optional_string("id").unwrap().into_owned();
                let user: Arc<str> = fixture.member.user.as_str().into();
                client
                    .device_registry_cache
                    .raw_insert_for_tests(
                        user.clone(),
                        Arc::new(DeviceListRecord {
                            user,
                            devices: [DeviceInfo::new(0, None), DeviceInfo::new(2, None)].into(),
                            timestamp: wacore::time::now_secs(),
                            phash: None,
                            raw_id: None,
                        }),
                    )
                    .await;
                let generation = client
                    .connection_generation
                    .load(std::sync::atomic::Ordering::Acquire);
                *client
                    .pending_group_device_resync
                    .refresh(generation, &fixture.group)
                    .lock()
                    .await = Some(true);
                assert!(fixture.deliver_ack(&id, Some("2:delta")).await);
                id
            });
        assert_eq!(
            cancelled.unwrap().acknowledgement,
            ScheduledAcknowledgement::Indeterminate
        );

        let stanza = tokio::time::timeout(timeout, repair)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            stanza.attrs().optional_string("id").as_deref(),
            Some(cancel_id.as_str())
        );
        assert_eq!(stanza.attrs().optional_string("edit").as_deref(), Some("7"));
        assert!(
            stanza.get_optional_child("meta").is_none(),
            "the repair stanza leaves scheduled metadata off, like WA Web's"
        );
        let participants = stanza.get_optional_child("participants").unwrap();
        let Some(NodeContent::Nodes(targets)) = participants.content.as_ref() else {
            panic!("repair participants must contain the missed device");
        };
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].attrs().optional_jid("jid"), Some(missed));
    }

    /// #2244: a 421 must still undo the cancel's SKDM marks after the
    /// caller drops its future while waiting for the ACK.
    #[tokio::test]
    async fn a_dropped_unschedule_still_unmarks_on_421() {
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let fixture = GroupSendFixture::new().await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let target = crate::MessageRef::new(
            &fixture.group,
            crate::MessageId::new("SCHEDULED-ORIGINAL").unwrap(),
            None,
            true,
        )
        .unwrap();
        let scheduled = client.scheduled();
        let mut unschedule = Box::pin(scheduled.unschedule(&target, "test-key"));
        let cancel = fixture.drive_cold_send_until_marked(&mut unschedule).await;
        let cancel = cancel.get();
        assert_eq!(cancel.attrs().optional_string("edit").as_deref(), Some("7"));
        let id = cancel.attrs().optional_string("id").unwrap();
        assert!(futures::poll!(&mut unschedule).is_pending());
        drop(unschedule);

        assert!(
            fixture.deliver_nack(&id, "421"),
            "the detached settler must still claim the ack"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while fixture.member_has_sender_key().await == Some(true) {
            assert!(
                std::time::Instant::now() < deadline,
                "a 421 after the caller dropped must still un-mark"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            fixture
                .client
                .get_group_cache()
                .get(&fixture.group)
                .await
                .is_none(),
            "a stale addressing mode must force a full group re-query"
        );
    }

    /// #2244: the same detachment covers a dropped scheduled publish: a
    /// phash mismatch arriving after the drop still drives the repair.
    #[tokio::test]
    async fn a_dropped_scheduled_publish_still_repairs_on_phash_mismatch() {
        use crate::client::NodeFilter;
        use std::time::Duration;
        use wacore::iq::abprops::web;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let fixture = GroupSendFixture::new().await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let missed = fixture.member.with_device(2);
        crate::test_utils::seed_peer_session(&client, &missed).await;

        let repair = client.wait_for_sent_node(
            NodeFilter::tag("message")
                .attr("id", id.as_str())
                .attr("device_fanout", "false"),
        );
        // Drive the publish to its ack wait, then drop the future there.
        let mut publish = Box::pin(prepared.publish());
        let initial = fixture.drive_cold_send_until_marked(&mut publish).await;
        let initial = initial.get();
        assert_eq!(
            initial.attrs().optional_string("id").as_deref(),
            Some(id.as_str())
        );
        assert!(initial.get_optional_child("meta").is_some());
        let user: Arc<str> = fixture.member.user.as_str().into();
        client
            .device_registry_cache
            .raw_insert_for_tests(
                user.clone(),
                Arc::new(DeviceListRecord {
                    user,
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(2, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                }),
            )
            .await;
        let generation = client
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire);
        *client
            .pending_group_device_resync
            .refresh(generation, &fixture.group)
            .lock()
            .await = Some(true);
        assert!(futures::poll!(&mut publish).is_pending());
        drop(publish);

        assert!(fixture.deliver_ack(id.as_str(), Some("2:delta")).await);
        let stanza = tokio::time::timeout(Duration::from_secs(5), repair)
            .await
            .unwrap()
            .unwrap();
        assert!(stanza.get_optional_child("meta").is_none());
        let participants = stanza.get_optional_child("participants").unwrap();
        let Some(NodeContent::Nodes(targets)) = participants.content.as_ref() else {
            panic!("repair participants must contain the missed device");
        };
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].attrs().optional_jid("jid"), Some(missed));
    }

    /// Cubic/greptile #2250: ack ownership transfers at the transport-write
    /// boundary, before the post-write epilogue. Park the publish inside its
    /// secret-persistence wait (buffer full, drain blocked), drop the caller
    /// there, and the settler must still claim the 421 and roll back.
    #[tokio::test]
    async fn a_publish_dropped_during_secret_persistence_still_rolls_back_on_421() {
        use std::time::Duration;
        use wacore::iq::abprops::web;
        use wacore::store::traits::MsgSecretEntry;

        let fixture = GroupSendFixture::new().await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        // One pending slot, drain blocked: the publish's post-write secret
        // capture parks on capacity instead of returning.
        client.msg_secret_buffer.set_pending_limit_for_tests(1);
        let _write_guard = client.msg_secret_buffer.hold_write_lock_for_tests().await;
        let filler = {
            let buffer = Arc::clone(&client.msg_secret_buffer);
            let chat = fixture.group.clone();
            let sender = fixture.own_sending.clone();
            tokio::spawn(async move {
                let now = wacore::time::now_secs();
                let entry = MsgSecretEntry::new(
                    &chat,
                    &sender,
                    "FILLER-SECRET",
                    crate::MessageSecret::from_bytes(
                        [7u8; wacore::reporting_token::MESSAGE_SECRET_SIZE],
                    ),
                    now + 3600,
                    now,
                );
                buffer.queue_one(entry).await
            })
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while client.msg_secret_buffer.pending_count_for_tests() != 1 {
            assert!(
                std::time::Instant::now() < deadline,
                "the filler secret must take the single pending slot"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let mut publish = Box::pin(prepared.publish());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut seen_initial = false;
        loop {
            if !seen_initial {
                for index in 0..fixture.transport.sent_count() {
                    let node = fixture.stanza(index).await;
                    let node = node.get();
                    if node.attrs().optional_string("id").as_deref() == Some(id.as_str())
                        && node.get_optional_child("meta").is_some()
                    {
                        seen_initial = true;
                    }
                }
            }
            if seen_initial {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the publish stanza must reach the wire"
            );
            tokio::select! {
                biased;
                done = &mut publish => panic!("publish finished before the drop: {done:?}"),
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
        }
        // Parked means inside the epilogue: the write (and handoff) already
        // happened, the caller future is stuck in secret persistence, and
        // SKDM marking has not run yet.
        for _ in 0..10 {
            tokio::select! {
                biased;
                done = &mut publish => panic!("publish finished before the drop: {done:?}"),
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
            if futures::poll!(&mut publish).is_pending() {
                break;
            }
        }
        assert!(futures::poll!(&mut publish).is_pending());
        assert_ne!(
            fixture.member_has_sender_key().await,
            Some(true),
            "marking is still behind the parked persistence wait"
        );
        drop(publish);

        assert!(
            fixture.deliver_nack(id.as_str(), "421"),
            "the settler must claim the ack even though the drop landed mid-epilogue"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while fixture
            .client
            .get_group_cache()
            .get(&fixture.group)
            .await
            .is_some()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "the 421 rollback must invalidate the group cache after the drop"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(_write_guard);
        filler.abort();
        let _ = filler.await;
    }

    /// A dropped group publish that never marked its SKDM recipients
    /// must not un-mark a newer send's marks when its late rejection
    /// lands. The rejection still invalidates the group metadata.
    async fn dropped_group_publish_reject_preserves_newer_marks(code: &'static str) {
        use crate::client::NodeFilter;
        use std::time::Duration;
        use wacore::iq::abprops::web;
        use wacore::store::traits::MsgSecretEntry;

        let fixture = GroupSendFixture::new().await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        client.msg_secret_buffer.set_pending_limit_for_tests(1);
        let write_guard = client.msg_secret_buffer.hold_write_lock_for_tests().await;
        let filler = {
            let buffer = Arc::clone(&client.msg_secret_buffer);
            let chat = fixture.group.clone();
            let sender = fixture.own_sending.clone();
            tokio::spawn(async move {
                let now = wacore::time::now_secs();
                let entry = MsgSecretEntry::new(
                    &chat,
                    &sender,
                    "FILLER-SECRET",
                    crate::MessageSecret::from_bytes(
                        [7u8; wacore::reporting_token::MESSAGE_SECRET_SIZE],
                    ),
                    now + 3600,
                    now,
                );
                buffer.queue_one(entry).await
            })
        };
        crate::test_utils::poll_until("filler secret to take the pending slot", || {
            client.msg_secret_buffer.pending_count_for_tests() == 1
        })
        .await;

        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let mut publish = Box::pin(prepared.publish());
        // Witness the real transport frame, not the pre-enqueue marshal
        // capture. Persistence is still gated, so once the frame lands
        // the publish can only park in its post-write persistence wait.
        let frame_witness = async {
            let mut index = 0;
            loop {
                while index < fixture.transport.sent_count() {
                    let node = fixture.stanza(index).await;
                    index += 1;
                    let node = node.get();
                    if node.attrs().optional_string("id").as_deref() == Some(id.as_str())
                        && node.get_optional_child("meta").is_some()
                    {
                        return;
                    }
                }
                tokio::task::yield_now().await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                biased;
                done = &mut publish => panic!("publish finished before the drop: {done:?}"),
                _ = frame_witness => {}
            }
        })
        .await
        .expect("publish stanza must reach the transport");
        assert!(futures::poll!(&mut publish).is_pending());
        assert_ne!(
            fixture.member_has_sender_key().await,
            Some(true),
            "marking is still behind the parked persistence wait"
        );
        drop(publish);

        let newer = tokio::spawn({
            let client = Arc::clone(&client);
            let group = fixture.group.clone();
            async move {
                client
                    .send_message_with_options(
                        group,
                        wa::Message::text("newer"),
                        SendOptions::default()
                            .with_message_id(crate::MessageId::new("NEWER-SEND").unwrap()),
                    )
                    .await
            }
        });
        let newer_capture =
            client.wait_for_sent_node(NodeFilter::tag("message").attr("id", "NEWER-SEND"));
        tokio::time::timeout(Duration::from_secs(10), newer_capture)
            .await
            .expect("newer stanza must reach the wire")
            .expect("capture must survive");
        drop(write_guard);
        let _ = tokio::time::timeout(Duration::from_secs(5), filler)
            .await
            .expect("filler must drain after the write lock opens");
        tokio::time::timeout(Duration::from_secs(10), newer)
            .await
            .expect("newer send must finish")
            .expect("newer task must not panic")
            .expect("newer send must reach the wire");
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(true),
            "the newer send marks the recipients warm"
        );

        assert!(
            fixture.deliver_nack(id.as_str(), code),
            "the settler must claim the late rejection"
        );
        wait_for_group_cache_invalidation(&fixture).await;
        // The rollback holds the distribution guard through invalidation
        // and un-marking. Acquiring it proves the rollback task finished.
        let _guard = client.group_distribution_lock(&fixture.group).await;
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(true),
            "a dropped publish that never marked must preserve newer marks"
        );
        assert!(
            fixture
                .client
                .get_group_cache()
                .get(&fixture.group)
                .await
                .is_none(),
            "the rejection still invalidates stale group metadata"
        );
    }

    #[tokio::test]
    async fn a_dropped_group_publish_reject_preserves_newer_sender_key_marks() {
        for code in ["420", "421"] {
            dropped_group_publish_reject_preserves_newer_marks(code).await;
        }
    }

    /// The durable sender-key write lands before the caller learns the
    /// marked list. Dropping the caller while that write is parked after
    /// commit must not lose the rollback binding: once the gate opens,
    /// the late rejection un-marks this attempt's real marks.
    async fn dropped_group_publish_gate_marking_rolls_back(code: &'static str) {
        use crate::client::NodeFilter;
        use crate::store::release::tests::ProbeBackend;
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let (mut probe, _dropped) = ProbeBackend::new();
        let (unpark, parked) = async_channel::bounded(1);
        let (entered, entry) = async_channel::bounded(1);
        probe.gate_method = "after:set_sender_key_status";
        probe.gate_once = true;
        probe.gate = Some(parked);
        probe.entered = Some(entered);
        let fixture = GroupSendFixture::with_probe_backend(Arc::new(probe)).await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;

        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let capture = client.wait_for_sent_node(
            NodeFilter::tag("message")
                .attr("id", id.as_str())
                .with_child("meta"),
        );
        let mut publish = Box::pin(prepared.publish());
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                biased;
                done = &mut publish => panic!("publish finished before the drop: {done:?}"),
                stanza = capture => {
                    let stanza = stanza.expect("capture must survive");
                    assert_eq!(
                        stanza.attrs().optional_string("id").as_deref(),
                        Some(id.as_str())
                    );
                }
            }
        })
        .await
        .expect("publish stanza must reach the wire");

        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                biased;
                done = &mut publish => panic!("publish finished before the drop: {done:?}"),
                entered = entry.recv() => {
                    entered.expect("entered channel must survive");
                }
            }
        })
        .await
        .expect("marking write must park at the gate");
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(true),
            "the durable warm write landed before the gate"
        );
        assert!(futures::poll!(&mut publish).is_pending());

        let lock = client
            .group_distribution_locks
            .get(&fixture.group)
            .await
            .expect("cached distribution lock");
        let lock_refs = Arc::strong_count(&lock);
        drop(publish);
        assert!(
            fixture.deliver_nack(id.as_str(), code),
            "the settler must claim the rejection"
        );
        wait_for_lock_waiter(&lock, lock_refs).await;
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(true),
            "rollback must wait for the gated marking to finish"
        );
        assert!(
            fixture
                .client
                .get_group_cache()
                .get(&fixture.group)
                .await
                .is_some(),
            "rollback must not run ahead of the gated marking"
        );

        unpark.send(()).await.expect("gate receiver must live");
        wait_for_group_cache_invalidation(&fixture).await;
        let _guard = client.group_distribution_lock(&fixture.group).await;
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(false),
            "the gated marking rolls back once it completes"
        );
        assert!(
            fixture
                .client
                .get_group_cache()
                .get(&fixture.group)
                .await
                .is_none(),
            "the rejection invalidates stale group metadata"
        );
        crate::test_utils::poll_until("rejected wire restored", || {
            prepared.has_retry_wire_for_tests()
        })
        .await;
    }

    #[tokio::test]
    async fn a_dropped_group_publish_reject_rolls_back_gated_marking() {
        for code in ["420", "421"] {
            dropped_group_publish_gate_marking_rolls_back(code).await;
        }
    }

    /// Marking write outcome controls. A write that committed warm and
    /// then errored, with retirement also failing, leaves real marks the
    /// rejection must roll back. A definite no-write and a successful
    /// retirement leave nothing to roll back.
    async fn dropped_group_publish_marking_error_case(
        fail_after_set: bool,
        fail_before_set: bool,
        fail_delete: bool,
        expect_after_publish: Option<bool>,
    ) {
        use crate::client::NodeFilter;
        use crate::store::release::tests::ProbeBackend;
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let (mut probe, _dropped) = ProbeBackend::new();
        if fail_after_set {
            probe.fail_after_method = Some("set_sender_key_status");
        }
        if fail_before_set {
            probe.fail_before_method = Some((
                "set_sender_key_status",
                Arc::new(std::sync::atomic::AtomicBool::new(true)),
            ));
        } else if fail_delete {
            probe.fail_before_method = Some((
                "delete_sender_key",
                Arc::new(std::sync::atomic::AtomicBool::new(true)),
            ));
        }
        let fixture = GroupSendFixture::with_probe_backend(Arc::new(probe)).await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;

        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let capture = client.wait_for_sent_node(
            NodeFilter::tag("message")
                .attr("id", id.as_str())
                .with_child("meta"),
        );
        let (result, ()) = tokio::join!(prepared.publish(), async {
            let stanza = tokio::time::timeout(Duration::from_secs(10), capture)
                .await
                .expect("publish stanza must reach the wire")
                .expect("capture must survive");
            assert_eq!(
                stanza.attrs().optional_string("id").as_deref(),
                Some(id.as_str())
            );
            // Acquiring the distribution lock waits for the epilogue
            // marking attempt to finish either way.
            drop(client.group_distribution_lock(&fixture.group).await);
            assert_eq!(
                fixture.member_has_sender_key().await,
                expect_after_publish,
                "marking outcome after the epilogue"
            );
            assert!(
                fixture.deliver_nack(id.as_str(), "420"),
                "the settler must claim the rejection"
            );
        });
        assert_eq!(
            result.unwrap().acknowledgement,
            crate::ScheduledAcknowledgement::Rejected {
                code: "420".to_owned()
            }
        );

        wait_for_group_cache_invalidation(&fixture).await;
        let _guard = client.group_distribution_lock(&fixture.group).await;
        // The committed case rolls its marks back (the faulted rollback
        // write then clears tracking), and the other cases never leave
        // a warm mark behind either.
        assert_ne!(
            fixture.member_has_sender_key().await,
            Some(true),
            "rollback outcome after the rejection"
        );
    }

    #[tokio::test]
    async fn a_dropped_group_publish_marking_error_outcomes_roll_back_correctly() {
        // Committed warm, then errored, and retirement failed: the real
        // marks survive the epilogue and must roll back on rejection.
        dropped_group_publish_marking_error_case(true, false, true, Some(true)).await;
        // Definite no-write: nothing was ever marked.
        dropped_group_publish_marking_error_case(false, true, false, None).await;
        // Committed, errored, then successfully retired: the rotation
        // already cleared the marks, so rollback has nothing to undo.
        dropped_group_publish_marking_error_case(true, false, false, None).await;
    }

    /// Reconciliation reads per-device storage truth. A companion
    /// committed warm while its primary stayed cold is still a real
    /// mark for rollback, even though the combined send gate reads it
    /// as cold.
    #[tokio::test]
    async fn warm_marked_candidates_are_per_device() {
        let fixture = GroupSendFixture::new().await;
        let client = &fixture.client;
        let companion = fixture.member.with_device(2);
        client
            .set_sender_key_status_for_devices(
                &fixture.group.to_string(),
                std::slice::from_ref(&companion),
                true,
                true,
            )
            .await
            .expect("companion mark must land");
        client
            .set_sender_key_status_for_devices(
                &fixture.group.to_string(),
                std::slice::from_ref(&fixture.member),
                false,
                true,
            )
            .await
            .expect("primary cold mark must land");

        let reconciled = client
            .warm_marked_candidates(
                &fixture.group.to_string(),
                &[companion.clone(), fixture.member.clone()],
            )
            .await;
        assert_eq!(reconciled, Some(vec![companion]));
    }

    /// Drive a cold scheduled publish whose rollback cold write fails
    /// precommit, leaving the primary warm in storage with its cleanup
    /// pended. Shared by the redistribution and retry-stall controls.
    /// Returns the preparation, the unrelated participant, and the
    /// device-map generation from before the pend.
    async fn pend_primary_fixture<'a>(
        fixture: &'a GroupSendFixture,
        cold_toggle: &Arc<std::sync::atomic::AtomicBool>,
        code: &str,
    ) -> (crate::PreparedScheduledMessage<'a>, Jid, u64) {
        use std::sync::atomic::Ordering;
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let client = &fixture.client;
        let group_str = fixture.group.to_string();
        let unrelated = client
            .get_group_cache()
            .get(&fixture.group)
            .await
            .expect("seeded routing")
            .participants[1]
            .clone();
        fixture.send_with_id("WARMUP").await;
        client
            .set_sender_key_status_for_devices(
                &group_str,
                std::slice::from_ref(&fixture.member),
                false,
                true,
            )
            .await
            .expect("target member must go cold before the fault arms");
        client.sender_key_device_cache.invalidate(&group_str).await;
        let warm_map = client.skdm_device_map(&group_str).await;
        let generation_before = warm_map.generation();
        assert_eq!(
            warm_map.device_has_key(&fixture.member.user, 0),
            Some(false)
        );
        assert_eq!(warm_map.device_has_key(&unrelated.user, 0), Some(true));
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;

        tokio::time::pause();
        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let mut publish = Box::pin(prepared.publish());
        let initial = fixture.drive_cold_send_until_marked(&mut publish).await;
        assert_eq!(
            initial.get().attrs().optional_string("id").as_deref(),
            Some(id.as_str())
        );
        assert_eq!(fixture.member_has_sender_key().await, Some(true));
        drop(publish);
        cold_toggle.store(true, Ordering::Relaxed);
        assert!(
            fixture.deliver_nack(id.as_str(), code),
            "the settler must claim the rejection"
        );
        let mut pended = false;
        for _ in 0..16 {
            if !client.pending_sender_key_cold(&group_str).is_empty() {
                pended = true;
                break;
            }
            tokio::time::advance(Duration::from_secs(5)).await;
            tokio::task::yield_now().await;
        }
        assert!(pended, "the failed cold write must pend per group");
        tokio::time::resume();
        (prepared, unrelated, generation_before)
    }

    /// A rollback cold write that fails before commit leaves the
    /// rejected primary warm in storage. The cleanup pends per group:
    /// the wire stays consumed, the cached map reads the primary cold
    /// (memo generation bumped, and pending applied again after a
    /// cache reload), unrelated warm rows survive, and the next group
    /// send retries the cold write under the distribution lock,
    /// redistributes the SKDM to the primary, and only then lets the
    /// rollback confirm and restore the wire.
    #[tokio::test]
    async fn a_failed_rollback_cold_write_pends_and_the_next_send_redistributes() {
        // 420 and 421 share the rejection path. One body drives both.
        for code in ["420", "421"] {
            failed_rollback_pends_case(code).await;
        }
    }

    async fn failed_rollback_pends_case(code: &str) {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let (mut probe, _dropped) = ProbeBackend::new();
        let cold_toggle = Arc::new(AtomicBool::new(false));
        probe.fail_before_method = Some(("set_sender_key_status", cold_toggle.clone()));
        let fixture = GroupSendFixture::with_probe_backend(Arc::new(probe)).await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        let group_str = fixture.group.to_string();
        let (prepared, unrelated, generation_before) =
            pend_primary_fixture(&fixture, &cold_toggle, code).await;

        assert!(
            !prepared.has_retry_wire_for_tests(),
            "the wire stays unavailable until cleanup confirms"
        );
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(true),
            "the precommit failure left the warm row in storage"
        );
        let pended_map = client.skdm_device_map(&group_str).await;
        assert_eq!(
            pended_map.device_has_key(&fixture.member.user, 0),
            Some(false),
            "the pending flip reads cold despite the warm row"
        );
        assert!(
            pended_map.generation() > generation_before,
            "the flip advances the memo generation"
        );
        client.sender_key_device_cache.invalidate(&group_str).await;
        let reloaded_map = client.skdm_device_map(&group_str).await;
        assert_eq!(
            reloaded_map.device_has_key(&fixture.member.user, 0),
            Some(false),
            "pending applies again after a cache reload"
        );
        assert_eq!(
            reloaded_map.device_has_key(&unrelated.user, 0),
            Some(true),
            "unrelated warm state survives the reload"
        );
        // The failure is still armed. The pended device is exactly the
        // rejected primary, so a send resolving now redistributes to it
        // instead of trusting the surviving warm row.
        assert_eq!(
            client.pending_sender_key_cold(&group_str),
            vec![fixture.member.clone()],
            "the persistent failure keeps exactly the rejected device pended"
        );

        cold_toggle.store(false, Ordering::Relaxed);
        let frames_before = fixture.transport.sent_count();
        let answerer = tokio::spawn({
            let client = Arc::clone(&client);
            let transport = Arc::clone(&fixture.transport);
            let group = fixture.group.clone();
            let participants = [fixture.member.clone(), unrelated.clone()];
            async move {
                let deadline = wacore::time::Instant::now() + Duration::from_secs(10);
                let request_id = loop {
                    let mut found = None;
                    for index in frames_before..transport.sent_count() {
                        let node = crate::test_utils::decode_sent_iq(&transport, index).await;
                        let node = node.get();
                        if node.attrs().optional_string("xmlns").as_deref() == Some("w:g2") {
                            found = node.attrs().optional_string("id").map(|id| id.to_string());
                            break;
                        }
                    }
                    if let Some(request_id) = found {
                        break request_id;
                    }
                    assert!(
                        wacore::time::Instant::now() < deadline,
                        "recovered send must re-query group metadata"
                    );
                    tokio::task::yield_now().await;
                };
                let response = NodeBuilder::new("iq")
                    .attr("type", "result")
                    .attr("id", request_id.clone())
                    .attr("from", group.to_string())
                    .children([NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("subject", "Test Group")
                        .children(
                            participants
                                .iter()
                                .map(|participant| {
                                    NodeBuilder::new("participant")
                                        .attr("jid", participant.to_string())
                                        .build()
                                })
                                .collect::<Vec<_>>(),
                        )
                        .build()])
                    .build();
                crate::test_utils::answer_iq(&client, &request_id, &response).await;
            }
        });
        fixture.send_with_id("NEXT").await;
        tokio::time::timeout(Duration::from_secs(10), answerer)
            .await
            .expect("metadata answerer must finish")
            .expect("metadata answerer must not panic");

        let mut next_stanza = None;
        for index in frames_before..fixture.transport.sent_count() {
            let stanza = fixture.stanza(index).await;
            if stanza.get().tag == "message"
                && stanza.get().attrs().optional_string("id").as_deref() == Some("NEXT")
            {
                next_stanza = Some(stanza);
                break;
            }
        }
        let next_stanza = next_stanza.expect("next send must reach the wire");
        let skdm_recipients: Vec<Jid> = next_stanza
            .get()
            .get_optional_child("participants")
            .and_then(|participants| participants.children())
            .map(|children| {
                children
                    .iter()
                    .filter_map(|to| to.attrs().optional_jid("jid"))
                    .collect()
            })
            .unwrap_or_default();
        assert!(
            skdm_recipients.contains(&fixture.member),
            "the next send redistributes the SKDM to the affected primary: {skdm_recipients:?}"
        );
        assert!(
            !skdm_recipients.contains(&unrelated),
            "unrelated warm devices receive no new SKDM: {skdm_recipients:?}"
        );
        assert_eq!(fixture.member_has_sender_key().await, Some(true));
        let rows = client
            .persistence_manager
            .get_sender_key_devices(&group_str)
            .await
            .expect("rows must read after recovery");
        let row_map = crate::sender_key_device_cache::SenderKeyDeviceMap::from_db_rows(&rows);
        assert_eq!(
            row_map.device_has_key(&unrelated.user, 0),
            Some(true),
            "unrelated warm rows survive the whole cycle"
        );
        crate::test_utils::poll_until("pending cleanup settled", || {
            client.pending_sender_key_cold(&group_str).is_empty()
        })
        .await;
        crate::test_utils::poll_until("retry wire restored after confirmed cleanup", || {
            prepared.has_retry_wire_for_tests()
        })
        .await;
    }

    /// The detached rollback wait must race the shutdown signal sampled
    /// with the generation before the write. The connection rotates
    /// after the write and before the 421 lands. The settler must then
    /// report the rejection promptly on the original signal instead of
    /// subscribing to the successor and waiting out the bound. The wire
    /// stays consumed until cleanup confirms, and only then restores.
    #[tokio::test]
    async fn rollback_wait_uses_the_pre_write_shutdown_signal() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let (mut probe, _dropped) = ProbeBackend::new();
        let cold_toggle = Arc::new(AtomicBool::new(false));
        probe.fail_before_method = Some(("set_sender_key_status", cold_toggle.clone()));
        let fixture = GroupSendFixture::with_probe_backend(Arc::new(probe)).await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        let group_str = fixture.group.to_string();
        fixture.send_with_id("WARMUP").await;
        client
            .set_sender_key_status_for_devices(
                &group_str,
                std::slice::from_ref(&fixture.member),
                false,
                true,
            )
            .await
            .expect("target member must go cold before the fault arms");
        client.sender_key_device_cache.invalidate(&group_str).await;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;

        tokio::time::pause();
        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let mut publish = Box::pin(prepared.publish());
        let initial = fixture.drive_cold_send_until_marked(&mut publish).await;
        assert_eq!(
            initial.get().attrs().optional_string("id").as_deref(),
            Some(id.as_str())
        );
        assert_eq!(fixture.member_has_sender_key().await, Some(true));

        client.reset_connection_shutdown();
        cold_toggle.store(true, Ordering::Relaxed);
        assert!(
            fixture.deliver_nack(id.as_str(), "421"),
            "the settler must claim the rejection"
        );
        let mut outcome = None;
        for _ in 0..10 {
            if let std::task::Poll::Ready(result) = futures::poll!(&mut publish) {
                outcome = Some(result);
                break;
            }
            tokio::time::advance(Duration::from_secs(1)).await;
            tokio::task::yield_now().await;
        }
        let outcome =
            outcome.expect("publish must complete on the original signal, not the 30s bound");
        assert!(
            outcome.is_ok(),
            "the rejected publish reports to its caller"
        );
        drop(publish);
        assert!(
            !prepared.has_retry_wire_for_tests(),
            "shutdown alone must not restore the wire early"
        );
        tokio::time::resume();
        cold_toggle.store(false, Ordering::Relaxed);
        client.confirm_sender_key_cold(&group_str, std::slice::from_ref(&fixture.member));
        crate::test_utils::poll_until("retry wire restored after confirmed cleanup", || {
            prepared.has_retry_wire_for_tests()
        })
        .await;
    }

    /// The pending retry write itself can stall (parked backend)
    /// before a send. The send must not hang inside admission: the
    /// retry runs detached owning its guard, the cold send then
    /// fails closed on the bounded distribution lock with no stanza,
    /// and once the gate releases the retry settles the pending
    /// entry so a following send redistributes and completes.
    #[tokio::test]
    async fn a_stalled_pending_retry_write_bounds_the_next_send() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let (mut probe, _dropped) = ProbeBackend::new();
        let cold_toggle = Arc::new(AtomicBool::new(false));
        let (unpark, parked) = async_channel::bounded(1);
        let (entered, entry) = async_channel::bounded(1);
        let gate_toggle = Arc::new(AtomicBool::new(false));
        probe.fail_before_method = Some(("set_sender_key_status", cold_toggle.clone()));
        probe.gate_method = "set_sender_key_status";
        probe.gate_once = true;
        probe.gate_enabled = Some(gate_toggle.clone());
        probe.gate = Some(parked);
        probe.entered = Some(entered);
        let fixture = GroupSendFixture::with_probe_backend(Arc::new(probe)).await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        let group_str = fixture.group.to_string();
        let (_prepared, unrelated, _generation) =
            pend_primary_fixture(&fixture, &cold_toggle, "420").await;

        gate_toggle.store(true, Ordering::Relaxed);
        tokio::time::pause();
        let frames_before = fixture.transport.sent_count();
        let answerer = tokio::spawn({
            let client = Arc::clone(&client);
            let transport = Arc::clone(&fixture.transport);
            let group = fixture.group.clone();
            let participants = [fixture.member.clone(), unrelated.clone()];
            async move {
                let deadline = wacore::time::Instant::now() + Duration::from_secs(30);
                let request_id = loop {
                    let mut found = None;
                    for index in frames_before..transport.sent_count() {
                        let node = crate::test_utils::decode_sent_iq(&transport, index).await;
                        let node = node.get();
                        if node.attrs().optional_string("xmlns").as_deref() == Some("w:g2") {
                            found = node.attrs().optional_string("id").map(|id| id.to_string());
                            break;
                        }
                    }
                    if let Some(request_id) = found {
                        break request_id;
                    }
                    assert!(
                        wacore::time::Instant::now() < deadline,
                        "stalled-retry send must re-query group metadata"
                    );
                    tokio::task::yield_now().await;
                };
                let response = NodeBuilder::new("iq")
                    .attr("type", "result")
                    .attr("id", request_id.clone())
                    .attr("from", group.to_string())
                    .children([NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("subject", "Test Group")
                        .children(
                            participants
                                .iter()
                                .map(|participant| {
                                    NodeBuilder::new("participant")
                                        .attr("jid", participant.to_string())
                                        .build()
                                })
                                .collect::<Vec<_>>(),
                        )
                        .build()])
                    .build();
                crate::test_utils::answer_iq(&client, &request_id, &response).await;
            }
        });
        let blocked = tokio::spawn({
            let client = Arc::clone(&client);
            let group = fixture.group.clone();
            async move {
                client
                    .send_message_with_options(
                        group,
                        wa::Message::text("blocked"),
                        SendOptions::default()
                            .with_message_id(crate::MessageId::new("NEXT").unwrap()),
                    )
                    .await
            }
        });
        for _ in 0..16 {
            if blocked.is_finished() {
                break;
            }
            tokio::time::advance(Duration::from_secs(5)).await;
            tokio::task::yield_now().await;
        }
        assert!(
            blocked.is_finished(),
            "the send must fail on the bounded lock, not hang in the retry"
        );
        assert!(
            matches!(entry.try_recv(), Ok(())),
            "the retry write must be the parked writer"
        );
        match blocked.await.expect("blocked task must not panic") {
            Err(SendError::Preparation(error)) => {
                assert!(
                    error.to_string().contains("distribution lock"),
                    "unexpected blocked-send error: {error}"
                );
            }
            other => panic!("blocked send must fail closed, got: {other:?}"),
        }
        assert_eq!(
            scheduled_message_frame_count(&fixture.transport, "NEXT").await,
            0,
            "a send timed out behind the retry writes no stanza"
        );

        cold_toggle.store(false, Ordering::Relaxed);
        unpark.send(()).await.expect("gate receiver must live");
        tokio::time::resume();
        crate::test_utils::poll_until("pending retry settles after release", || {
            client.pending_sender_key_cold(&group_str).is_empty()
        })
        .await;
        tokio::time::timeout(Duration::from_secs(10), answerer)
            .await
            .expect("metadata answerer must finish")
            .expect("metadata answerer must not panic");

        fixture.send_with_id("AFTER-RETRY").await;
        assert_eq!(
            scheduled_message_frame_count(&fixture.transport, "AFTER-RETRY").await,
            1,
            "the following send reaches the wire"
        );
        assert_eq!(fixture.member_has_sender_key().await, Some(true));
    }

    /// The caller-owned marking wait must race the shutdown signal
    /// sampled with the generation before the write, not a fresh
    /// subscription taken after it. The pipeline parks at the device
    /// load after sampling. Rotating the connection there fires the
    /// original signal and swaps in a successor. With the marking then
    /// parked and the ack accepted, the caller must still complete
    /// promptly instead of waiting out the marking deadline on the
    /// successor signal.
    #[tokio::test]
    async fn owned_marking_wait_uses_the_pre_write_shutdown_signal() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let (mut probe, _dropped) = ProbeBackend::new();
        let (unpark_load, parked_load) = async_channel::bounded(1);
        let (entered_load_tx, entered_load) = async_channel::bounded(1);
        let load_toggle = Arc::new(AtomicBool::new(false));
        let (unpark_mark, parked_mark) = async_channel::bounded(1);
        let (entered_mark_tx, entered_mark) = async_channel::bounded(1);
        let mark_toggle = Arc::new(AtomicBool::new(false));
        probe.gate_method = "get_sender_key_devices";
        probe.gate_once = true;
        probe.gate_enabled = Some(Arc::clone(&load_toggle));
        probe.gate = Some(parked_load);
        probe.entered = Some(entered_load_tx);
        probe.second_gate_method = "after:set_sender_key_status";
        probe.second_gate_once = true;
        probe.second_gate_enabled = Some(Arc::clone(&mark_toggle));
        probe.second_gate = Some(parked_mark);
        probe.second_entered = Some(entered_mark_tx);
        let fixture = GroupSendFixture::with_probe_backend(Arc::new(probe)).await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        let group_str = fixture.group.to_string();
        fixture.send_with_id("WARMUP").await;
        client
            .set_sender_key_status_for_devices(
                &group_str,
                std::slice::from_ref(&fixture.member),
                false,
                true,
            )
            .await
            .expect("target member must go cold before the gates arm");
        client.sender_key_device_cache.invalidate(&group_str).await;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;

        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        load_toggle.store(true, Ordering::Relaxed);
        mark_toggle.store(true, Ordering::Relaxed);
        let mut publish = Box::pin(prepared.publish());
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                biased;
                done = &mut publish => panic!("publish finished before the device load gate: {done:?}"),
                entered = entered_load.recv() => {
                    entered.expect("entered channel must survive");
                }
            }
        })
        .await
        .expect("the pipeline must park at the device load");
        client.reset_connection_shutdown();
        unpark_load.send(()).await.expect("gate receiver must live");
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                biased;
                done = &mut publish => panic!("publish finished before the marking gate: {done:?}"),
                entered = entered_mark.recv() => {
                    entered.expect("entered channel must survive");
                }
            }
        })
        .await
        .expect("owned marking must park at the gate");
        assert!(
            fixture.deliver_ack(id.as_str(), None).await,
            "the settler must claim the accepted ack"
        );
        let published = tokio::time::timeout(Duration::from_secs(5), &mut publish)
            .await
            .expect("caller must complete on the original signal, not the deadline");
        assert!(published.is_ok(), "the accepted publish completes");
        unpark_mark.send(()).await.expect("gate receiver must live");
        for _ in 0..100 {
            if fixture.member_has_sender_key().await == Some(true) {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(fixture.member_has_sender_key().await, Some(true));
    }

    /// The marking reread fails while the outcome is uncertain, then
    /// storage recovers before the rejection. Rollback reconciles at
    /// rollback time and un-marks only the committed devices, leaving
    /// unrelated warm rows alone.
    #[tokio::test]
    async fn a_dropped_group_publish_marking_error_recovers_on_rollback_reread() {
        use crate::client::NodeFilter;
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let (mut probe, _dropped) = ProbeBackend::new();
        let set_toggle = Arc::new(AtomicBool::new(false));
        let reread_toggle = Arc::new(AtomicBool::new(false));
        probe.fail_after_method = Some("set_sender_key_status");
        probe.fail_after_enabled = Some(set_toggle.clone());
        probe.fail_before_method = Some(("delete_sender_key", Arc::new(AtomicBool::new(true))));
        probe.fail_before_method_2 = Some(("get_sender_key_devices", reread_toggle.clone()));
        let fixture = GroupSendFixture::with_probe_backend(Arc::new(probe)).await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        // The own primary is never a marking candidate, so its warm row
        // must survive a targeted rollback untouched.
        let unrelated = fixture.own_sending.clone();
        // Warm the group up first so the scheduled attempt resolves in
        // the warm path with only the target member cold. The unrelated
        // member stays warm and outside the attempt's candidate set.
        fixture.send_with_id("WARMUP").await;
        client
            .set_sender_key_status_for_devices(
                &fixture.group.to_string(),
                std::slice::from_ref(&fixture.member),
                false,
                true,
            )
            .await
            .expect("target member must go cold before faults arm");
        client
            .set_sender_key_status_for_devices(
                &fixture.group.to_string(),
                std::slice::from_ref(&unrelated),
                true,
                false,
            )
            .await
            .expect("own warm row must land before faults arm");
        client
            .sender_key_device_cache
            .invalidate(&fixture.group.to_string())
            .await;
        set_toggle.store(true, Ordering::Relaxed);
        reread_toggle.store(true, Ordering::Relaxed);
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;

        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let capture = client.wait_for_sent_node(
            NodeFilter::tag("message")
                .attr("id", id.as_str())
                .with_child("meta"),
        );
        let (result, ()) = tokio::join!(prepared.publish(), async {
            let stanza = tokio::time::timeout(Duration::from_secs(10), capture)
                .await
                .expect("publish stanza must reach the wire")
                .expect("capture must survive");
            assert_eq!(
                stanza.attrs().optional_string("id").as_deref(),
                Some(id.as_str())
            );
            drop(client.group_distribution_lock(&fixture.group).await);
            set_toggle.store(false, Ordering::Relaxed);
            reread_toggle.store(false, Ordering::Relaxed);
            assert_eq!(
                fixture.member_has_sender_key().await,
                Some(true),
                "the committed write landed despite the error and failed reread"
            );
            assert!(
                fixture.deliver_nack(id.as_str(), "420"),
                "the settler must claim the rejection"
            );
        });
        assert_eq!(
            result.unwrap().acknowledgement,
            crate::ScheduledAcknowledgement::Rejected {
                code: "420".to_owned()
            }
        );

        wait_for_group_cache_invalidation(&fixture).await;
        let _guard = client.group_distribution_lock(&fixture.group).await;
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(false),
            "rollback reconciles the uncertain record after recovery"
        );
        let rows = client
            .persistence_manager
            .get_sender_key_devices(&fixture.group.to_string())
            .await
            .expect("rows must read after recovery");
        let map = crate::sender_key_device_cache::SenderKeyDeviceMap::from_db_rows(&rows);
        assert_eq!(
            map.device_has_key(&unrelated.user, unrelated.device),
            Some(true),
            "unrelated warm rows survive the rollback"
        );
    }

    /// A stalled marking backend must not trap the live caller. Past
    /// the bounded wait the publish returns indeterminate while the
    /// admitted write stays owned by the marking operation. Releasing
    /// the gate then converges: the late commit records, and the late
    /// rejection rolls exactly those marks back.
    #[tokio::test]
    async fn a_live_publish_bounded_wait_survives_stalled_marking() {
        use crate::client::NodeFilter;
        use crate::store::release::tests::ProbeBackend;
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let (mut probe, _dropped) = ProbeBackend::new();
        let (unpark, parked) = async_channel::bounded(1);
        let (entered, entry) = async_channel::bounded(1);
        probe.gate_method = "set_sender_key_status";
        probe.gate_once = true;
        probe.gate = Some(parked);
        probe.entered = Some(entered);
        let fixture = GroupSendFixture::with_probe_backend(Arc::new(probe)).await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;

        tokio::time::pause();
        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let mut publish = Box::pin(prepared.publish());
        let capture = client.wait_for_sent_node(
            NodeFilter::tag("message")
                .attr("id", id.as_str())
                .with_child("meta"),
        );
        tokio::select! {
            biased;
            done = &mut publish => panic!("publish finished before the gate: {done:?}"),
            stanza = capture => {
                stanza.expect("capture must survive");
            }
        }
        tokio::select! {
            biased;
            done = &mut publish => panic!("publish finished before the gate: {done:?}"),
            entered = entry.recv() => {
                entered.expect("entered channel must survive");
            }
        }
        assert_ne!(
            fixture.member_has_sender_key().await,
            Some(true),
            "the gated write has not landed yet"
        );

        // The bounded marking wait registered its 30-second deadline
        // before the gate signal above. Prove the limit directly while
        // the backend gate stays held: pending just before it, ready
        // just after it.
        assert!(
            futures::poll!(&mut publish).is_pending(),
            "publish must wait on the stalled marking"
        );
        tokio::time::advance(Duration::from_secs(29)).await;
        tokio::task::yield_now().await;
        assert!(
            futures::poll!(&mut publish).is_pending(),
            "publish must still wait just before the 30-second marking limit"
        );
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::task::yield_now().await;

        // Poll directly instead of wrapping in a second virtual timer,
        // which would let the clock slip past the limit being measured.
        // A real-time bound caps a hang, and virtual time must not move
        // while polling.
        let virtual_at_deadline = tokio::time::Instant::now();
        let real_started = wacore::time::Instant::now();
        let result = loop {
            match futures::poll!(&mut publish) {
                std::task::Poll::Ready(done) => {
                    break done.expect("publish must settle");
                }
                std::task::Poll::Pending => {
                    assert!(
                        real_started.elapsed() < Duration::from_secs(5),
                        "publish must return just past the 30-second marking limit"
                    );
                    tokio::task::yield_now().await;
                }
            }
        };
        assert_eq!(
            tokio::time::Instant::now(),
            virtual_at_deadline,
            "polling must not advance virtual time"
        );
        drop(publish);
        assert_eq!(
            result.acknowledgement,
            crate::ScheduledAcknowledgement::Indeterminate
        );
        assert!(
            !prepared.has_retry_wire_for_tests(),
            "a timed-out publish keeps its wire consumed"
        );
        assert_ne!(
            fixture.member_has_sender_key().await,
            Some(true),
            "the gate is still held, so no mark landed yet"
        );

        unpark.send(()).await.expect("gate receiver must live");
        // The marking task held the guard throughout. Acquiring it
        // proves the late commit and record update finished.
        let _guard = client.group_distribution_lock(&fixture.group).await;
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(true),
            "the late commit lands after gate release"
        );
        drop(_guard);
        tokio::time::advance(Duration::from_secs(31)).await;
        tokio::task::yield_now().await;
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(true),
            "no phantom rollback follows the timed-out publish"
        );
        assert!(
            !prepared.has_retry_wire_for_tests(),
            "the wire stays consumed after the late commit"
        );
    }

    /// The settler waits for rollback only up to its bound. Past it,
    /// the known rejection still settles, the wire stays consumed, and
    /// the late rollback still converges without a late restore.
    #[tokio::test]
    async fn a_rejected_group_publish_bounded_rollback_wait_converges_late() {
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let fixture = GroupSendFixture::new().await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let mut publish = Box::pin(prepared.publish());
        let initial = fixture.drive_cold_send_until_marked(&mut publish).await;
        assert_eq!(
            initial.get().attrs().optional_string("id").as_deref(),
            Some(id.as_str())
        );
        assert!(futures::poll!(&mut publish).is_pending());
        drop(publish);
        assert_eq!(fixture.member_has_sender_key().await, Some(true));

        tokio::time::pause();
        let held = client.group_distribution_lock(&fixture.group).await;
        let lock = client
            .group_distribution_locks
            .get(&fixture.group)
            .await
            .expect("cached distribution lock");
        let lock_refs = Arc::strong_count(&lock);
        assert!(
            fixture.deliver_nack(id.as_str(), "421"),
            "the settler must claim the rejection"
        );
        wait_for_lock_waiter(&lock, lock_refs).await;
        assert!(
            !prepared.has_retry_wire_for_tests(),
            "the wire stays consumed while rollback is blocked"
        );

        tokio::time::advance(Duration::from_secs(31)).await;
        tokio::task::yield_now().await;
        assert!(
            !prepared.has_retry_wire_for_tests(),
            "an expired rollback wait must not restore the wire"
        );
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(true),
            "the blocked rollback has not un-marked yet"
        );

        drop(held);
        wait_for_group_cache_invalidation(&fixture).await;
        let _guard = client.group_distribution_lock(&fixture.group).await;
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(false),
            "the late rollback still un-marks the recorded devices"
        );
        drop(_guard);
        crate::test_utils::poll_until("late rollback restores the wire", || {
            prepared.has_retry_wire_for_tests()
        })
        .await;
        tokio::time::resume();
        retry_rejected_schedule(&fixture, &mut prepared, &id).await;
    }

    /// Live caller form of the bounded rollback wait. Past the bound
    /// the publish returns the known rejection while rollback is still
    /// parked, the wire stays consumed, and only the late successful
    /// rollback makes the schedule retryable again.
    #[tokio::test]
    async fn a_live_rejected_publish_returns_at_the_bound_then_restores_after_rollback() {
        use crate::ScheduledAcknowledgement;
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let fixture = GroupSendFixture::new().await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let mut publish = Box::pin(prepared.publish());
        let initial = fixture.drive_cold_send_until_marked(&mut publish).await;
        assert_eq!(
            initial.get().attrs().optional_string("id").as_deref(),
            Some(id.as_str())
        );
        assert!(futures::poll!(&mut publish).is_pending());

        tokio::time::pause();
        let held = client.group_distribution_lock(&fixture.group).await;
        let lock = client
            .group_distribution_locks
            .get(&fixture.group)
            .await
            .expect("cached distribution lock");
        let lock_refs = Arc::strong_count(&lock);
        assert!(
            fixture.deliver_nack(id.as_str(), "421"),
            "the settler must claim the rejection"
        );
        wait_for_lock_waiter(&lock, lock_refs).await;
        assert!(futures::poll!(&mut publish).is_pending());

        tokio::time::advance(Duration::from_secs(31)).await;
        tokio::task::yield_now().await;
        let result = match futures::poll!(&mut publish) {
            std::task::Poll::Ready(result) => result.expect("publish must settle Rejected"),
            std::task::Poll::Pending => {
                panic!("publish must return the known rejection at the bound")
            }
        };
        drop(publish);
        assert_eq!(
            result.acknowledgement,
            ScheduledAcknowledgement::Rejected {
                code: "421".to_owned()
            }
        );
        assert!(
            !prepared.has_retry_wire_for_tests(),
            "the wire stays consumed until rollback confirms"
        );
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(true),
            "the blocked rollback has not un-marked yet"
        );

        drop(held);
        wait_for_group_cache_invalidation(&fixture).await;
        let _guard = client.group_distribution_lock(&fixture.group).await;
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(false),
            "the late rollback un-marks the recorded devices"
        );
        drop(_guard);
        crate::test_utils::poll_until("late rollback restores the wire", || {
            prepared.has_retry_wire_for_tests()
        })
        .await;
        tokio::time::resume();
        retry_rejected_schedule(&fixture, &mut prepared, &id).await;
    }

    /// A later cold group send blocked behind a stalled marking task
    /// fails closed on the bounded distribution wait instead of
    /// hanging. After the gate opens, the stalled attempt converges
    /// and a fresh send succeeds.
    #[tokio::test]
    async fn a_cold_group_send_times_out_on_a_stalled_distribution_guard() {
        use crate::client::NodeFilter;
        use crate::store::release::tests::ProbeBackend;
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let (mut probe, _dropped) = ProbeBackend::new();
        let (unpark, parked) = async_channel::bounded(1);
        let (entered, entry) = async_channel::bounded(1);
        probe.gate_method = "set_sender_key_status";
        probe.gate_once = true;
        probe.gate = Some(parked);
        probe.entered = Some(entered);
        let fixture = GroupSendFixture::with_probe_backend(Arc::new(probe)).await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;

        tokio::time::pause();
        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let mut publish = Box::pin(prepared.publish());
        let capture = client.wait_for_sent_node(
            NodeFilter::tag("message")
                .attr("id", id.as_str())
                .with_child("meta"),
        );
        tokio::select! {
            biased;
            done = &mut publish => panic!("publish finished before the gate: {done:?}"),
            stanza = capture => {
                stanza.expect("capture must survive");
            }
        }
        tokio::select! {
            biased;
            done = &mut publish => panic!("publish finished before the gate: {done:?}"),
            entered = entry.recv() => {
                entered.expect("entered channel must survive");
            }
        }
        drop(publish);

        let blocked = tokio::spawn({
            let client = Arc::clone(&client);
            let group = fixture.group.clone();
            async move {
                client
                    .send_message_with_options(
                        group,
                        wa::Message::text("newer"),
                        SendOptions::default()
                            .with_message_id(crate::MessageId::new("BLOCKED-SEND").unwrap()),
                    )
                    .await
            }
        });
        for _ in 0..10 {
            if blocked.is_finished() {
                break;
            }
            tokio::time::advance(Duration::from_secs(10)).await;
            tokio::task::yield_now().await;
        }
        assert!(
            blocked.is_finished(),
            "cold send must fail on the bounded wait"
        );
        match blocked.await.expect("blocked task must not panic") {
            Err(SendError::Preparation(error)) => {
                assert!(
                    error.to_string().contains("distribution lock"),
                    "unexpected cold-send error: {error}"
                );
            }
            other => panic!("cold send must fail closed, got: {other:?}"),
        }
        assert_eq!(
            scheduled_message_frame_count(&fixture.transport, "BLOCKED-SEND").await,
            0,
            "a timed-out cold send writes no stanza"
        );

        unpark.send(()).await.expect("gate receiver must live");
        drop(client.group_distribution_lock(&fixture.group).await);
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(true),
            "the stalled marking converges after gate release"
        );
        fixture.send_with_id("AFTER-GATE").await;
        assert_eq!(fixture.member_has_sender_key().await, Some(true));
    }

    /// Retry a rejected group schedule whose rollback invalidated the
    /// routing cache. The retry must re-query group metadata instead of
    /// reusing the rejected addressing mode. Answers that query with
    /// the same membership, then settles the retry ack as Accepted.
    async fn retry_rejected_schedule(
        fixture: &GroupSendFixture,
        prepared: &mut crate::features::scheduled::PreparedScheduledMessage<'_>,
        id: &crate::MessageId,
    ) {
        use crate::ScheduledAcknowledgement;
        use std::time::Duration;

        let client = &fixture.client;
        let frames_before = fixture.transport.sent_count();
        let answerer = tokio::spawn({
            let client = Arc::clone(&fixture.client);
            let transport = Arc::clone(&fixture.transport);
            let group = fixture.group.clone();
            let member = fixture.member.clone();
            async move {
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                let request_id = loop {
                    let mut found = None;
                    for index in frames_before..transport.sent_count() {
                        let node = crate::test_utils::decode_sent_iq(&transport, index).await;
                        let node = node.get();
                        if node.attrs().optional_string("xmlns").as_deref() == Some("w:g2") {
                            found = node.attrs().optional_string("id").map(|id| id.to_string());
                            break;
                        }
                    }
                    if let Some(request_id) = found {
                        break request_id;
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "retry must re-query group metadata after invalidation"
                    );
                    tokio::task::yield_now().await;
                };
                let response = NodeBuilder::new("iq")
                    .attr("type", "result")
                    .attr("id", request_id.clone())
                    .attr("from", group.to_string())
                    .children([NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("subject", "Test Group")
                        .children([NodeBuilder::new("participant")
                            .attr("jid", member.to_string())
                            .build()])
                        .build()])
                    .build();
                crate::test_utils::answer_iq(&client, &request_id, &response).await;
            }
        });

        let capture = client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id.as_str()));
        let (result, ()) = tokio::join!(prepared.publish(), async {
            let stanza = tokio::time::timeout(Duration::from_secs(10), capture)
                .await
                .expect("retry stanza must reach the wire")
                .expect("capture must survive");
            assert_eq!(
                stanza.attrs().optional_string("id").as_deref(),
                Some(id.as_str())
            );
            assert!(
                fixture.deliver_ack(id.as_str(), None).await,
                "the settler must claim the retry ack"
            );
        });
        assert_eq!(
            result.unwrap().acknowledgement,
            ScheduledAcknowledgement::Accepted
        );
        tokio::time::timeout(Duration::from_secs(10), answerer)
            .await
            .expect("metadata answerer must finish")
            .expect("metadata answerer must not panic");
    }

    /// A group rejection queues its rollback before the retry wire
    /// becomes visible again. While that rollback is blocked on the
    /// distribution guard, a retry must still see the wire consumed.
    /// Once the rollback finishes, the retry proceeds against the
    /// invalidated metadata.
    #[tokio::test]
    async fn a_rejected_group_publish_waits_for_rollback_before_retry() {
        use wacore::iq::abprops::web;

        let fixture = GroupSendFixture::new().await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let mut publish = Box::pin(prepared.publish());
        let initial = fixture.drive_cold_send_until_marked(&mut publish).await;
        assert_eq!(
            initial.get().attrs().optional_string("id").as_deref(),
            Some(id.as_str())
        );
        assert!(futures::poll!(&mut publish).is_pending());
        drop(publish);

        let held = client.group_distribution_lock(&fixture.group).await;
        let lock = client
            .group_distribution_locks
            .get(&fixture.group)
            .await
            .expect("cached distribution lock");
        let lock_refs = Arc::strong_count(&lock);
        assert!(
            fixture.deliver_nack(id.as_str(), "421"),
            "the settler must claim the rejection"
        );
        wait_for_lock_waiter(&lock, lock_refs).await;
        assert!(
            !prepared.has_retry_wire_for_tests(),
            "the retry wire stays consumed while rollback is blocked"
        );
        let mut blocked_retry = Box::pin(prepared.publish());
        match futures::poll!(&mut blocked_retry) {
            std::task::Poll::Ready(Err(crate::ScheduledError::AlreadyAttempted)) => {}
            other => panic!("retry must be AlreadyAttempted while rollback runs: {other:?}"),
        }
        drop(blocked_retry);
        drop(held);

        wait_for_group_cache_invalidation(&fixture).await;
        crate::test_utils::poll_until("rejected wire restored after rollback", || {
            prepared.has_retry_wire_for_tests()
        })
        .await;

        retry_rejected_schedule(&fixture, &mut prepared, &id).await;
    }

    /// Rotating the connection generation before the rejection lands
    /// makes the queued rollback stale. The settler must not restore
    /// the wire or touch successor-generation state.
    #[tokio::test]
    async fn a_group_rejection_after_generation_rotation_never_restores_the_wire() {
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let fixture = GroupSendFixture::new().await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let mut publish = Box::pin(prepared.publish());
        let initial = fixture.drive_cold_send_until_marked(&mut publish).await;
        assert_eq!(
            initial.get().attrs().optional_string("id").as_deref(),
            Some(id.as_str())
        );
        assert!(futures::poll!(&mut publish).is_pending());
        drop(publish);
        assert_eq!(fixture.member_has_sender_key().await, Some(true));

        let generation = client
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire);
        client.set_generation_for_test(generation + 1, std::sync::atomic::Ordering::Release);
        assert!(
            fixture.deliver_nack(id.as_str(), "421"),
            "the settler must claim the rejection"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            assert!(
                !prepared.has_retry_wire_for_tests(),
                "stale generation rollback must not restore the wire"
            );
            tokio::task::yield_now().await;
        }
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(true),
            "successor-generation marks stay untouched"
        );
        assert!(
            fixture
                .client
                .get_group_cache()
                .get(&fixture.group)
                .await
                .is_some(),
            "successor routing cache stays untouched"
        );
        assert!(matches!(
            prepared.publish().await,
            Err(crate::ScheduledError::AlreadyAttempted)
        ));
    }

    /// Cold metadata path: with the routing cache evicted, a later
    /// same-group send stalls on the metadata lock inside routing
    /// resolution, before any bounded distribution acquisition. That
    /// wait is bounded too, fails closed with no stanza and no group
    /// query, and converges once the stalled marking releases.
    #[tokio::test]
    async fn a_cold_group_send_times_out_on_stalled_routing_after_cache_eviction() {
        use crate::client::NodeFilter;
        use crate::store::release::tests::ProbeBackend;
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let (mut probe, _dropped) = ProbeBackend::new();
        let (unpark, parked) = async_channel::bounded(1);
        let (entered, entry) = async_channel::bounded(1);
        probe.gate_method = "set_sender_key_status";
        probe.gate_once = true;
        probe.gate = Some(parked);
        probe.entered = Some(entered);
        let fixture = GroupSendFixture::with_probe_backend(Arc::new(probe)).await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;

        tokio::time::pause();
        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let mut publish = Box::pin(prepared.publish());
        let capture = client.wait_for_sent_node(
            NodeFilter::tag("message")
                .attr("id", id.as_str())
                .with_child("meta"),
        );
        tokio::select! {
            biased;
            done = &mut publish => panic!("publish finished before the gate: {done:?}"),
            stanza = capture => {
                stanza.expect("capture must survive");
            }
        }
        tokio::select! {
            biased;
            done = &mut publish => panic!("publish finished before the gate: {done:?}"),
            entered = entry.recv() => {
                entered.expect("entered channel must survive");
            }
        }
        drop(publish);

        fixture
            .client
            .get_group_cache()
            .invalidate(&fixture.group)
            .await;
        let frames_before = fixture.transport.sent_count();
        let blocked = tokio::spawn({
            let client = Arc::clone(&client);
            let group = fixture.group.clone();
            async move {
                client
                    .send_message_with_options(
                        group,
                        wa::Message::text("newer"),
                        SendOptions::default()
                            .with_message_id(crate::MessageId::new("BLOCKED-SEND").unwrap()),
                    )
                    .await
            }
        });
        for _ in 0..10 {
            if blocked.is_finished() {
                break;
            }
            tokio::time::advance(Duration::from_secs(10)).await;
            tokio::task::yield_now().await;
        }
        assert!(
            blocked.is_finished(),
            "cold send must fail on the bounded routing wait"
        );
        // The cold path times out in the metadata guard before the send
        // reaches its own distribution lock, so the refusal arrives typed
        // as a group-query failure wrapping the lock timeout, not as a
        // send-preparation failure. Pin that classification.
        match blocked.await.expect("blocked task must not panic") {
            Err(SendError::GroupQuery(group)) => {
                let GroupError::Internal(inner) = group.as_ref() else {
                    panic!("cold send must fail in the metadata guard, got: {group:?}");
                };
                assert!(
                    matches!(
                        inner.downcast_ref::<SendInternalError>(),
                        Some(SendInternalError::GroupDistributionLockTimeout)
                    ),
                    "unexpected cold-send error: {inner}"
                );
            }
            other => panic!("cold send must fail closed, got: {other:?}"),
        }
        assert_eq!(
            scheduled_message_frame_count(&fixture.transport, "BLOCKED-SEND").await,
            0,
            "a timed-out cold send writes no stanza"
        );
        for index in frames_before..fixture.transport.sent_count() {
            let node = fixture.stanza(index).await;
            assert_ne!(
                node.get().attrs().optional_string("xmlns").as_deref(),
                Some("w:g2"),
                "no group query goes out while routing is blocked"
            );
        }

        unpark.send(()).await.expect("gate receiver must live");
        drop(client.group_distribution_lock(&fixture.group).await);
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(true),
            "the stalled marking converges after gate release"
        );
        tokio::time::resume();

        let frames_before = fixture.transport.sent_count();
        let answerer = tokio::spawn({
            let client = Arc::clone(&client);
            let transport = Arc::clone(&fixture.transport);
            let group = fixture.group.clone();
            let member = fixture.member.clone();
            async move {
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                let request_id = loop {
                    let mut found = None;
                    for index in frames_before..transport.sent_count() {
                        let node = crate::test_utils::decode_sent_iq(&transport, index).await;
                        let node = node.get();
                        if node.attrs().optional_string("xmlns").as_deref() == Some("w:g2") {
                            found = node.attrs().optional_string("id").map(|id| id.to_string());
                            break;
                        }
                    }
                    if let Some(request_id) = found {
                        break request_id;
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "recovered send must re-query group metadata"
                    );
                    tokio::task::yield_now().await;
                };
                let response = NodeBuilder::new("iq")
                    .attr("type", "result")
                    .attr("id", request_id.clone())
                    .attr("from", group.to_string())
                    .children([NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("subject", "Test Group")
                        .children([NodeBuilder::new("participant")
                            .attr("jid", member.to_string())
                            .build()])
                        .build()])
                    .build();
                crate::test_utils::answer_iq(&client, &request_id, &response).await;
            }
        });
        fixture.send_with_id("AFTER-GATE").await;
        tokio::time::timeout(Duration::from_secs(10), answerer)
            .await
            .expect("metadata answerer must finish")
            .expect("metadata answerer must not panic");
        assert_eq!(fixture.member_has_sender_key().await, Some(true));
    }

    /// A scheduled publish parked inside its marking backend write
    /// must not stall an ordinary send to a different group behind
    /// the global registry lock: that send writes and completes its
    /// own marking while the first write is still parked. A topology
    /// change touching the parked attempt's member meanwhile is
    /// reconciled when the late write lands, leaving it cold instead
    /// of warm-forever, while the completed send's marks survive.
    #[tokio::test]
    async fn an_ordinary_send_completes_while_a_scheduled_marking_write_is_parked() {
        use crate::client::NodeFilter;
        use crate::store::release::tests::ProbeBackend;
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let (mut probe, _dropped) = ProbeBackend::new();
        let (unpark, parked) = async_channel::bounded(1);
        let (entered, entry) = async_channel::bounded(1);
        probe.gate_method = "set_sender_key_status";
        probe.gate_once = true;
        probe.gate = Some(parked);
        probe.entered = Some(entered);
        let fixture = GroupSendFixture::with_probe_backend(Arc::new(probe)).await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        let unrelated = client
            .get_group_cache()
            .get(&fixture.group)
            .await
            .expect("seeded routing")
            .participants[1]
            .clone();
        let other_group: Jid = "120363000000000099@g.us".parse().unwrap();
        client
            .get_group_cache()
            .insert(
                other_group.clone(),
                Arc::new(wacore::client::context::GroupRoutingInfo::new(
                    vec![fixture.own_sending.clone(), unrelated.clone()],
                    AddressingMode::Pn,
                )),
            )
            .await;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;

        tokio::time::pause();
        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        let mut publish = Box::pin(prepared.publish());
        let capture = client.wait_for_sent_node(
            NodeFilter::tag("message")
                .attr("id", id.as_str())
                .with_child("meta"),
        );
        tokio::select! {
            biased;
            done = &mut publish => panic!("publish finished before the gate: {done:?}"),
            stanza = capture => {
                stanza.expect("capture must survive");
            }
        }
        tokio::select! {
            biased;
            done = &mut publish => panic!("publish finished before the gate: {done:?}"),
            entered = entry.recv() => {
                entered.expect("entered channel must survive");
            }
        }
        drop(publish);

        let ordinary = tokio::spawn({
            let client = Arc::clone(&client);
            let other_group = other_group.clone();
            async move {
                client
                    .send_message_with_options(
                        other_group,
                        wa::Message::text("ordinary"),
                        SendOptions::default()
                            .with_message_id(crate::MessageId::new("B-SEND").unwrap()),
                    )
                    .await
            }
        });
        for _ in 0..16 {
            if ordinary.is_finished() {
                break;
            }
            tokio::time::advance(Duration::from_secs(2)).await;
            tokio::task::yield_now().await;
        }
        assert!(
            ordinary.is_finished(),
            "the ordinary send must complete while the scheduled marking write is parked"
        );
        ordinary
            .await
            .expect("ordinary task must not panic")
            .expect("ordinary send must succeed");
        assert_eq!(
            scheduled_message_frame_count(&fixture.transport, "B-SEND").await,
            1,
            "the ordinary stanza reached the wire"
        );
        let other_rows = client
            .persistence_manager
            .get_sender_key_devices(&other_group.to_string())
            .await
            .expect("other group rows must read");
        assert_eq!(
            crate::sender_key_device_cache::SenderKeyDeviceMap::from_db_rows(&other_rows)
                .device_has_key(&unrelated.user, 0),
            Some(true),
            "the ordinary send marked its own group warm"
        );

        // A topology cleanup touches the parked attempt's member
        // while its write is still in flight.
        {
            let registry = client.device_topology.lock_registry().await;
            client
                .device_topology
                .record_registry(&registry, [fixture.member.user.as_str()]);
        }

        unpark.send(()).await.expect("gate receiver must live");
        tokio::time::resume();
        let deadline = wacore::time::Instant::now() + Duration::from_secs(10);
        while fixture.member_has_sender_key().await != Some(false) {
            assert!(
                wacore::time::Instant::now() < deadline,
                "the late commit must reconcile against the topology touch"
            );
            tokio::task::yield_now().await;
        }
        let other_rows = client
            .persistence_manager
            .get_sender_key_devices(&other_group.to_string())
            .await
            .expect("other group rows must read after convergence");
        assert_eq!(
            crate::sender_key_device_cache::SenderKeyDeviceMap::from_db_rows(&other_rows)
                .device_has_key(&unrelated.user, 0),
            Some(true),
            "the completed send's marks survive the late reconciliation"
        );
    }

    /// The corrective cold write of phase-3 reconciliation is gated
    /// specifically: a topology touch lands while the first marking
    /// write is parked, the touch forces a corrective write, and
    /// while that corrective write is parked another group's send
    /// still completes. Releasing it lands the affected member cold.
    #[tokio::test]
    async fn an_ordinary_send_completes_while_the_corrective_cold_write_is_parked() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let (mut probe, _dropped) = ProbeBackend::new();
        let (unpark, parked) = async_channel::bounded(4);
        let (entered, entry) = async_channel::bounded(4);
        let gate_toggle = Arc::new(AtomicBool::new(true));
        probe.gate_method = "set_sender_key_status";
        probe.gate_once = false;
        probe.gate_enabled = Some(gate_toggle.clone());
        probe.gate = Some(parked);
        probe.entered = Some(entered);
        let fixture = GroupSendFixture::with_probe_backend(Arc::new(probe)).await;
        let client = Arc::clone(&fixture.client);
        let unrelated = client
            .get_group_cache()
            .get(&fixture.group)
            .await
            .expect("seeded routing")
            .participants[1]
            .clone();
        let other_group: Jid = "120363000000000099@g.us".parse().unwrap();
        client
            .get_group_cache()
            .insert(
                other_group.clone(),
                Arc::new(wacore::client::context::GroupRoutingInfo::new(
                    vec![fixture.own_sending.clone(), unrelated.clone()],
                    AddressingMode::Pn,
                )),
            )
            .await;

        async fn wait_entered(entry: &async_channel::Receiver<()>) {
            let deadline = wacore::time::Instant::now() + Duration::from_secs(5);
            loop {
                match entry.try_recv() {
                    Ok(()) => break,
                    Err(async_channel::TryRecvError::Empty) => {
                        assert!(
                            wacore::time::Instant::now() < deadline,
                            "gated write must park"
                        );
                        tokio::task::yield_now().await;
                    }
                    Err(async_channel::TryRecvError::Closed) => panic!("entered channel closed"),
                }
            }
        }

        tokio::time::pause();
        let first_send = tokio::spawn({
            let client = Arc::clone(&client);
            let group = fixture.group.clone();
            async move {
                client
                    .send_message_with_options(
                        group,
                        wa::Message::text("first"),
                        SendOptions::default()
                            .with_message_id(crate::MessageId::new("A-FIRST").unwrap()),
                    )
                    .await
            }
        });
        wait_entered(&entry).await;
        {
            let registry = client.device_topology.lock_registry().await;
            client
                .device_topology
                .record_registry(&registry, [fixture.member.user.as_str()]);
        }
        unpark.send(()).await.expect("gate receiver must live");
        wait_entered(&entry).await;

        gate_toggle.store(false, Ordering::Relaxed);
        let ordinary = tokio::spawn({
            let client = Arc::clone(&client);
            let other_group = other_group.clone();
            async move {
                client
                    .send_message_with_options(
                        other_group,
                        wa::Message::text("ordinary"),
                        SendOptions::default()
                            .with_message_id(crate::MessageId::new("B-SEND").unwrap()),
                    )
                    .await
            }
        });
        for _ in 0..16 {
            if ordinary.is_finished() {
                break;
            }
            tokio::time::advance(Duration::from_secs(2)).await;
            tokio::task::yield_now().await;
        }
        assert!(
            ordinary.is_finished(),
            "group B must finish while group A's corrective write is parked"
        );
        ordinary
            .await
            .expect("ordinary task must not panic")
            .expect("ordinary send must succeed");
        let other_rows = client
            .persistence_manager
            .get_sender_key_devices(&other_group.to_string())
            .await
            .expect("other group rows must read");
        assert_eq!(
            crate::sender_key_device_cache::SenderKeyDeviceMap::from_db_rows(&other_rows)
                .device_has_key(&unrelated.user, 0),
            Some(true),
            "group B marked warm while the corrective write was parked"
        );

        unpark.send(()).await.expect("gate receiver must live");
        tokio::time::resume();
        let deadline = wacore::time::Instant::now() + Duration::from_secs(10);
        while fixture.member_has_sender_key().await != Some(false) {
            assert!(
                wacore::time::Instant::now() < deadline,
                "the corrective write must land the member cold after release"
            );
            tokio::task::yield_now().await;
        }
        first_send
            .await
            .expect("first task must not panic")
            .expect("first send must succeed");
        let other_rows = client
            .persistence_manager
            .get_sender_key_devices(&other_group.to_string())
            .await
            .expect("other group rows must read after convergence");
        assert_eq!(
            crate::sender_key_device_cache::SenderKeyDeviceMap::from_db_rows(&other_rows)
                .device_has_key(&unrelated.user, 0),
            Some(true),
            "group B's marks survive the corrective write"
        );
    }

    /// Cancelling the ordinary inline sender after the phase-2 warm
    /// write committed but before revalidation must not lose the
    /// reconciliation: the stale warm mark stays observable in
    /// storage until the corrective cold write lands, and the
    /// detached reconciliation lands it even though the sender
    /// future is gone.
    #[tokio::test]
    async fn cancelling_after_the_warm_commit_still_reconciles_touched_devices() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let (mut probe, _dropped) = ProbeBackend::new();
        let (unpark, parked) = async_channel::bounded(4);
        let (entered, entry) = async_channel::bounded(4);
        let gate_toggle = Arc::new(AtomicBool::new(true));
        probe.gate_method = "set_sender_key_status";
        probe.gate_once = false;
        probe.gate_enabled = Some(gate_toggle.clone());
        probe.gate = Some(parked);
        probe.entered = Some(entered);
        let fixture = GroupSendFixture::with_probe_backend(Arc::new(probe)).await;
        let client = Arc::clone(&fixture.client);

        async fn wait_entered(entry: &async_channel::Receiver<()>) {
            let deadline = wacore::time::Instant::now() + Duration::from_secs(5);
            loop {
                match entry.try_recv() {
                    Ok(()) => break,
                    Err(async_channel::TryRecvError::Empty) => {
                        assert!(
                            wacore::time::Instant::now() < deadline,
                            "gated write must park"
                        );
                        tokio::task::yield_now().await;
                    }
                    Err(async_channel::TryRecvError::Closed) => panic!("entered channel closed"),
                }
            }
        }

        tokio::time::pause();
        let first_send = tokio::spawn({
            let client = Arc::clone(&client);
            let group = fixture.group.clone();
            async move {
                client
                    .send_message_with_options(
                        group,
                        wa::Message::text("first"),
                        SendOptions::default()
                            .with_message_id(crate::MessageId::new("A-CANCEL").unwrap()),
                    )
                    .await
            }
        });
        wait_entered(&entry).await;
        {
            let registry = client.device_topology.lock_registry().await;
            client
                .device_topology
                .record_registry(&registry, [fixture.member.user.as_str()]);
        }
        unpark.send(()).await.expect("gate receiver must live");
        wait_entered(&entry).await;
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(true),
            "the phase-2 commit is observable while revalidation is parked"
        );

        first_send.abort();
        tokio::time::resume();
        gate_toggle.store(false, Ordering::Relaxed);
        let deadline = wacore::time::Instant::now() + Duration::from_secs(10);
        while fixture.member_has_sender_key().await != Some(false) {
            let _ = unpark.try_send(());
            assert!(
                wacore::time::Instant::now() < deadline,
                "reconciliation must land the touched member cold after cancellation"
            );
            tokio::task::yield_now().await;
        }
        assert!(first_send.await.is_err(), "the sender task was aborted");
    }

    #[tokio::test]
    async fn dropped_marking_guard_with_failed_chain_read_pends_cold_and_converges() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let (mut probe, _dropped) = ProbeBackend::new();
        let chain_read_toggle = Arc::new(AtomicBool::new(false));
        probe.fail_before_method = Some(("get_sender_key", chain_read_toggle.clone()));
        let fixture = GroupSendFixture::with_probe_backend(Arc::new(probe)).await;
        let client = Arc::clone(&fixture.client);
        let group = fixture.group.to_string();
        fixture.send_text("first").await;
        let chain = client
            .own_sender_chain(&group, &fixture.own_sending)
            .await
            .unwrap();
        client.flush_signal_cache_batch_safe().await.unwrap();
        client.signal_cache.clear().await;
        let devices = [fixture.member.clone()];
        client.pend_sender_key_reconciling(&group, &devices, Some(chain));
        client.sender_key_device_cache.invalidate(&group).await;
        chain_read_toggle.store(true, Ordering::Relaxed);
        let guard = MarkingRevalidateGuard {
            armed: true,
            client: Arc::downgrade(&client),
            runtime: Arc::clone(&client.runtime),
            group_jid: std::borrow::Cow::Borrowed(&group),
            devices: std::borrow::Cow::Borrowed(&devices),
            snapshot_generation: client.device_topology.current(),
            group_info: None,
            sender: Some(fixture.own_sending.clone()),
            chain: Some(chain),
            distribution_guard: None,
        };
        drop(guard);

        let deadline = wacore::time::Instant::now() + Duration::from_secs(10);
        loop {
            let owed = client.owed_sender_key_cold(&group);
            if owed
                .iter()
                .any(|(device, saved)| device == &fixture.member && *saved == Some(chain))
            {
                break;
            }
            assert!(
                wacore::time::Instant::now() < deadline,
                "failed chain read must retain cold cleanup: {owed:?}"
            );
            tokio::task::yield_now().await;
        }
        assert_eq!(
            client
                .skdm_device_map(&group)
                .await
                .device_has_key(&fixture.member.user, 0),
            Some(false)
        );
        assert_eq!(fixture.member_has_sender_key().await, Some(true));
        chain_read_toggle.store(false, Ordering::Relaxed);
        let deadline = wacore::time::Instant::now() + Duration::from_secs(10);
        loop {
            client
                .retry_pending_sender_key_cold(&fixture.group, &group, Some(&fixture.own_sending))
                .await
                .unwrap();
            if fixture.member_has_sender_key().await == Some(false)
                && client.owed_sender_key_cold(&group).is_empty()
            {
                break;
            }
            assert!(
                wacore::time::Instant::now() < deadline,
                "cold cleanup must converge"
            );
            tokio::task::yield_now().await;
        }
    }

    /// A confirmed chain change stands the cancelled-marking guard
    /// down without pending cold cleanup. Confirmed absence and a
    /// successor chain both prove the pass no longer owns the marks,
    /// unlike a failed lookup, which keeps the debt owed.
    #[tokio::test]
    async fn marking_guard_stands_down_on_confirmed_chain_absence_or_successor() {
        use crate::store::release::tests::ProbeBackend;
        use std::time::Duration;
        use wacore::libsignal::protocol::{KeyPair, SenderKeyRecord};
        use wacore::libsignal::store::sender_key_name::SenderKeyName;

        for successor in [false, true] {
            let (probe, _dropped) = ProbeBackend::new();
            let fixture = GroupSendFixture::with_probe_backend(Arc::new(probe)).await;
            let client = Arc::clone(&fixture.client);
            let group_str = fixture.group.to_string();
            fixture.send_text("first").await;

            let stamped_chain = client
                .own_sender_chain(&group_str, &fixture.own_sending)
                .await
                .expect("the marking pass stamps its chain");
            let devices = [fixture.member.clone()];
            client.pend_sender_key_reconciling(&group_str, &devices, Some(stamped_chain));
            client.sender_key_device_cache.invalidate(&group_str).await;
            let map = client.skdm_device_map(&group_str).await;
            assert_eq!(
                map.device_has_key(&fixture.member.user, 0),
                Some(false),
                "the reconciling debt reads cold before the guard drops"
            );

            let name = SenderKeyName::from_parts(
                &group_str,
                fixture.own_sending.to_protocol_address().as_str(),
            );
            if successor {
                let pair = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
                let mut record = SenderKeyRecord::new_empty();
                record
                    .add_sender_key_state(
                        3,
                        4242,
                        0,
                        crate::MessageSecret::from_bytes([7u8; 32]).as_bytes(),
                        pair.public_key,
                        Some(pair.private_key),
                    )
                    .expect("successor chain record must build");
                client.signal_cache.put_sender_key(&name, record).await;
            } else {
                let backend = client.persistence_manager.backend();
                client
                    .signal_cache
                    .delete_sender_key_durable(&name, backend.as_ref())
                    .await
                    .expect("chain deletion must land");
            }

            let guard = MarkingRevalidateGuard {
                armed: true,
                client: Arc::downgrade(&client),
                runtime: Arc::clone(&client.runtime),
                group_jid: std::borrow::Cow::Borrowed(&group_str),
                devices: std::borrow::Cow::Borrowed(&devices),
                snapshot_generation: client.device_topology.current(),
                group_info: None,
                sender: Some(fixture.own_sending.clone()),
                chain: Some(stamped_chain),
                distribution_guard: None,
            };
            drop(guard);

            let deadline = wacore::time::Instant::now() + Duration::from_secs(10);
            loop {
                client.sender_key_device_cache.invalidate(&group_str).await;
                let map = client.skdm_device_map(&group_str).await;
                if map.device_has_key(&fixture.member.user, 0) == Some(true) {
                    break;
                }
                assert!(
                    wacore::time::Instant::now() < deadline,
                    "a confirmed chain change must stand the guard down, successor={successor}"
                );
                tokio::task::yield_now().await;
            }
            assert!(
                client
                    .owed_sender_key_cold(&group_str)
                    .iter()
                    .all(|(device, _)| device != &fixture.member),
                "a stand-down must not pend cold cleanup, successor={successor}"
            );
        }
    }

    /// Cubic #2250: a dropped publish rejected after the drop settles its
    /// retry wire back into the preparation's restore cell (owned by the
    /// detached settler), so the schedule can be published again.
    #[tokio::test]
    async fn a_dropped_publish_rejected_with_420_restores_its_retry_wire() {
        use crate::ScheduledAcknowledgement;
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let (peer, _) = seed_dm_wire_namespace_state(&client).await;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let mut prepared = client
            .scheduled()
            .prepare(
                peer.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        assert!(prepared.has_retry_wire_for_tests());

        let mut publish = Box::pin(prepared.publish());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut seen_initial = false;
        loop {
            if !seen_initial {
                for index in 0..transport.sent_count() {
                    let node = crate::test_utils::decode_sent_iq(&transport, index).await;
                    let node = node.get();
                    if node.attrs().optional_string("id").as_deref() == Some(id.as_str())
                        && node.get_optional_child("meta").is_some()
                    {
                        seen_initial = true;
                    }
                }
            }
            if seen_initial {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the publish stanza must reach the wire"
            );
            tokio::select! {
                biased;
                done = &mut publish => panic!("publish finished before the drop: {done:?}"),
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
        }
        for _ in 0..5 {
            assert!(futures::poll!(&mut publish).is_pending());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        drop(publish);

        let nack = NodeBuilder::new("ack")
            .attr("class", "message")
            .attr("id", id.as_str())
            .attr("error", "420")
            .build();
        assert!(
            client.handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&nack)),
            "the settler must claim the ack after the caller dropped"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !prepared.has_retry_wire_for_tests() {
            assert!(
                std::time::Instant::now() < deadline,
                "the rejection settle must restore the retry wire into the cell"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // The restored wire makes the same preparation publishable again.
        let capture = client.wait_for_sent_node(
            crate::client::NodeFilter::tag("message")
                .attr("id", id.as_str())
                .with_child("meta"),
        );
        let (result, ()) = tokio::join!(prepared.publish(), async {
            tokio::time::timeout(Duration::from_secs(3), capture)
                .await
                .unwrap()
                .unwrap();
            let ack = NodeBuilder::new("ack")
                .attr("class", "message")
                .attr("id", id.as_str())
                .build();
            assert!(client.handle_ack_response_arc(&crate::test_utils::node_to_owned_ref(&ack)));
        });
        assert_eq!(
            result.unwrap().acknowledgement,
            ScheduledAcknowledgement::Accepted
        );
        assert!(!prepared.has_retry_wire_for_tests());
    }

    /// Greptile #2250: a write that started and then failed may already have
    /// a reply queued. The context still reaches the settler on that path, so
    /// a definite rejection restores the publish retry wire cell (and runs
    /// the group rollback) instead of being dropped unread with the receiver.
    /// Group fixture: its caches are warm, so the stanza is the first frame
    /// the armed transport failure can hit.
    #[tokio::test]
    async fn a_write_error_after_the_write_started_still_settles_the_arrived_ack() {
        use crate::ScheduledAcknowledgement;
        use std::time::Duration;
        use wacore::iq::abprops::web;

        let fixture = GroupSendFixture::new().await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = &fixture.client;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let mut prepared = client
            .scheduled()
            .prepare(
                fixture.group.clone(),
                wa::Message::text("later"),
                client.runtime.wall_time_secs_u64() + 7200,
            )
            .unwrap();
        let id = prepared.message_ref().unwrap().id().clone();
        assert!(prepared.has_retry_wire_for_tests());

        fixture.transport.fail_next_sends(1);
        let result = tokio::time::timeout(Duration::from_secs(5), prepared.publish())
            .await
            .expect("the started-write failure must surface promptly")
            .unwrap();
        assert_eq!(
            result.acknowledgement,
            ScheduledAcknowledgement::Indeterminate
        );
        assert_eq!(fixture.transport.failed_sends(), 1);
        assert!(
            !prepared.has_retry_wire_for_tests(),
            "the wire is taken by the failed attempt and not yet settled"
        );

        assert!(
            fixture.deliver_nack(id.as_str(), "420"),
            "the settler must still claim the ack that raced the write error"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !prepared.has_retry_wire_for_tests() {
            assert!(
                std::time::Instant::now() < deadline,
                "the rejection settle must restore the retry wire into the cell"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while fixture
            .client
            .get_group_cache()
            .get(&fixture.group)
            .await
            .is_some()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "the 420 rollback must invalidate the group cache"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// CodeRabbit #2250: with a DB-only retry cache a failed store lets the
    /// cancel reach the wire with no retry row behind it. The settler
    /// retains the cancel payload, so a phash mismatch still resends it to
    /// the missed device instead of giving up on the missing row.
    #[tokio::test]
    async fn an_unschedule_without_a_retry_row_still_repairs_on_phash_mismatch() {
        use crate::ScheduledAcknowledgement;
        use crate::client::NodeFilter;
        use std::time::Duration;
        use wacore::iq::abprops::web;
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};

        let fixture = GroupSendFixture::new().await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = &fixture.client;
        client
            .ab_props()
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [(web::SCHEDULED_MESSAGES_SENDER_ENABLED.code, "true".into())].into_iter(),
            )
            .await;
        let target = crate::MessageRef::new(
            &fixture.group,
            crate::MessageId::new("SCHEDULED-ORIGINAL").unwrap(),
            None,
            true,
        )
        .unwrap();
        let missed = fixture.member.with_device(2);
        crate::test_utils::seed_peer_session(client, &missed).await;

        let initial = client.wait_for_sent_node(NodeFilter::tag("message").attr("edit", "7"));
        let repair =
            client.wait_for_sent_node(NodeFilter::tag("message").attr("device_fanout", "false"));
        let timeout = Duration::from_secs(5);
        let scheduled = client.scheduled();
        let (cancelled, cancel_id) =
            tokio::join!(scheduled.unschedule(&target, "test-key"), async {
                let stanza = tokio::time::timeout(Duration::from_secs(3), initial)
                    .await
                    .unwrap()
                    .unwrap();
                let id = stanza.attrs().optional_string("id").unwrap().into_owned();
                // Simulate the failed DB-only store: no retry row is
                // written before settlement, so the row is absent
                // exactly as after a failed store.
                assert!(
                    client
                        .recent_message_bytes(&fixture.group, &id)
                        .await
                        .is_none(),
                    "the retry row stays absent, as after a failed store"
                );
                let user: Arc<str> = fixture.member.user.as_str().into();
                client
                    .device_registry_cache
                    .raw_insert_for_tests(
                        user.clone(),
                        Arc::new(DeviceListRecord {
                            user,
                            devices: [DeviceInfo::new(0, None), DeviceInfo::new(2, None)].into(),
                            timestamp: wacore::time::now_secs(),
                            phash: None,
                            raw_id: None,
                        }),
                    )
                    .await;
                let generation = client
                    .connection_generation
                    .load(std::sync::atomic::Ordering::Acquire);
                *client
                    .pending_group_device_resync
                    .refresh(generation, &fixture.group)
                    .lock()
                    .await = Some(true);
                assert!(fixture.deliver_ack(&id, Some("2:delta")).await);
                id
            });
        assert_eq!(
            cancelled.unwrap().acknowledgement,
            ScheduledAcknowledgement::Indeterminate
        );

        let stanza = tokio::time::timeout(timeout, repair)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            stanza.attrs().optional_string("id").as_deref(),
            Some(cancel_id.as_str())
        );
        assert_eq!(stanza.attrs().optional_string("edit").as_deref(), Some("7"));
        assert!(stanza.get_optional_child("meta").is_none());
        let participants = stanza.get_optional_child("participants").unwrap();
        let Some(NodeContent::Nodes(targets)) = participants.content.as_ref() else {
            panic!("repair participants must contain the missed device");
        };
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].attrs().optional_jid("jid"), Some(missed));
    }

    /// `parse_ack` reads the rejection from `code` before `error`; the group
    /// rollback must accept the same shapes.
    #[tokio::test]
    async fn a_code_only_rejection_also_unmarks() {
        let fixture = GroupSendFixture::new().await;
        let message_id = "GROUPSKDMNACKCODE";
        fixture.send_with_id(message_id).await;
        assert_eq!(fixture.member_has_sender_key().await, Some(true));

        assert!(fixture.deliver_nack_in(message_id, "code", "420"));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while fixture.member_has_sender_key().await == Some(true) {
            assert!(
                std::time::Instant::now() < deadline,
                "a code-only 420 must un-mark too"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// A 420/421 for a stanza written on a previous connection says nothing
    /// about the current routing state and must not roll it back.
    #[tokio::test]
    async fn a_rejection_from_an_old_connection_keeps_the_marking() {
        let fixture = GroupSendFixture::new().await;
        let message_id = "GROUPSKDMNACKOLD";
        fixture.send_with_id(message_id).await;
        assert_eq!(fixture.member_has_sender_key().await, Some(true));

        use std::sync::atomic::Ordering;
        let current = fixture.client.connection_generation.load(Ordering::Acquire);
        fixture
            .client
            .set_generation_for_test(current + 1, Ordering::Release);
        fixture.deliver_nack(message_id, "421");

        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(
            fixture.member_has_sender_key().await,
            Some(true),
            "an old-connection nack must not un-mark"
        );
    }

    #[tokio::test]
    async fn group_repairs_each_original_id_only_to_missed_devices() {
        use wacore::libsignal::protocol::{
            CiphertextMessage, GenericSignedPreKey, IdentityKey, PreKeyBundle, PreKeySignalMessage,
            SignalMessage, SignedPreKeyStore, UsePQRatchet, message_decrypt, process_prekey_bundle,
        };
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        let fixture = GroupSendFixture::new().await;
        let ids = ["GROUPREPAIR1", "GROUPREPAIR2"];
        let mut snapshots = Vec::new();
        for id in ids {
            fixture
                .client
                .send_message_with_options(
                    fixture.group.clone(),
                    wa::Message::text(id),
                    SendOptions::default().with_message_id(crate::MessageId::new(id).unwrap()),
                )
                .await
                .unwrap();
            let Some(crate::client::ResponseWaiter::GroupPhash(_, devices)) =
                fixture.client.response_waiters_guard().remove(id)
            else {
                panic!("group waiter missing");
            };
            snapshots.push(devices);
        }
        let mut missed = fixture.member.clone();
        missed.device = 2;
        let receiver = crate::test_utils::create_test_client().await;
        receiver
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(missed.clone())))
            .await;
        let receiver_device = receiver.persistence_manager.get_device_snapshot();
        let mut receiver_stores = receiver.signal_adapter();
        let signed_key = receiver_stores
            .signed_pre_key_store
            .get_signed_pre_key(1.into())
            .await
            .unwrap();
        let bundle = PreKeyBundle::new(
            receiver_device.core.registration_id,
            u32::from(missed.device).into(),
            None,
            1.into(),
            signed_key.public_key().unwrap(),
            signed_key.signature().unwrap(),
            IdentityKey::new(receiver_device.core.identity_key.public_key),
        )
        .unwrap();
        let mut sender_stores = fixture.client.signal_adapter();
        let mut rng = rand::make_rng::<rand::rngs::StdRng>();
        process_prekey_bundle(
            &missed.to_protocol_address(),
            &mut sender_stores.session_store,
            &mut sender_stores.identity_store,
            &bundle,
            &mut rng,
            UsePQRatchet::No,
        )
        .await
        .unwrap();
        fixture
            .client
            .device_registry_cache
            .raw_insert_for_tests(
                Arc::from(fixture.member.user.as_str()),
                Arc::new(DeviceListRecord {
                    user: fixture.member.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(2, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                }),
            )
            .await;
        let generation = fixture
            .client
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let refresh = fixture
            .client
            .pending_group_device_resync
            .refresh(generation, &fixture.group);
        *refresh.lock().await = Some(true);
        let before = fixture.transport.sent_count();
        let device = fixture.client.persistence_manager.get_device_snapshot();
        let key_name = wacore::libsignal::store::sender_key_name::SenderKeyName::from_parts(
            &fixture.group.to_string(),
            fixture.own_sending.to_protocol_address().as_str(),
        );
        let sender_key_before = fixture
            .client
            .signal_cache
            .get_sender_key(&key_name, &*device.backend)
            .await
            .unwrap()
            .unwrap();
        let (first, second) = futures::join!(
            fixture.client.repair_group_message(
                &fixture.group,
                ids[0],
                (*snapshots[0]).clone(),
                snapshots[0].retry_payload.clone(),
                generation,
                None,
            ),
            fixture.client.repair_group_message(
                &fixture.group,
                ids[1],
                (*snapshots[1]).clone(),
                snapshots[1].retry_payload.clone(),
                generation,
                None,
            ),
        );
        first.unwrap();
        second.unwrap();
        let sender_key_after = fixture
            .client
            .signal_cache
            .get_sender_key(&key_name, &*device.backend)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            sender_key_before.serialize().unwrap(),
            sender_key_after.serialize().unwrap(),
            "direct repair must not rotate, advance, or redistribute the sender key"
        );
        let mut seen = std::collections::HashSet::new();
        for index in before..before + 2 {
            let owned = fixture.stanza(index).await;
            let node = owned.get();
            seen.insert(node.attrs().optional_string("id").unwrap().to_string());
            assert_eq!(node.attrs().optional_jid("to"), Some(fixture.group.clone()));
            assert_eq!(
                node.attrs().optional_string("device_fanout").as_deref(),
                Some("false")
            );
            let participants = node.get_optional_child("participants").unwrap();
            let targets: Vec<_> = participants
                .children()
                .unwrap()
                .iter()
                .map(|child| child.attrs().optional_jid("jid").unwrap())
                .collect();
            assert_eq!(targets, vec![missed.clone()]);
            let encrypted = participants.children().unwrap()[0]
                .get_optional_child("enc")
                .unwrap();
            let ciphertext = match encrypted.attrs().optional_string("type").as_deref() {
                Some("pkmsg") => CiphertextMessage::PreKeySignalMessage(
                    PreKeySignalMessage::try_from(encrypted.content_bytes().unwrap()).unwrap(),
                ),
                Some("msg") => CiphertextMessage::SignalMessage(
                    SignalMessage::try_from(encrypted.content_bytes().unwrap()).unwrap(),
                ),
                other => panic!("unexpected direct encryption type {other:?}"),
            };
            let plaintext = message_decrypt(
                &ciphertext,
                &fixture.own_sending.to_protocol_address(),
                &mut receiver_stores.session_store,
                &mut receiver_stores.identity_store,
                &mut receiver_stores.pre_key_store,
                &receiver_stores.signed_pre_key_store,
                &mut rng,
                UsePQRatchet::No,
            )
            .await
            .unwrap()
            .plaintext;
            let unpadded = wacore::messages::unpad_plaintext(plaintext, 2).unwrap();
            let decoded = waproto::codec::message_decode(&unpadded).unwrap();
            let id = node.attrs().optional_string("id").unwrap();
            let original = ids
                .iter()
                .position(|original| *original == id.as_ref())
                .unwrap();
            let expected = {
                let mut proto = wa::Message::default();
                proto.conversation = Some(ids[original].into());
                proto.message_context_info = waproto::protobuf::MessageField::some({
                    let mut proto = wa::MessageContextInfo::default();
                    proto.message_secret = Some(
                        snapshots[original]
                            .message_secret
                            .unwrap()
                            .as_bytes()
                            .to_vec(),
                    );
                    proto.reporting_token_version =
                        Some(wacore::reporting_token::REPORTING_TOKEN_VERSION);
                    proto
                });
                proto
            };
            assert_eq!(
                waproto::codec::message_to_vec(&decoded),
                waproto::codec::message_to_vec(&expected),
                "direct repair must decrypt to the original protobuf and message secret"
            );
            let marker = node.get_optional_child("enc").unwrap();
            assert_eq!(
                marker.attrs().optional_string("type").as_deref(),
                Some("skmsg")
            );
            assert!(marker.content_bytes().is_none_or(|bytes| bytes.is_empty()));
        }
        assert_eq!(
            seen,
            ids.into_iter()
                .map(str::to_owned)
                .collect::<std::collections::HashSet<_>>()
        );
        assert!(fixture.client.response_waiters_guard().is_empty());
    }

    #[tokio::test]
    async fn forced_refresh_cold_send_uses_one_snapshot_for_skdm_phash_and_waiter() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        use waproto::protobuf::Message;
        let fixture = GroupSendFixture::with_addressing(AddressingMode::Pn, 1).await;
        let mut refreshed = fixture.member.clone();
        refreshed.device = 2;
        crate::test_utils::seed_peer_session(&fixture.client, &refreshed).await;
        let guard = fixture.client.group_distribution_lock(&fixture.group).await;
        let mutex = fixture
            .client
            .group_distribution_locks
            .get(&fixture.group)
            .await
            .unwrap();
        let owners = Arc::strong_count(&mutex);
        let client = Arc::clone(&fixture.client);
        let group = fixture.group.clone();
        let send = tokio::spawn(async move {
            client
                .send_message_with_options(
                    group,
                    wa::Message::text("snapshot"),
                    SendOptions::default()
                        .with_message_id(crate::MessageId::new("FROZENGROUPDEVICES").unwrap())
                        .with_device_freshness(crate::cache::Freshness::Refresh),
                )
                .await
        });
        let iq_id = fixture.next_iq_id_with_xmlns(0, "usync").await.unwrap();
        for user in [&fixture.member, &fixture.own_sending] {
            crate::test_utils::seed_adv_primary(&fixture.client, user).await;
        }
        let users = [&fixture.member, &fixture.own_sending]
            .into_iter()
            .map(|jid| {
                let mut devices = vec![NodeBuilder::new("device").attr("id", "0").build()];
                if jid == &fixture.member {
                    devices.push(
                        NodeBuilder::new("device")
                            .attr("id", "2")
                            .attr("key-index", "2")
                            .build(),
                    );
                }
                let index = {
                    let mut proto = wa::ADVKeyIndexList::default();
                    proto.raw_id = Some(1);
                    proto.timestamp = Some(1000);
                    proto.current_index = Some(2);
                    proto.valid_indexes = if jid == &fixture.member {
                        vec![0, 2]
                    } else {
                        vec![0]
                    };
                    proto
                };
                let signed = crate::test_utils::sign_adv_key_index(index.encode_to_vec());
                NodeBuilder::new("user")
                    .attr("jid", jid.clone())
                    .children([NodeBuilder::new("devices")
                        .children([
                            NodeBuilder::new("device-list").children(devices).build(),
                            NodeBuilder::new("key-index-list")
                                .attr("ts", "1000")
                                .bytes(signed.into_vec())
                                .build(),
                        ])
                        .build()])
                    .build()
            })
            .collect::<Vec<_>>();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", iq_id.clone())
            .children([NodeBuilder::new("usync")
                .children([NodeBuilder::new("list").children(users).build()])
                .build()])
            .build();
        crate::test_utils::answer_iq(&fixture.client, &iq_id, &response).await;
        crate::test_utils::poll_until("the cold send to hold its refreshed snapshot", || {
            Arc::strong_count(&mutex) > owners
        })
        .await;
        fixture
            .client
            .device_registry_cache
            .raw_insert_for_tests(
                Arc::from(fixture.member.user.as_str()),
                Arc::new(DeviceListRecord {
                    user: fixture.member.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(3, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                }),
            )
            .await;
        drop(guard);
        send.await.unwrap().unwrap();
        let Some(crate::client::ResponseWaiter::GroupPhash(waiter, sent)) = fixture
            .client
            .response_waiters_guard()
            .remove("FROZENGROUPDEVICES")
        else {
            panic!("group waiter missing");
        };
        assert!(sent.devices.devices().contains(&refreshed));
        assert!(!sent.devices.devices().iter().any(|jid| jid.device == 3));
        assert_eq!(
            Some(waiter.expected.clone()),
            sent.devices.phash(&fixture.own_sending)
        );
        let stanza = fixture.stanza(fixture.transport.sent_count() - 1).await;
        let node = stanza.get();
        assert_eq!(
            node.attrs().optional_string("phash").as_deref(),
            Some(waiter.expected.as_str())
        );
        let targets = node
            .get_optional_child("participants")
            .unwrap()
            .children()
            .unwrap()
            .iter()
            .map(|child| child.attrs().optional_jid("jid").unwrap())
            .collect::<Vec<_>>();
        assert!(targets.contains(&refreshed));
        assert!(!targets.iter().any(|jid| jid.device == 3));
    }

    #[tokio::test]
    async fn registry_device_reuse_during_socket_send_cannot_restore_warm_marks() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        struct PausedTransport {
            capture: Arc<crate::transport::mock::CapturingMockTransport>,
            entered: tokio::sync::Notify,
            release: tokio::sync::Semaphore,
        }
        #[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
        #[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
        impl crate::transport::Transport for PausedTransport {
            async fn send(
                &self,
                data: bytes::Bytes,
            ) -> Result<(), crate::transport::TransportError> {
                crate::transport::Transport::send(self.capture.as_ref(), data).await?;
                self.entered.notify_one();
                self.release.acquire().await.unwrap().forget();
                Ok(())
            }
            async fn disconnect(&self) {}
        }

        for changed_member in [true, false] {
            let fixture = GroupSendFixture::with_addressing(AddressingMode::Pn, 1).await;
            let companion = fixture.member.with_device(7);
            crate::test_utils::seed_peer_session(&fixture.client, &companion).await;
            fixture
                .client
                .update_device_list(DeviceListRecord {
                    user: fixture.member.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(7))].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                })
                .await
                .unwrap();
            let transport = Arc::new(PausedTransport {
                capture: Arc::clone(&fixture.transport),
                entered: tokio::sync::Notify::new(),
                release: tokio::sync::Semaphore::new(0),
            });
            let socket = crate::socket::NoiseSocket::with_observers(
                Arc::clone(&fixture.client.runtime),
                transport.clone() as Arc<dyn crate::transport::Transport>,
                wacore::handshake::NoiseCipher::new(&[0; 32]).unwrap(),
                wacore::handshake::NoiseCipher::new(&[0; 32]).unwrap(),
                crate::socket::noise_socket::SendObservers::with_stats(
                    fixture.client.stats.clone(),
                )
                .with_sent_frames(fixture.client.sent_frame_tap.clone()),
            );
            *fixture.client.noise_socket.lock().unwrap() = Some(Arc::new(socket));
            let client = Arc::clone(&fixture.client);
            let group = fixture.group.clone();
            let send = tokio::spawn(async move {
                client
                    .send_message(group, wa::Message::text("in flight"))
                    .await
            });
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                transport.entered.notified(),
            )
            .await
            .unwrap();
            assert!(!send.is_finished());
            let wire = fixture.stanza(0).await;
            assert!(
                wire.get()
                    .get_optional_child("participants")
                    .unwrap()
                    .children()
                    .unwrap()
                    .iter()
                    .any(|node| node.attrs().optional_jid("jid") == Some(companion.clone()))
            );
            let distribution = fixture
                .client
                .group_distribution_locks
                .get(&fixture.group)
                .await
                .unwrap();
            assert!(
                distribution.try_lock().is_none(),
                "send retains distribution ownership through the socket await"
            );
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                if changed_member {
                    fixture
                        .client
                        .patch_device_remove(&fixture.member.user, 7)
                        .await;
                    fixture
                        .client
                        .update_device_list(DeviceListRecord {
                            user: fixture.member.user.as_str().into(),
                            devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(8))].into(),
                            timestamp: wacore::time::now_secs(),
                            phash: None,
                            raw_id: None,
                        })
                        .await
                        .unwrap();
                } else {
                    fixture
                        .client
                        .update_device_list(DeviceListRecord {
                            user: "155500000099".into(),
                            devices: [DeviceInfo::new(0, None)].into(),
                            timestamp: wacore::time::now_secs(),
                            phash: None,
                            raw_id: None,
                        })
                        .await
                        .unwrap();
                }
            })
            .await
            .expect("registry cleanup must not acquire the distribution lock");
            transport.release.add_permits(1);
            tokio::time::timeout(std::time::Duration::from_secs(5), send)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let group_str = fixture.group.to_string();
            let map = fixture.client.skdm_device_map(&group_str).await;
            if changed_member {
                assert_ne!(map.device_has_key(&fixture.member.user, 7), Some(true));
                let info = fixture
                    .client
                    .get_group_cache()
                    .get(&fixture.group)
                    .await
                    .unwrap();
                let (_, targets) = fixture
                    .client
                    .resolve_skdm_targets_memoized(
                        &fixture.group,
                        &group_str,
                        &info,
                        &fixture.own_sending,
                    )
                    .await
                    .unwrap();
                assert!(
                    targets.contains(&companion),
                    "reused device id must remain an SKDM target"
                );
            } else {
                assert_eq!(
                    map.device_has_key(&fixture.member.user, 7),
                    Some(true),
                    "unrelated-user topology changes must not discard successful distribution marks"
                );
            }
        }
    }

    #[tokio::test]
    async fn warm_mark_revalidation_uses_the_original_group_phone_alias() {
        let client = crate::test_utils::create_test_client().await;
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let lid: Jid = "100000000000001@lid".parse().unwrap();
        let pn: Jid = "155500000001@s.whatsapp.net".parse().unwrap();
        let info = wacore::client::context::GroupRoutingInfo::with_lid_to_pn_map(
            vec![lid.clone()],
            AddressingMode::Lid,
            [(lid.user.clone(), pn.clone())].into_iter().collect(),
        );
        let generation = client.device_topology.current();
        {
            let registry = client.device_topology.lock_registry().await;
            client
                .device_topology
                .record_registry(&registry, [pn.user.as_str()]);
        }
        let _distribution = client.group_distribution_lock(&group).await;
        client
            .update_sender_key_devices(
                &group.to_string(),
                &[lid.with_device(7)],
                generation,
                Some(Arc::new(info.clone())),
            )
            .await;
        assert_ne!(
            client
                .skdm_device_map(&group.to_string())
                .await
                .device_has_key(&lid.user, 7),
            Some(true),
            "a PN registry change must invalidate a LID distribution even without a global alias cache entry"
        );
    }

    #[tokio::test]
    async fn cancelled_ordinary_group_mark_preserves_failed_write_outcome() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};

        let (mut probe, _) = ProbeBackend::new();
        let (entered, waiting) = async_channel::bounded(1);
        let (release, gate) = async_channel::bounded(1);
        let failure = Arc::new(AtomicBool::new(false));
        probe.gate_method = "set_sender_key_status";
        probe.gate_once = true;
        probe.entered = Some(entered);
        probe.gate = Some(gate);
        probe.fail_before_method = Some(("set_sender_key_status", Arc::clone(&failure)));
        let fixture = GroupSendFixture::with_probe_backend(Arc::new(probe)).await;
        crate::test_utils::authenticate_iq_test_client(&fixture.client);
        let client = Arc::clone(&fixture.client);
        let task = tokio::spawn({
            let client = Arc::clone(&client);
            let group = fixture.group.clone();
            async move {
                client
                    .send_message_with_options(
                        group,
                        wa::Message::text("test"),
                        SendOptions::default(),
                    )
                    .await
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), waiting.recv())
            .await
            .unwrap()
            .unwrap();
        failure.store(true, Ordering::SeqCst);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let _ = release.send(()).await;
        let guard = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.group_distribution_lock(&fixture.group),
        )
        .await
        .expect("marking must release the lane");
        assert!(
            client
                .own_sender_chain(&fixture.group.to_string(), &fixture.own_sending)
                .await
                .is_none(),
            "failed marking must retire the transmitted sender chain"
        );
        drop(guard);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn sender_key_mark_write_failure_rotates_own_sender_keys() {
        use crate::sender_key_device_cache::SenderKeyDeviceMap;
        use wacore::libsignal::protocol::SenderKeyRecord;
        use wacore::libsignal::store::sender_key_name::SenderKeyName;

        let client = crate::test_utils::create_test_client().await;
        let own_pn = Jid::from_str("155500000101@s.whatsapp.net").unwrap();
        let own_lid = Jid::from_str("100000000000101@lid").unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(own_pn.clone())))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(own_lid.clone())))
            .await;

        let group: Jid = "120363000000000011@g.us".parse().unwrap();
        let group_str = group.to_string();
        let existing_member = Jid::from_str("100000000000102:0@lid").unwrap();
        let new_member = Jid::from_str("100000000000103:0@lid").unwrap();

        let backend = client.persistence_manager.backend();
        let mut names = Vec::new();
        for own in [&own_lid, &own_pn] {
            let name = SenderKeyName::from_parts(&group_str, own.to_protocol_address().as_str());
            let record = SenderKeyRecord::new_empty();
            backend
                .put_sender_key(name.cache_key(), &record.serialize().unwrap())
                .await
                .unwrap();
            client.signal_cache.put_sender_key(&name, record).await;
            names.push(name);
        }
        client
            .set_sender_key_status_for_devices(
                &group_str,
                std::slice::from_ref(&existing_member),
                true,
                false,
            )
            .await
            .unwrap();
        client
            .sender_key_device_cache
            .get_or_init(&group_str, async {
                Arc::new(SenderKeyDeviceMap::from_db_rows(&[(
                    existing_member.to_string(),
                    true,
                )]))
            })
            .await;

        client
            .persistence_manager
            .fail_sender_key_device_status_writes_for_tests(true);
        let _distribution = client.group_distribution_lock(&group).await;
        client
            .update_sender_key_devices(
                &group_str,
                std::slice::from_ref(&new_member),
                client.device_topology.current(),
                None,
            )
            .await;

        for name in &names {
            assert!(
                client
                    .signal_cache
                    .get_sender_key(name, backend.as_ref())
                    .await
                    .unwrap()
                    .is_none(),
                "sender key {} must be retired after a delivery-mark write failure",
                name.cache_key()
            );
            assert!(
                backend
                    .get_sender_key(name.cache_key())
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        assert!(
            client
                .persistence_manager
                .get_sender_key_devices(&group_str)
                .await
                .unwrap()
                .is_empty()
        );
        let mut rebuilt = false;
        client
            .sender_key_device_cache
            .get_or_init(&group_str, async {
                rebuilt = true;
                Arc::new(SenderKeyDeviceMap::from_db_rows(&[]))
            })
            .await;
        assert!(rebuilt);
    }

    #[tokio::test]
    async fn sender_key_mark_and_clear_failure_still_retires_keys_and_drops_cache() {
        use crate::sender_key_device_cache::SenderKeyDeviceMap;
        use wacore::libsignal::protocol::SenderKeyRecord;
        use wacore::libsignal::store::sender_key_name::SenderKeyName;

        let client = crate::test_utils::create_test_client().await;
        let own_lid = Jid::from_str("100000000000104@lid").unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(own_lid.clone())))
            .await;

        let group: Jid = "120363000000000012@g.us".parse().unwrap();
        let group_str = group.to_string();
        let existing_member = Jid::from_str("100000000000105:0@lid").unwrap();
        let new_member = Jid::from_str("100000000000106:0@lid").unwrap();
        let backend = client.persistence_manager.backend();
        let name = SenderKeyName::from_parts(&group_str, own_lid.to_protocol_address().as_str());
        let record = SenderKeyRecord::new_empty();
        backend
            .put_sender_key(name.cache_key(), &record.serialize().unwrap())
            .await
            .unwrap();
        client.signal_cache.put_sender_key(&name, record).await;
        client
            .set_sender_key_status_for_devices(
                &group_str,
                std::slice::from_ref(&existing_member),
                true,
                false,
            )
            .await
            .unwrap();
        client
            .sender_key_device_cache
            .get_or_init(&group_str, async {
                Arc::new(SenderKeyDeviceMap::from_db_rows(&[(
                    existing_member.to_string(),
                    true,
                )]))
            })
            .await;

        client
            .persistence_manager
            .fail_sender_key_device_status_writes_for_tests(true);
        client
            .persistence_manager
            .fail_sender_key_device_clears_for_tests(true);
        let _distribution = client.group_distribution_lock(&group).await;
        client
            .update_sender_key_devices(
                &group_str,
                std::slice::from_ref(&new_member),
                client.device_topology.current(),
                None,
            )
            .await;

        assert!(
            client
                .signal_cache
                .get_sender_key(&name, backend.as_ref())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            backend
                .get_sender_key(name.cache_key())
                .await
                .unwrap()
                .is_none(),
            "the sender-key row is deleted even when clearing the delivery marks fails"
        );
        // The failed reset leaves the warm row behind the retired chain.
        // Sends must recover from that state (missing chain, not a warm
        // subset send); see queued_cold_send_redistributes_fully_after_chain_retirement.
        let rows = client
            .persistence_manager
            .get_sender_key_devices(&group_str)
            .await
            .unwrap();
        assert_eq!(
            SenderKeyDeviceMap::from_db_rows(&rows).device_has_key(&existing_member.user, 0),
            Some(true),
            "the clear failure keeps the stale warm row in storage"
        );
        let mut rebuilt = false;
        client
            .sender_key_device_cache
            .get_or_init(&group_str, async {
                rebuilt = true;
                Arc::new(SenderKeyDeviceMap::from_db_rows(&[]))
            })
            .await;
        assert!(rebuilt);
    }

    #[tokio::test(start_paused = true)]
    async fn expired_group_repair_does_not_resend() {
        let fixture = GroupSendFixture::new().await;
        fixture.send_with_id("GROUPREPAIREXPIRED").await;
        let generation = fixture
            .client
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let refresh = fixture
            .client
            .pending_group_device_resync
            .refresh(generation, &fixture.group);
        let _blocked_refresh = refresh.lock().await;
        assert!(
            fixture
                .deliver_ack("GROUPREPAIREXPIRED", Some("2:mismatch"))
                .await
        );
        tokio::task::yield_now().await;
        assert_eq!(
            fixture
                .client
                .pending_group_device_resync
                .active_message_count(),
            1
        );
        tokio::time::advance(std::time::Duration::from_secs(301)).await;
        tokio::task::yield_now().await;
        assert_eq!(
            fixture
                .client
                .pending_group_device_resync
                .active_message_count(),
            0
        );
        assert_eq!(fixture.transport.sent_count(), 1);
    }

    #[tokio::test]
    async fn inbound_revoke_blocks_pending_group_resend_only_for_our_original() {
        use wacore::store::traits::{DeviceInfo, DeviceListRecord};
        use wacore::types::message::{MessageInfo, MessageSource};

        for (from_self, admin, wrong_chat, should_cancel) in [
            (true, false, false, true),
            (false, true, false, true),
            (false, false, false, false),
            (true, false, true, false),
        ] {
            let fixture = GroupSendFixture::new().await;
            let id = "GROUPREPAIRREVOKED";
            fixture.send_with_id(id).await;
            let mut missed = fixture.member.clone();
            missed.device = 2;
            crate::test_utils::seed_peer_session(&fixture.client, &missed).await;
            fixture
                .client
                .device_registry_cache
                .raw_insert_for_tests(
                    Arc::from(fixture.member.user.as_str()),
                    Arc::new(DeviceListRecord {
                        user: fixture.member.user.as_str().into(),
                        devices: [DeviceInfo::new(0, None), DeviceInfo::new(2, None)].into(),
                        timestamp: wacore::time::now_secs(),
                        phash: None,
                        raw_id: None,
                    }),
                )
                .await;
            let generation = fixture
                .client
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire);
            let refresh = fixture
                .client
                .pending_group_device_resync
                .refresh(generation, &fixture.group);
            let mut blocked_refresh = refresh.lock().await;
            assert!(fixture.deliver_ack(id, Some("2:mismatch")).await);
            tokio::task::yield_now().await;
            assert_eq!(
                fixture
                    .client
                    .pending_group_device_resync
                    .active_message_count(),
                1
            );

            let revoke = {
                let mut proto_ = wa::Message::default();
                proto_.protocol_message = waproto::protobuf::MessageField::some({
                    let mut proto_ = wa::message::ProtocolMessage::default();
                    proto_.r#type = Some(wa::message::protocol_message::Type::REVOKE);
                    proto_.key = waproto::protobuf::MessageField::some({
                        let mut proto = wa::MessageKey::default();
                        proto.remote_jid = Some(if wrong_chat {
                            "120363000000000099@g.us".into()
                        } else {
                            fixture.group.to_string()
                        });
                        proto.id = Some(id.into());
                        proto.from_me = Some(!admin);
                        proto.participant = admin.then(|| fixture.own_sending.to_non_ad_string());
                        proto
                    });
                    proto_
                });
                proto_
            };
            let incoming = if from_self {
                {
                    let mut proto = wa::Message::default();
                    proto.device_sent_message = waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::DeviceSentMessage::default();
                        proto.destination_jid = Some(fixture.group.to_string());
                        proto.message = waproto::protobuf::MessageField::some(revoke);
                        proto
                    });
                    proto
                }
            } else {
                revoke
            };
            let info = Arc::new(MessageInfo {
                id: "INBOUNDREVOKE".into(),
                source: MessageSource {
                    chat: fixture.group.clone(),
                    sender: if from_self {
                        fixture.own_sending.clone()
                    } else {
                        fixture.member.clone()
                    },
                    is_from_me: from_self,
                    is_group: true,
                    ..Default::default()
                },
                edit: if admin {
                    EditAttribute::AdminRevoke
                } else {
                    EditAttribute::SenderRevoke
                },
                ..Default::default()
            });
            fixture
                .client
                .handle_decrypted_plaintext(
                    "msg",
                    wacore::messages::MessageUtils::encode_and_pad(&incoming),
                    2,
                    0,
                    Default::default(),
                    &info,
                )
                .await
                .unwrap();
            *blocked_refresh = Some(true);
            drop(blocked_refresh);
            crate::test_utils::poll_until("the pending group repair to finish", || {
                fixture
                    .client
                    .pending_group_device_resync
                    .active_message_count()
                    == 0
            })
            .await;
            let mut copies = 0;
            for index in 0..fixture.transport.sent_count() {
                let stanza = fixture.stanza(index).await;
                if stanza.get().tag == "message"
                    && stanza.get().attrs().optional_string("id").as_deref() == Some(id)
                {
                    copies += 1;
                }
            }
            assert_eq!(
                copies,
                if should_cancel { 1 } else { 2 },
                "from_self={from_self}, admin={admin}, wrong_chat={wrong_chat}"
            );
        }
    }

    /// Deliver an ack carrying `phash` to whatever waiter claims `message_id`.
    fn deliver_dm_ack(client: &Arc<Client>, message_id: &str, phash: &str) -> bool {
        let node = NodeBuilder::new("ack")
            .attr("id", message_id)
            .attr("from", "s.whatsapp.net")
            .attr("phash", phash)
            .build();
        let marshaled =
            wacore_binary::marshal::marshal_ref(&node.as_node_ref()).expect("valid node");
        let owned = wacore_binary::OwnedNodeRef::new(
            wacore_binary::util::unpack(&marshaled)
                .expect("packed payload")
                .into_owned(),
        )
        .expect("valid node");
        client.handle_ack_response_arc(&Arc::new(owned))
    }

    /// True once a usync device query written at or after `from_index`
    /// names `peer` in the peer's resolved query namespace. A query that
    /// names only our own devices does not count. Frames decrypt in
    /// order, so every frame from zero is still read in order and only
    /// the acceptance window starts at `from_index`.
    async fn wait_for_peer_device_query(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        from_index: usize,
        peer: &Jid,
    ) -> bool {
        let expected = peer.to_non_ad();
        for index in 0..from_index.saturating_add(8) {
            let Ok(node) = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                crate::test_utils::decode_sent_iq(transport, index),
            )
            .await
            else {
                return false;
            };
            if index < from_index {
                continue;
            }
            let node = node.get();
            if node.tag != "iq"
                || !node
                    .get_attr("xmlns")
                    .is_some_and(|ns| ns.as_str() == "usync")
            {
                continue;
            }
            let Some(usync) = node.get_optional_child("usync") else {
                continue;
            };
            let Some(query) = usync.get_optional_child("query") else {
                continue;
            };
            if query.get_optional_child("devices").is_none() {
                continue;
            }
            let Some(list) = usync.get_optional_child("list") else {
                continue;
            };
            let users = list.children().unwrap_or_default();
            if users
                .iter()
                .filter(|user| user.tag == "user")
                .any(|user| user.attrs().optional_jid("jid") == Some(expected.clone()))
            {
                return true;
            }
        }
        false
    }

    /// The waiter is installed before the stanza reaches the socket (a fast ack
    /// can land while `send_node` is still returning), so a send that fails on
    /// the wire has to take it back out — under the id it registered. Removing
    /// under anything else leaks an entry that a later ack could resolve.
    #[tokio::test]
    async fn a_failed_send_takes_its_phash_waiter_back_out() {
        let client = crate::test_utils::create_test_client_with_name("phash_waiter_rollback").await;
        let (peer_pn, _peer_lid) = seed_dm_wire_namespace_state(&client).await;

        let message_id = "ID_ünïcødé_✅_ROLLBACK";
        let result = client
            .send_message_impl(
                peer_pn,
                &{
                    let mut proto = wa::Message::default();
                    proto.conversation = Some("hi".into());
                    proto
                },
                SendPipelineOptions {
                    request_id: Some(message_id),
                    ..Default::default()
                },
            )
            .await;
        assert!(result.is_err(), "no socket: the send must fail on the wire");
        assert_eq!(
            client.response_waiters_guard().len(),
            0,
            "a failed send must leave no waiter behind, under any key"
        );
    }

    /// A borrowed id belongs to another message: registering a waiter under it
    /// would overwrite the original send's waiter, and binding a secret under it
    /// would overwrite the original's secret.
    #[tokio::test]
    async fn a_borrowed_id_registers_no_waiter_and_binds_no_secret() {
        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        let (peer_pn, _peer_lid) = seed_dm_wire_namespace_state(&client).await;

        let message_id = "ID_BORROWED_1";
        client
            .send_message_impl(
                peer_pn.clone(),
                &{
                    let mut proto = wa::Message::default();
                    proto.conversation = Some("hi".into());
                    proto
                },
                SendPipelineOptions {
                    request_id: Some(message_id),
                    borrowed_message_id: true,
                    ..Default::default()
                },
            )
            .await
            .expect("connected test client should complete the send");

        assert_eq!(
            client.response_waiters_guard().len(),
            0,
            "a borrowed id must not claim the waiter slot"
        );
        assert!(
            client
                .msg_secret_buffer
                .lookup(
                    &peer_pn.to_non_ad_string(),
                    &client.pn().expect("own pn").to_non_ad_string(),
                    message_id,
                )
                .is_none(),
            "a borrowed id must not claim the secret slot"
        );
    }

    /// An empty id would name nothing: it must be refused at both entry points
    /// before any state is stamped with it.
    #[tokio::test]
    async fn an_empty_id_is_refused_at_both_entry_points() {
        let client = crate::test_utils::create_test_client_with_name("empty_send_id").await;
        let peer: Jid = "100000000000777@s.whatsapp.net".parse().unwrap();
        let msg = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("hi".into());
            proto
        };

        assert_eq!(
            crate::MessageId::new(""),
            Err(crate::MessageRefError::EmptyMessageId)
        );

        let internal = client
            .send_message_impl(
                peer,
                &msg,
                SendPipelineOptions {
                    request_id: Some(""),
                    ..Default::default()
                },
            )
            .await;
        let internal = internal.expect_err("internal send must reject an empty id");
        assert!(
            internal
                .to_string()
                .contains("message ID must not be empty"),
            "unexpected error: {internal}"
        );
    }

    /// The plaintext newsletter branch returns before the E2E pipeline, so it
    /// builds its own result; it must still hand back the id it stamped and the
    /// channel it addressed.
    #[tokio::test]
    async fn the_newsletter_branch_returns_the_id_and_target_it_stamped() {
        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        let channel: Jid = "123456789@newsletter".parse().unwrap();

        let message_id = "ID_ünïcødé_✅_NEWS";
        let waiter = client
            .wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", message_id));
        let result = client
            .send_message_with_options(
                channel.clone(),
                {
                    let mut proto = wa::Message::default();
                    proto.conversation = Some("hi".into());
                    proto
                },
                SendOptions::default().with_message_id(crate::MessageId::new(message_id).unwrap()),
            )
            .await
            .expect("newsletter send is plaintext and needs no session");

        assert_eq!(result.message_id, message_id);
        assert_eq!(result.to, channel);

        let node = waiter.await.expect("the stanza should be captured");
        assert_eq!(
            node.attrs().optional_string("id").as_deref(),
            Some(message_id),
            "the wire id must be the same one the result reports"
        );
    }
}

#[cfg(test)]
mod jid_into_convention {
    use super::*;

    /// Compile-time guard for the `impl Into<Jid>` convention: every core
    /// method must accept BOTH an owned `Jid` (move, zero copy) and a `&Jid`
    /// (one clone via `From<&Jid>`). Never executed; compilation is the test.
    #[allow(dead_code)]
    async fn both_call_styles_compile(client: &Client, jid: Jid) {
        let msg = wa::Message::default();
        let _ = client.send_message(&jid, msg.clone()).await;
        let _ = client
            .send_message_with_options(&jid, msg.clone(), SendOptions::default())
            .await;
        let _ = client.forward_message(&jid, &msg).await;
        let _ = client
            .edit_message_raw(&jid, "ID", wa::Message::default(), EditOptions::default())
            .await;
        let _ = client
            .revoke_message_raw(&jid, "ID", RevokeType::Sender)
            .await;
        let _ = client
            .pin_message_raw(&jid, wa::MessageKey::default(), PinDuration::default())
            .await;
        let _ = client
            .unpin_message_raw(&jid, wa::MessageKey::default())
            .await;
        let _ = client
            .send_reaction_raw(&jid, wa::MessageKey::default(), "x")
            .await;
        let _ = client
            .keep_message_raw(&jid, wa::MessageKey::default(), true)
            .await;
        // Owned style: moves, no clone. Each method consumes its own copy so
        // the whole core surface is pinned, not just send_message.
        let _ = client.send_message(jid.clone(), msg.clone()).await;
        let _ = client
            .send_message_with_options(jid.clone(), msg.clone(), SendOptions::default())
            .await;
        let _ = client.forward_message(jid.clone(), &msg).await;
        let _ = client
            .edit_message_raw(
                jid.clone(),
                "ID",
                wa::Message::default(),
                EditOptions::default(),
            )
            .await;
        let _ = client
            .revoke_message_raw(jid.clone(), "ID", RevokeType::Sender)
            .await;
        let _ = client
            .pin_message_raw(
                jid.clone(),
                wa::MessageKey::default(),
                PinDuration::default(),
            )
            .await;
        let _ = client
            .unpin_message_raw(jid.clone(), wa::MessageKey::default())
            .await;
        let _ = client
            .send_reaction_raw(jid.clone(), wa::MessageKey::default(), "x")
            .await;
        let _ = client
            .keep_message_raw(jid, wa::MessageKey::default(), true)
            .await;
    }
}

#[cfg(test)]
mod future_size_tests {
    #[cfg(target_pointer_width = "64")]
    #[tokio::test]
    async fn dm_send_branch_keeps_muse_payloads_out_of_the_future_frame() {
        use super::*;

        let client = crate::test_utils::create_test_client().await;
        let to = "5511999990000@s.whatsapp.net".parse().unwrap();
        let message = wa::Message::default();
        let future = client.send_dm_branch(DmBranchRequest {
            to: &to,
            message: &message,
            request_id: "layout",
            sent_at: SendInstant::from_runtime(&client.runtime),
            edit: None,
            extra_stanza_nodes: Vec::new(),
            is_status_addon: false,
            device_freshness: crate::cache::Freshness::CachePreferred,
            borrowed_message_id: false,
            creation_sender: None,
        });
        assert!(
            size_of_val(&future) <= 2304,
            "DM send branch future grew to {} B (budget 2304)",
            size_of_val(&future)
        );
    }

    /// The public send futures embed in every event-handler and spawned-task
    /// frame, so their size is a per-event heap cost. Keep them pointer-scale
    /// (measured 64-128 B; the bound leaves slack only for layout drift).
    /// Budget: rebaseline per [layout asserts](../../agent_docs/testing.md).
    #[tokio::test]
    async fn send_futures_stay_small() {
        let client = crate::test_utils::create_test_client().await;
        let jid: wacore_binary::jid::Jid = "5511999990000@s.whatsapp.net".parse().unwrap();
        let msg = waproto::whatsapp::Message::default();

        let f = client.send_message(jid.clone(), msg.clone());
        assert!(
            size_of_val(&f) <= 192,
            "send_message future grew to {} B (budget 192)",
            size_of_val(&f)
        );
        drop(f);
        let f = client.send_text(jid.clone(), "x");
        assert!(
            size_of_val(&f) <= 192,
            "send_text future grew to {} B (budget 192)",
            size_of_val(&f)
        );
        drop(f);
        let f = client.forward_message(jid.clone(), &msg);
        assert!(
            size_of_val(&f) <= 192,
            "forward_message future grew to {} B (budget 192)",
            size_of_val(&f)
        );
        drop(f);
        let f = client.send(super::SendRequest::new(&jid, msg));
        #[cfg(target_pointer_width = "64")]
        let budget = 128;
        #[cfg(not(target_pointer_width = "64"))]
        let budget = 192;
        assert!(
            size_of_val(&f) <= budget,
            "canonical send future grew to {} B (budget {budget})",
            size_of_val(&f)
        );
        drop(f);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod clock_budget_tests {
    use super::*;
    use crate::store::commands::DeviceCommand;
    use std::sync::Arc;
    use wacore::time::clock_reads;

    const OWN_PN: &str = "15551234001";
    const PEER_PN: &str = "5511900000001";
    const PEER_LID: &str = "100000000000079";

    /// Budget for one steady-state DM send, in clock reads. On wasm32 and
    /// embedded targets every read leaves the module, so this is a real cost of
    /// the send path and not just an instruction count.
    const SEND_WALL_READS: u64 = 1;
    const SEND_MONOTONIC_READS: u64 = 2;

    async fn seed_devices(client: &Arc<Client>, user: &str) {
        client
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user: user.into(),
                devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .expect("seed device list");
    }

    /// Registry, LID mapping and Signal sessions already seeded, so a send
    /// queries nothing over the wire.
    async fn cold_send_client() -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        Jid,
    ) {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(
                format!("{OWN_PN}@s.whatsapp.net").parse().expect("own pn"),
            )))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(
                "100000000000001@lid".parse().expect("own lid"),
            )))
            .await;

        let peer = Jid::pn(PEER_PN);
        seed_devices(&client, PEER_PN).await;
        seed_devices(&client, OWN_PN).await;
        seed_devices(&client, PEER_LID).await;
        client
            .add_lid_pn_mapping(
                PEER_LID,
                PEER_PN,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .expect("lid mapping");
        crate::test_utils::seed_peer_session(&client, &peer).await;
        crate::test_utils::seed_peer_session(
            &client,
            &format!("{PEER_LID}@lid").parse().expect("lid jid"),
        )
        .await;

        (client, transport, peer)
    }

    /// [`cold_send_client`] plus a first send, which drains the once-per-peer
    /// privacy-token issuance so the next send is steady state.
    async fn warm_send_client() -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        Jid,
    ) {
        let (client, transport, peer) = cold_send_client().await;
        client.send_text(peer.clone(), "warm").await.expect("warm");
        let issuance = crate::test_utils::decode_sent_iq(&transport, 1).await;
        let iq = issuance.get();
        assert_eq!(iq.tag, "iq");
        assert_eq!(
            iq.attrs().optional_string("xmlns").as_deref(),
            Some("privacy")
        );
        let id = iq.attrs().optional_string("id").unwrap();
        let reply = NodeBuilder::new("iq").attr("type", "result").build();
        crate::test_utils::answer_iq(&client, &id, &reply).await;

        let backend = client.persistence_manager.backend();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if backend
                    .get_tc_token(PEER_LID)
                    .await
                    .unwrap()
                    .is_some_and(|token| token.sender_timestamp.is_some())
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the warmup issuance records its sender timestamp");
        crate::test_utils::wait_for_outbound_tasks(&client).await;
        (client, transport, peer)
    }

    #[tokio::test(start_paused = true)]
    async fn dm_send_stays_within_its_clock_budget() {
        let (client, transport, peer) = warm_send_client().await;
        let frames_before = transport.sent_count();

        let base = clock_reads::snapshot();
        client.send_text(peer, "hello").await.expect("send");
        let reads = clock_reads::since(base);

        assert_eq!(
            transport.sent_count() - frames_before,
            1,
            "the budget only describes a send that writes exactly one frame"
        );
        assert!(
            reads.total() > 0,
            "a zero count means the flow did not run, not that it got free"
        );
        assert!(
            reads.wall <= SEND_WALL_READS,
            "wall-clock reads per DM send rose to {} (budget {SEND_WALL_READS})",
            reads.wall
        );
        assert!(
            reads.monotonic <= SEND_MONOTONIC_READS,
            "monotonic reads per DM send rose to {} (budget {SEND_MONOTONIC_READS})",
            reads.monotonic
        );

        let _ = client.shutdown().await;
    }

    /// One send, one instant: the message id, the biz node, the privacy-token
    /// decision and the outbound secret are stamped from a single read, so they
    /// cannot end up describing different seconds for the same message.
    #[tokio::test(start_paused = true)]
    async fn a_send_reads_the_clock_once() {
        let (client, _transport, peer) = warm_send_client().await;

        let base = clock_reads::snapshot();
        let sent = client.send_text(peer.clone(), "hello").await.expect("send");
        assert_eq!(
            clock_reads::since(base).wall,
            1,
            "every stamp on the send path must come from the same read"
        );

        // The outbound secret is one of the stamps, so its presence proves the
        // measured window really covered that write.
        client.msg_secret_buffer.wait_flushed().await;
        let stored = client
            .persistence_manager
            .backend()
            .get_msg_secret(
                &peer.to_non_ad_string(),
                &format!("{OWN_PN}@s.whatsapp.net"),
                sent.message_id.as_str(),
            )
            .await
            .expect("msg secret lookup");
        assert!(
            stored.is_some(),
            "the send persisted an outbound secret under the measured instant"
        );

        let _ = client.shutdown().await;
    }

    /// The wire timestamp is the one thing the budget must never buy: the
    /// privacy-token IQ a first send emits still carries the real second.
    #[tokio::test(start_paused = true)]
    async fn wire_timestamp_keeps_real_time() {
        let (client, transport, peer) = cold_send_client().await;

        let before = wacore::time::now_secs();
        client.send_text(peer, "hello").await.expect("send");
        crate::test_utils::poll_until("the privacy token to be issued", || {
            transport.sent_count() >= 2
        })
        .await;
        let after = wacore::time::now_secs();

        let mut seen = None;
        for index in 0..transport.sent_count() {
            let node = crate::test_utils::decode_sent_iq(&transport, index).await;
            let node = node.get();
            if node.attrs().optional_string("xmlns").as_deref() != Some("privacy") {
                continue;
            }
            let token = node
                .get_optional_child("tokens")
                .and_then(|t| t.get_optional_child("token"))
                .expect("the privacy IQ carries a <token>");
            seen = token
                .attrs()
                .optional_string("t")
                .and_then(|t| t.parse::<i64>().ok());
            break;
        }

        let stamped = seen.expect("a first send issues a privacy token");
        assert!(
            (before..=after).contains(&stamped),
            "wire timestamp {stamped} outside [{before}, {after}]"
        );

        let _ = client.shutdown().await;
    }
}
