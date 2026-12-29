//! Host capabilities for direct-call control. Signal and connection ownership remain with the host.
use wacore::types::byte_roles::DeviceIdentityBytes;

use std::sync::Arc;

use async_lock::Mutex as AsyncMutex;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use wacore::message_processing::EncType;
use wacore::runtime::{BoxFuture, Runtime};
use wacore::stanza::call::OfferDeviceKey;
use wacore::sync_marker::MaybeSendSync;
use wacore::voip_control::registry::CallRegistry;
use wacore_binary::{Jid, Node};

use crate::client::CallError;
use crate::handlers::call::pending_offers::StaleOfferClaims;

pub(super) mod announcements;

type AnswerTransitions = Mutex<HashMap<String, std::sync::Weak<AsyncMutex<()>>>>;

/// Encryption results retain the full rung device set even when some devices cannot be encrypted.
pub struct DirectCallKeys {
    pub device_keys: Vec<OfferDeviceKey>,
    pub ring_devices: Vec<Jid>,
    pub device_identity: Option<DeviceIdentityBytes>,
}

/// How thoroughly an offered identity is learned. A stale offline replay
/// never rings, so it stays cache-only; anything answerable needs the
/// durable mapping and its session migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityLearning {
    CacheOnly,
    Durable,
}

/// Whether the offer carried a caller username, which gates learning
/// behind the phone-number privacy props.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerUsername {
    Present,
    Absent,
}

/// The host owns its live ratchets, key-store transactions, connection and response correlation.
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
pub trait DirectCallHost: MaybeSendSync + 'static {
    fn call_state(&self) -> &DirectCallState;
    fn call_registry(&self) -> Arc<CallRegistry> {
        self.call_state().call_registry.clone()
    }
    async fn lock_answer_transition(&self, id: &str) -> async_lock::MutexGuardArc<()> {
        self.call_state().transition(id).lock_arc().await
    }
    fn runtime(&self) -> Arc<dyn Runtime>;
    fn own_lid(&self) -> Option<Jid>;
    fn own_pn(&self) -> Option<Jid>;
    async fn namespace_alias(&self, peer: &Jid) -> Option<Jid>;
    async fn learn_identity(
        &self,
        lid: &Jid,
        pn: &Jid,
        learning: IdentityLearning,
        username: CallerUsername,
    ) -> Result<(), CallError>;
    fn is_connected(&self) -> bool;
    fn generate_request_id(&self) -> String;
    async fn resolve_peer(&self, peer: &Jid) -> Result<Jid, CallError>;
    async fn prepare_keys(&self, peer: &Jid, plaintext: &[u8])
    -> Result<DirectCallKeys, CallError>;
    async fn decrypt(
        &self,
        peer: &Jid,
        enc_type: EncType,
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, CallError>;
    async fn read_token(
        &self,
        peer: &Jid,
    ) -> Result<Option<wacore::types::byte_roles::TcToken>, CallError>;
    async fn issue_token(&self, peer: &Jid);
    async fn send_node(&self, node: Node) -> Result<(), CallError>;
    /// Hosts with replaceable connections must capture their transport before the epoch check.
    async fn send_node_in_epoch(&self, node: Node, epoch: u64) -> Result<(), CallError> {
        self.call_state().ensure_epoch(epoch)?;
        self.send_node(node).await
    }
    /// Hosts that queue frames beyond the lifetime of the send future must move
    /// the reservation into the writer and release it after writing or discarding the frame.
    /// Capture the transport before checking `self.call_state().ensure_epoch(reservation.epoch())`.
    async fn send_group_leave(&self, node: Node, reservation: GroupLeave) -> Result<(), CallError> {
        let send = self.send_node_in_epoch(node, reservation.epoch());
        let result = if reservation.is_required() {
            send.await
        } else {
            wacore::runtime::timeout(
                &*self.runtime(),
                super::group_control::CALL_SERVICE_REQUEST_TIMEOUT,
                send,
            )
            .await
            .map_err(|_| CallError::ResponseTimeout)?
        };
        drop(reservation);
        result
    }
    /// Register synchronously, before `send_node`, and unregister when the returned future drops.
    fn watch_ack(&self, id: &str) -> Result<CallAckFuture, CallError>;
    /// The group-call capabilities of this host, when it has them. A host that returns `None`
    /// keeps 1:1 calls only: group stanzas are refused by ingress and group builders fail.
    fn as_group_host(&self) -> Option<&dyn GroupCallHost> {
        None
    }
}

/// How [`GroupCallHost::encrypt_for_devices`] treats a device that would need a pre-key message
/// carrying a `<device-identity>` this host cannot attach (a companion without an ADV account).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DeviceKeyPolicy {
    /// Leave such devices out, as a 1:1 or group offer does: they still ring and fetch the key
    /// another way. Fails only when no device is left.
    SkipUnverifiablePrekeys,
    /// Fail the whole request, as an epoch fan-out must: every connected device needs the key.
    RequireAll,
}

/// Group-call capabilities on top of [`DirectCallHost`]: device discovery and multi-device Signal
/// encryption. The typed ack a group update needs before its fan-out goes through
/// [`DirectCallHost::send_node`] like every other stanza.
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
pub trait GroupCallHost: DirectCallHost {
    /// The sender's identity role, which decides whether a pkmsg must carry `<device-identity>`.
    fn sender_identity_role(&self) -> wacore::send::SenderIdentityRole {
        wacore::send::SenderIdentityRole::Companion
    }
    /// This device's Signal registration id. An `<enc_rekey>` whose decrypt failed with
    /// [`CallError::SignalProtocol`] is answered with an `enc_rekey_retry` receipt carrying it;
    /// `None` (the default) answers such a failure with nothing, as for a malformed payload.
    fn registration_id(&self) -> Option<u32> {
        None
    }
    /// Every device of each user (usync), without hosted (Cloud API) companions.
    async fn user_devices(&self, users: &[Jid]) -> Result<Vec<Jid>, CallError>;
    /// The current members of a WhatsApp group, as user JIDs.
    async fn group_participants(&self, group: &Jid) -> Result<Vec<Jid>, CallError>;
    /// Current group membership for voice chat hashes and waves. Hosts that cache
    /// ordinary call routing should revalidate that snapshot here.
    async fn voice_chat_participants(&self, group: &Jid) -> Result<Vec<Jid>, CallError> {
        self.group_participants(group).await
    }
    /// Assert Signal sessions for `devices` ahead of
    /// [`encrypt_for_devices`](Self::encrypt_for_devices), so a caller can recheck its own state
    /// between the two before any ratchet advances. Idempotent; the default leaves assertion to `encrypt_for_devices`.
    async fn prepare_device_sessions(&self, devices: &[Jid]) -> Result<(), CallError> {
        let _ = devices;
        Ok(())
    }
    /// Assert Signal sessions and pairwise-encrypt `plaintext` for each device, committing ratchet
    /// state before returning. `ring_devices` in the result is the input set.
    async fn encrypt_for_devices(
        &self,
        devices: &[Jid],
        plaintext: &[u8],
        policy: DeviceKeyPolicy,
    ) -> Result<DirectCallKeys, CallError>;
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LeaveDelivery {
    Required,
    LocalOnlyOnCancel,
}

/// Exclusive ownership of the call ID until the group leave settles.
#[must_use]
pub struct GroupLeave {
    pub(super) registry: Arc<CallRegistry>,
    pub(super) id: String,
    pub(super) token: u64,
    pub(super) epoch: u64,
    pub(super) delivery: LeaveDelivery,
}

impl GroupLeave {
    /// Connection epoch that owns this leave, even if the host has since reconnected.
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Queue-backed hosts must retain required leaves after the caller stops waiting.
    pub fn is_required(&self) -> bool {
        self.delivery == LeaveDelivery::Required
    }
}

impl Drop for GroupLeave {
    fn drop(&mut self) {
        self.registry
            .settle_terminal_ringing_offer(&self.id, self.token);
    }
}

pub type CallAckFuture = BoxFuture<'static, Result<Node, CallError>>;

/// Session state shared by call builders and inbound signaling on one host.
pub struct DirectCallState {
    epoch: portable_atomic::AtomicU64,
    pub(crate) voice_chats: announcements::Announcements,
    pub(crate) call_registry: Arc<CallRegistry>,
    pub(crate) pending_outgoing_calls: Arc<Mutex<HashMap<String, super::facade::PendingOutgoing>>>,
    pub(crate) answer_transition_locks: OnceLock<Box<AnswerTransitions>>,
    /// Admission snapshots that can race a call-link join ACK before its call id is registered.
    /// Kept beside the registry so `wacore` never has to authorize a call it does not know.
    pub(crate) pending_call_link_joins: Arc<Mutex<super::call_link_pending::PendingCallLinkJoins>>,
    /// Serializes call-link joins until the ACK reveals which call id owns any admission state
    /// buffered during the request, so a bounded overflow stays tied to one join.
    pub(crate) pending_call_link_join_lane: AsyncMutex<()>,
    /// Stale-notice digests already surfaced on this host, allocated lazily on
    /// the first encrypted stale offer. Kept beside the registry because the
    /// stale branch registers no call to consume it.
    pub(crate) stale_offer_claims: Mutex<Option<Box<StaleOfferClaims>>>,
}

impl DirectCallState {
    pub fn new(registry: Arc<CallRegistry>) -> Self {
        Self {
            epoch: portable_atomic::AtomicU64::new(0),
            voice_chats: Default::default(),
            call_registry: registry,
            pending_outgoing_calls: Arc::new(Mutex::new(HashMap::new())),
            answer_transition_locks: OnceLock::new(),
            pending_call_link_joins: Arc::new(Mutex::new(Default::default())),
            pending_call_link_join_lane: AsyncMutex::new(()),
            stale_offer_claims: Mutex::new(None),
        }
    }

    /// Claim one stale-notice digest on this host. False only for a redelivery.
    /// Retained across reconnects, matching WA Web's module-level set.
    pub(crate) fn claim_stale_offer_notice(&self, key: u64) -> bool {
        let mut guard = self
            .stale_offer_claims
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get_or_insert_with(Box::default).claim(key)
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(portable_atomic::Ordering::Acquire)
    }

    pub fn ensure_epoch(&self, epoch: u64) -> Result<(), CallError> {
        if self.epoch() == epoch {
            Ok(())
        } else {
            Err(CallError::Connect(
                "connection changed during call setup".into(),
            ))
        }
    }

    pub fn registry(&self) -> &Arc<CallRegistry> {
        &self.call_registry
    }

    pub(crate) fn transition(&self, id: &str) -> Arc<AsyncMutex<()>> {
        // A lane can span an entire transport write. Only the same call may wait for it.
        let mut locks = self
            .answer_transition_locks
            .get_or_init(Box::default)
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(lock) = locks.get(id).and_then(std::sync::Weak::upgrade) {
            return lock;
        }
        locks.retain(|_, lock| lock.strong_count() != 0);
        let lock = Arc::new(AsyncMutex::new(()));
        locks.insert(id.to_owned(), Arc::downgrade(&lock));
        lock
    }
}

pub(crate) use super::direct_control::{announce_muted_locked, terminate_for_generation};

pub(crate) fn terminate_local_if_current(
    host: &dyn DirectCallHost,
    call_id: &str,
    generation: u64,
) {
    super::facade::terminate_direct_local(host, call_id, generation);
}

/// Audio endpoints for a host-driven call, mirroring the native builders' `audio`,
/// `audio_opus` and `encoded_audio` choices.
#[derive(Clone)]
pub enum DirectAudio {
    /// PCM I/O negotiated as MLow.
    Pcm {
        source: Arc<dyn wacore::voip_control::AudioSource>,
        sink: Arc<dyn wacore::voip_control::AudioSink>,
    },
    /// PCM I/O negotiated as standard Opus.
    PcmOpus {
        source: Arc<dyn wacore::voip_control::AudioSource>,
        sink: Arc<dyn wacore::voip_control::AudioSink>,
    },
    /// Complete codec payloads in `format`.
    Encoded {
        format: wacore::voip_control::MediaAudioFormat,
        source: Arc<dyn wacore::voip_control::EncodedAudioSource>,
        sink: Arc<dyn wacore::voip_control::EncodedAudioSink>,
    },
}

/// Encoded H.264 video endpoints for a host-driven call.
#[derive(Clone)]
pub struct DirectVideo {
    pub source: Arc<dyn super::VideoSource>,
    pub sink: Arc<dyn super::VideoSink>,
}

/// Place a direct call over the host's connection and Signal sessions. `video` makes it a
/// video-from-start offer; an audio call can still upgrade later through the handle.
pub async fn call(
    host: Arc<dyn DirectCallHost>,
    peer: &Jid,
    audio: DirectAudio,
    video: Option<DirectVideo>,
) -> Result<super::CallHandle, CallError> {
    if !host.is_connected() {
        return Err(CallError::Connect("host is disconnected".into()));
    }
    super::facade::call_direct(host, peer, audio, video).await
}

/// Accept a retained offer: a direct one, or a group invitation (which needs
/// [`DirectCallHost::as_group_host`] only for later rekeys). `video` answers a video offer with
/// video; supplying it for an audio-only offer fails with [`CallError::VideoNotOffered`].
///
/// `local_only_on_cancel` has the meaning of
/// [`AcceptCall::local_only_on_cancel`](super::AcceptCall::local_only_on_cancel).
pub async fn accept(
    host: Arc<dyn DirectCallHost>,
    incoming: &wacore::types::call::IncomingCall,
    audio: DirectAudio,
    video: Option<DirectVideo>,
    local_only_on_cancel: bool,
) -> Result<super::CallHandle, CallError> {
    if !host.is_connected() {
        return Err(CallError::Connect("host is disconnected".into()));
    }
    super::facade::accept_direct(host, incoming, audio, video, local_only_on_cancel).await
}

/// Place an ad-hoc group call to `targets` (two or more remote users), or, with `group_jid`, a
/// call bound to that WhatsApp group (one or more). Needs [`DirectCallHost::as_group_host`].
pub async fn group_call(
    host: Arc<dyn DirectCallHost>,
    targets: &[Jid],
    group_jid: Option<Jid>,
    audio: DirectAudio,
    video: Option<DirectVideo>,
) -> Result<super::CallHandle, CallError> {
    if !host.is_connected() {
        return Err(CallError::Connect("host is disconnected".into()));
    }
    super::facade::call_group_direct(host, targets, group_jid, audio, video).await
}

/// Ring every current member of a WhatsApp group, as `Voip::group_call_by_id` does natively.
pub async fn group_call_by_id(
    host: Arc<dyn DirectCallHost>,
    group_jid: &Jid,
    audio: DirectAudio,
    video: Option<DirectVideo>,
) -> Result<super::CallHandle, CallError> {
    if !host.is_connected() {
        return Err(CallError::Connect("host is disconnected".into()));
    }
    super::facade::call_group_by_id_direct(host, group_jid, audio, video).await
}

/// Start a lightweight, audio-only voice chat in `group_jid`. The whole-group format is experimental.
///
/// When `targets` is `None`, computes `phashV1` over the group's members instead of listing their devices.
/// When `targets` is `Some(list)`, sends a group-bound lightweight offer targeting those users.
pub async fn voice_chat(
    host: Arc<dyn DirectCallHost>,
    group_jid: &Jid,
    targets: Option<&[Jid]>,
    audio: DirectAudio,
) -> Result<super::CallHandle, CallError> {
    if !host.is_connected() {
        return Err(CallError::Connect("host is disconnected".into()));
    }
    super::facade::call_voice_chat_direct(host, group_jid, targets, audio).await
}

/// Experimental lobby query. The client exposes the action but delegates encoding to its native stack.
pub async fn query_lobby(
    host: &dyn DirectCallHost,
    call_id: &str,
    call_creator: &Jid,
) -> Result<Option<wacore::types::group_call::GroupCallUpdate>, CallError> {
    if !host.is_connected() {
        return Err(CallError::Connect("host is disconnected".into()));
    }
    wacore::runtime::timeout(
        &*host.runtime(),
        super::group_control::CALL_SERVICE_REQUEST_TIMEOUT,
        super::facade::send_lobby_request(host, call_id, call_creator, None),
    )
    .await
    .map_err(|_| CallError::ResponseTimeout)?
}

/// Experimental join without a ringing invitation. The lobby exchange needs a client fixture.
pub async fn join_voice_chat(
    host: Arc<dyn DirectCallHost>,
    call_id: &str,
    call_creator: &Jid,
    group: Option<&Jid>,
    audio: DirectAudio,
) -> Result<super::CallHandle, CallError> {
    if !host.is_connected() {
        return Err(CallError::Connect("host is disconnected".into()));
    }
    super::facade::join_voice_chat_direct(host, call_id, call_creator, group, audio).await
}

/// Start a direct PCM call using the host's existing connection and Signal sessions.
pub async fn call_pcm(
    host: Arc<dyn DirectCallHost>,
    peer: &Jid,
    source: Arc<dyn wacore::voip_control::AudioSource>,
    sink: Arc<dyn wacore::voip_control::AudioSink>,
) -> Result<super::CallHandle, CallError> {
    call(host, peer, DirectAudio::Pcm { source, sink }, None).await
}

/// Accept a retained direct offer. Media I/O stays on the same bounded backend.
pub async fn accept_pcm(
    host: Arc<dyn DirectCallHost>,
    incoming: &wacore::types::call::IncomingCall,
    source: Arc<dyn wacore::voip_control::AudioSource>,
    sink: Arc<dyn wacore::voip_control::AudioSink>,
) -> Result<super::CallHandle, CallError> {
    accept(
        host,
        incoming,
        DirectAudio::Pcm { source, sink },
        None,
        false,
    )
    .await
}

/// Synchronous local cleanup; disconnect never sends stale signaling on another connection.
pub fn disconnect(host: &dyn DirectCallHost) {
    {
        // Under the call-link staging lock, so staging that checked the old epoch finishes first.
        let _staging = host
            .call_state()
            .pending_call_link_joins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        host.call_state()
            .epoch
            .fetch_add(1, portable_atomic::Ordering::AcqRel);
    }
    host.call_state().voice_chats.clear();
    host.call_state().call_registry.abort_all();
    super::facade::drain_direct_pending(host);
}

pub use super::call_ingress::{CallNotice, Ingested};
pub use super::direct_ingress::ingest_direct_call as ingest;
pub use super::direct_ingress::{AckOwnership, ingest_call};

/// Send termination through the same generation-fenced path as native call control.
pub async fn terminate(
    host: &dyn DirectCallHost,
    call_id: &str,
    peer: &Jid,
    creator: &Jid,
) -> Result<(), CallError> {
    super::direct_control::terminate(host, call_id, peer, creator).await
}

/// Decline a retained incoming offer (direct or group), as `Voip::reject` does natively.
pub async fn reject(
    host: &dyn DirectCallHost,
    incoming: &wacore::types::call::IncomingCall,
) -> Result<(), CallError> {
    if incoming.is_voice_chat_announcement() {
        return Err(CallError::NotAnOffer);
    }
    super::direct_control::reject(
        host,
        incoming.action.call_id(),
        &incoming.from,
        incoming.action.call_creator(),
        incoming.ringing_generation(),
        incoming.group.is_none(),
    )
    .await
}

/// End a still-ringing, retained 1:1 offer with `<terminate reason="timeout">`.
/// The host owns the deadline and decides when to time out; this does not schedule
/// a timer, and no expiry time is guaranteed. This is not a decline, and it only
/// applies while the offer is still pending: if the offer was already answered
/// or superseded, it fails without sending.
pub async fn timeout(
    host: &dyn DirectCallHost,
    incoming: &wacore::types::call::IncomingCall,
) -> Result<(), CallError> {
    super::direct_control::timeout(host, incoming).await
}

/// Decline by signaling identifiers alone, as `Voip::reject_call` does natively.
pub async fn reject_call(
    host: &dyn DirectCallHost,
    call_id: &str,
    peer: &Jid,
    call_creator: &Jid,
) -> Result<(), CallError> {
    super::direct_control::reject(host, call_id, peer, call_creator, None, false).await
}

/// Send the eager `<preaccept>` for a retained active group invitation.
pub async fn preaccept_group_invite(
    host: &dyn DirectCallHost,
    incoming: &wacore::types::call::IncomingCall,
) -> Result<(), CallError> {
    super::direct_control::answer_group_invite(host, incoming, false).await
}

/// Send the early call-scoped `<accept>` for a retained active group invitation; a later
/// [`accept`] attaches media to the same generation.
pub async fn accept_group_invite(
    host: &dyn DirectCallHost,
    incoming: &wacore::types::call::IncomingCall,
) -> Result<(), CallError> {
    super::direct_control::answer_group_invite(host, incoming, true).await
}

/// Join a call link and attach group media once admitted, as `Voip::call_link` does natively.
/// Waiting-room heartbeats run on the host's runtime until admission or teardown.
pub async fn call_link(
    host: Arc<dyn DirectCallHost>,
    token_or_url: &str,
    media: wacore::types::group_call::CallLinkMedia,
    audio: DirectAudio,
    video: Option<DirectVideo>,
) -> Result<super::CallHandle, CallError> {
    if !host.is_connected() {
        return Err(CallError::Connect("host is disconnected".into()));
    }
    // Waiting-room admission arrives as a group update, which ingress refuses on a host without
    // group support; such a join would wait in the room forever.
    if host.as_group_host().is_none() {
        return Err(CallError::Media(
            "call links need a host implementing GroupCallHost",
        ));
    }
    super::facade::call_link_direct(host, token_or_url, media, audio, video).await
}

/// Create a reusable call link.
pub async fn create_call_link(
    host: &dyn DirectCallHost,
    media: wacore::types::group_call::CallLinkMedia,
) -> Result<wacore::types::group_call::CallLink, CallError> {
    super::call_link::create(host, media).await
}

/// Inspect a call link without joining it.
pub async fn preview_call_link(
    host: &dyn DirectCallHost,
    token_or_url: &str,
    media: wacore::types::group_call::CallLinkMedia,
) -> Result<wacore::types::group_call::CallLinkPreview, CallError> {
    super::call_link::preview(host, token_or_url, media).await
}

/// Call for every `<ack>`/`<iq>` response the host correlates to a [`DirectCallHost::watch_ack`]
/// waiter, before resolving that waiter.
///
/// A call-link join's ACK names the call id that admission controls arriving next belong to.
/// Binding it before the join task wakes keeps controls for unrelated unknown calls from using up
/// the join's bounded buffer in between. A host that skips this still works: the join binds when
/// its waiter resolves, just with that window open.
pub fn observe_response(host: &dyn DirectCallHost, node: &wacore_binary::NodeRef<'_>) {
    host.call_state().bind_pending_call_link_join_ack(node);
}
