//! Per-call registry: tracks active [`CallSession`]s and their media-task abort handles so a
//! connection teardown can stop every in-flight call. [`CallRegistry::abort_all`] is the teardown
//! primitive, but it is NOT yet wired into the client's connection cleanup; the integrator owns a
//! `CallRegistry` and must call `abort_all` from their own disconnect/reconnect path.
//!
//! The abort handle is [`crate::runtime::AbortHandle`] (runtime-agnostic), so the same registry
//! drives the Tokio driver task, a wasm `spawn_local` task, or any other runtime without coupling
//! the portable core to a specific executor.

use std::collections::{HashMap, VecDeque};
use std::mem::{size_of, size_of_val};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_lock::Mutex as AsyncMutex;
use portable_atomic::{AtomicBool, AtomicU64};

use crate::runtime::AbortHandle;
use crate::types::call::{CallAction, IncomingCall, VideoState};
use crate::types::group_call::{
    GroupCallDevice, GroupCallParticipant, GroupCallUpdate, ScreenShare, WaitingRoom,
};
use crate::voip_control::CallEvent;
use crate::voip_control::control::{GroupControl, VideoControl};
// Only `set_video_channels` names the sender, and it is test-only: an unconditional import
// warns (and fails `-D warnings`) in every build without `test`/`test-util`.
#[cfg(any(test, feature = "test-util"))]
use crate::voip_control::control::VideoControlSender;
use crate::voip_control::group::{GroupCallState, GroupStateApply, group_device_is_local};
use crate::voip_control::resident_session::{NoMediaBackend, video_control_to_command};
use crate::voip_control::{CallPhase, CallSession, VideoTeardownHook};
use crate::voip_control::{MediaCommand, MediaSessionKey, VoipMediaBackend, VoipMediaSession};
use wacore_binary::Jid;

const MAX_PENDING_INITIAL_GROUP_CONTROLS: usize = 64;
/// Bootstrap controls only bridge the short offer-registration race. One MiB leaves ample room for
/// a legitimate full roster plus rekey while bounding unauthenticated call-id retention.
const MAX_PENDING_INITIAL_GROUP_CONTROL_BYTES: usize = 1024 * 1024;
/// Match the call-service offer ACK horizon so abandoned prospective identities cannot reserve the
/// global buffer indefinitely, while controls from an in-flight offer still survive reordering.
pub const PENDING_INITIAL_GROUP_CONTROL_TTL: Duration = Duration::from_secs(10);
const MAX_CALL_EVENT_QUEUE_BYTES: usize = 1024 * 1024;
#[cfg(test)]
pub(crate) use crate::voip_control::control::MAX_GROUP_CONTROL_QUEUE_BYTES;
pub(crate) use crate::voip_control::control::{
    DEFAULT_CALL_EVENT_QUEUE_CAPACITY, GroupControlQueue,
};

/// Peer devices whose `<capability>` statement one call retains. A peer answers from one device;
/// this is headroom for its siblings preaccepting first, and a bound on what an unsolicited stream
/// of `<preaccept>`s can make this call allocate.
const PEER_CAPABILITY_DEVICE_CAP: usize = 8;
const MAX_RINGING_GROUP_CALLS: usize = 64;
const MAX_RINGING_CALLS: usize = 256;
const MAX_RINGING_CALL_ID_BYTES: usize = 64 * 1024;
const MAX_RINGING_GROUP_CALL_BYTES: usize = 1024 * 1024;

/// Identifies one peer video-upgrade request within one call generation.
///
/// This is the neutral [`MediaVideoUpgradeToken`](crate::voip_control::MediaVideoUpgradeToken) under
/// its historical name: one type, so the token the signaling handler mints and the token the public
/// event carries cannot drift.
pub use crate::voip_control::MediaVideoUpgradeToken as VideoUpgradeToken;

/// Result of applying a committed peer video-state transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PeerVideoTransition {
    Ignored,
    UpgradeRequested(VideoUpgradeToken),
    Applied {
        enable_plane: bool,
        teardown_local: bool,
        answer_upgrade: bool,
    },
}

#[derive(Debug, Clone, Copy)]
struct VideoNegotiation {
    self_state: VideoState,
    peer_state: VideoState,
    peer_request_epoch: u64,
    pending_peer_request: Option<u64>,
    self_request_epoch: u64,
    pending_self_request: Option<u64>,
}

impl VideoNegotiation {
    fn new(is_video: bool) -> Self {
        let state = if is_video {
            VideoState::Enabled
        } else {
            VideoState::Disabled
        };
        Self {
            self_state: state,
            peer_state: state,
            peer_request_epoch: 0,
            pending_peer_request: None,
            self_request_epoch: 0,
            pending_self_request: None,
        }
    }

    fn is_video(self) -> bool {
        !self.self_state.is_inactive_for_call_mode() || !self.peer_state.is_inactive_for_call_mode()
    }

    fn next_peer_request(&mut self, generation: u64) -> VideoUpgradeToken {
        self.peer_request_epoch = self.peer_request_epoch.wrapping_add(1).max(1);
        self.pending_peer_request = Some(self.peer_request_epoch);
        VideoUpgradeToken {
            generation,
            epoch: self.peer_request_epoch,
        }
    }

    fn next_self_request(&mut self) -> u64 {
        self.self_request_epoch = self.self_request_epoch.wrapping_add(1).max(1);
        self.pending_self_request = Some(self.self_request_epoch);
        self.self_request_epoch
    }
}

/// Runs its closure when dropped. Stored on a [`CallEntry`] to wake the call's `wait_ended()` waiter
/// whenever the entry is removed (terminal stanza, disconnect, supersession) -- including in the
/// window after registration but before a media task exists to carry the notify on its own teardown.
/// Every entry-drop is a terminal event for that generation, and the wake (a sticky flag) is
/// idempotent with the media task's own drop-guard, so firing it on every removal is safe.
struct EndedNotify(Option<Box<dyn FnOnce() + Send>>);

impl Drop for EndedNotify {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

struct CallEntry {
    session: CallSession,
    direct_media_connected: bool,
    /// The media plane, behind the neutral seam. It owns the driver command mailboxes (recv-rekey,
    /// video-control, group-control) and the epoch retained before media attaches; the registry
    /// reaches media only through [`VoipMediaSession`]. Present from registration, before the
    /// engine exists, because commands can arrive during setup.
    media: Option<Arc<dyn VoipMediaSession>>,
    /// Why this call's media is ending, recorded by the terminal path so the entry's `Drop` can
    /// hand it to [`VoipMediaSession::close`]. `Local` (a hangup or terminate) by default.
    close_reason: crate::voip_control::MediaCloseReason,
    /// Keeps a pending call-link admission alive. Cleared on admission and aborted with the entry.
    waiting_room_task: Option<AbortHandle>,
    /// Monotonic token distinguishing this registration from a later same-call-id replacement, so a
    /// finishing task only reaps its OWN entry (the ABA hazard).
    generation: u64,
    /// WARP authentication-tag width baked into the attached media pipelines. A relay refresh
    /// cannot change this packet boundary without rebuilding every sender and receiver atomically.
    group_warp_mi_tag_len: Option<usize>,
    /// Fully release the local video endpoints. Stored here so refusal and terminal paths share the
    /// same teardown without keeping codec resources alive through lingering handles.
    video_teardown: Option<VideoTeardownHook>,
    /// Prevents concurrent video transitions from overtaking each other while an ack is in flight.
    event_publication_reserved: Arc<AtomicBool>,
    /// Mirrors WA's stream mutex for user actions, peer signaling, and timeout callbacks.
    video_transition_lock: Arc<AsyncMutex<()>>,
    /// Serializes direct answers, participant controls and waiting-room state through their ACK.
    group_transition_lock: Arc<AsyncMutex<()>>,
    /// Wakes a pending call-link media builder on admission, replacement, or terminal teardown.
    group_update_event: Arc<event_listener::Event>,
    video: VideoNegotiation,
    /// The rotation this side announces, as `<video device_orientation>`, in
    /// `0..=3`.
    ///
    /// Ours, not the peer's: theirs arrives on their `<video>` and travels the
    /// other way, into `Engine::set_peer_video_orientation`, where it stamps the
    /// frames they send. The two are independent facts about two devices.
    ///
    /// Beside the negotiation rather than inside it, because a camera does not
    /// un-rotate when a negotiation restarts: six paths rebuild
    /// `VideoNegotiation` (a group downgrade, a re-offer, glare), and a rotation
    /// has to survive all of them or the next `<video>` announces a camera that
    /// is not the one pointing at the user.
    self_video_orientation: u8,
    /// The last rotation a peer announced on an `<offer>` or `<accept>`'s
    /// `<video>` child, with the JID that announced it, replayed onto every
    /// media plane that attaches.
    ///
    /// A video-from-start peer announces its camera rotation once, in that
    /// stanza, and sends no `<video>` of its own until the camera actually
    /// turns. The control channel is attached with the drive loop, long after
    /// the offer is parsed, so a rotation sent through it then goes nowhere --
    /// which left every frame of a call from a sideways camera stamped upright.
    /// [`CallRegistry::set_video_channels`] applies this the moment there is
    /// somewhere to apply it to -- and keeps it afterwards, because that call
    /// can attach a replacement plane, which would otherwise start upright
    /// again until the peer next turned its camera.
    ///
    /// The JID rides along because a group call routes rotation per
    /// participant; see [`CallEntry::peer_orientation_control`].
    ///
    /// A list rather than one value, because a group call has one announcer per
    /// participant and several `<accept>`s can land in the window between
    /// registration and the media plane attaching -- a single slot would keep
    /// only the last of them.
    peer_video_orientations: Vec<PeerOrientation>,
    /// Announcement order for the list above; see `PeerOrientation::announced_at`.
    peer_orientation_seq: u64,
    /// Explicit group identity exists before the first authoritative roster arrives.
    is_group_call: bool,
    /// This generation originated from a reusable call-link join and may accept waiting-room state.
    is_call_link: bool,
    group: Option<GroupCallState>,
    /// Active 1:1 devices retained so an established call can become an ad-hoc group call.
    group_invite_self_device: Option<GroupCallDevice>,
    group_invite_peer_device: Option<GroupCallDevice>,
    /// Once an `<accept>` selects a device, delayed sibling preaccepts cannot replace it.
    group_invite_peer_selected: bool,
    /// What each peer device stated about `use_mlow_codec_v1` in a `<preaccept>`, kept so a later
    /// `<accept>` from the same device that omits the `<capability>` child is still read against
    /// what that device said. A video `<accept>` omits it by construction, and reading that as
    /// "the peer said nothing" leaves MLow on against a peer outside the rollout, which is the
    /// silence of issue #1105 arriving through the other door. Bounded: a peer with more devices
    /// than this is not answering from all of them, and an unbounded list is a free allocation for
    /// anyone who can send a `<preaccept>`.
    peer_announced_capability: Vec<(Jid, crate::stanza::call::CapabilityBit)>,
    /// Wakes this call's `wait_ended()` waiter on removal, even before a media task exists. Fires from
    /// `EndedNotify`'s Drop whenever the entry leaves the map.
    on_terminal: Option<EndedNotify>,
    /// Incoming group-offer deliveries (the first and any redelivery) still deciding whether to
    /// present this ringing generation. See [`CallRegistry::admit_ringing_group_offer`].
    offer_attempts: u32,
    /// An incoming group offer created this generation and no delivery has handed it to the app
    /// yet. Only such a generation is released when its last delivery gives up.
    offer_unpresented: bool,
    /// Deliveries replaying controls buffered ahead of this generation; no delivery presents the
    /// offer while one is pending, so a replay that ends the call cannot follow a ringing offer.
    offer_replays_pending: u32,
}

/// One delivery's admission to a ringing group generation; see
/// [`CallRegistry::admit_ringing_group_offer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupOfferAdmission {
    /// The ringing generation the delivery joined or created.
    pub generation: u64,
    /// Another delivery of this generation was still in flight. That delivery owns the offer's
    /// host-side bookkeeping, which this one must not replace.
    pub joined_in_flight: bool,
}

/// Record `peer`'s rotation, replacing whatever it announced before.
///
/// Linear because the list holds one entry per participant that has announced a
/// rotation, which is a handful even in a large group call, and a map's fixed
/// cost would be paid by every 1:1 call for a single entry.
/// A rotation a peer announced, and who announced it.
#[derive(Clone)]
struct PeerOrientation {
    announcer: Jid,
    orientation: u8,
    /// When this rotation was announced, in this entry's own order.
    ///
    /// Two spellings of one participant can both be held while the roster can
    /// name neither, and the roster that finally names them merges the two into
    /// one slot. Position cannot decide which value wins there: an update lands
    /// in place, so the older entry can be the one that moved last.
    announced_at: u64,
    /// Whether a roster has ever named this announcer.
    ///
    /// It is what separates the two reasons a roster cannot name one now. An
    /// announcement can arrive before the roster carrying its sender -- an
    /// `<accept>` beating its own admission -- and must survive whatever
    /// unrelated snapshots land in between. One that *was* named and no longer
    /// is belongs to a participant who left, and must not.
    named_by_roster: bool,
}

fn upsert_peer_orientation(orientations: &mut Vec<PeerOrientation>, announced: PeerOrientation) {
    match orientations
        .iter_mut()
        .find(|entry| entry.announcer == announced.announcer)
    {
        Some(entry) => {
            entry.named_by_roster |= announced.named_by_roster;
            // Whichever of the two was announced last is the peer's camera now.
            if announced.announced_at >= entry.announced_at {
                entry.orientation = announced.orientation;
                entry.announced_at = announced.announced_at;
            }
        }
        None => orientations.push(announced),
    }
}

impl CallEntry {
    /// Test-only: the concrete resident session behind the seam, for tests that drive its concrete
    /// wiring. Production never downcasts.
    #[cfg(any(test, feature = "test-util"))]
    fn resident_test(
        &self,
    ) -> Option<&crate::voip_control::resident_session::ResidentMediaSession> {
        self.media
            .as_ref()
            .and_then(|media| media.as_any())
            .and_then(|any| {
                any.downcast_ref::<crate::voip_control::resident_session::ResidentMediaSession>()
            })
    }

    /// Install a replacement session, carrying over the facts an entry holds
    /// outside it. A re-offer, a glare resolution and a group promotion all
    /// rebuild the session, and the peer's rotation is stated on the offer and
    /// drained when the plane attaches -- so a bare assignment would replace an
    /// announced rotation with whatever the new session happens to know, which
    /// for every path but the group promotion is nothing.
    fn adopt_session(&mut self, session: CallSession) {
        if let Some((peer, orientation)) = session.peer_video_orientation.clone() {
            self.retain_peer_orientation(peer, orientation);
        }
        self.session = session;
    }

    /// File one announced rotation, under the roster's name for its announcer
    /// whenever this entry can already resolve one.
    ///
    /// The name decides more than where the rotation lands: an entry the roster
    /// has never named is held through reconciliation as a sender not admitted
    /// yet, so filing a roster-known participant as unnamed would make its later
    /// departure indistinguishable from that, and its rotation would outlive it.
    fn retain_peer_orientation(&mut self, announcer: Jid, orientation: u8) {
        let (announcer, named_by_roster) = match self.roster_name_for(&announcer) {
            Some(known) => (known, true),
            None => (announcer, false),
        };
        self.peer_orientation_seq = self.peer_orientation_seq.saturating_add(1);
        upsert_peer_orientation(
            &mut self.peer_video_orientations,
            PeerOrientation {
                announcer,
                orientation,
                named_by_roster,
                announced_at: self.peer_orientation_seq,
            },
        );
    }

    /// The control that carries `peer`'s rotation to the media plane.
    ///
    /// A 1:1 call has one inbound video stream, so its rotation is the plane's.
    /// A group call has one per participant and stamps each frame from a map
    /// keyed by the sender's JID, so the same value sent as the plane-wide
    /// `SetOrientation` would land in a slot the group path never reads.
    fn peer_orientation_control(&self, peer: &Jid, orientation: u8) -> VideoControl {
        if self.is_group_call {
            VideoControl::SetParticipantOrientation {
                // Resolved against the roster the same way the mid-call `<video>`
                // path resolves it, because the engine's orientation map is keyed
                // by roster identities: a PN alias, or any other spelling of the
                // same device, would file the rotation where playout never looks.
                participant: self.canonical_group_announcer(peer),
                orientation,
            }
        } else {
            VideoControl::SetOrientation(orientation)
        }
    }

    /// The roster's name for `sender`: its device JID when the roster carries
    /// that device, otherwise the participant it belongs to. Falls back to what
    /// was announced when the roster does not know it yet -- an offer parsed
    /// before its group snapshot installs.
    fn canonical_group_announcer(&self, sender: &Jid) -> Jid {
        self.roster_name_for(sender)
            .unwrap_or_else(|| sender.clone())
    }

    /// The roster's name for `sender`, or `None` when it cannot name it yet --
    /// an announcement that arrived before the roster carrying its sender.
    fn roster_name_for(&self, sender: &Jid) -> Option<Jid> {
        if sender.device != 0 {
            if let Some(device) = CallRegistry::canonical_group_device_for_entry(self, sender) {
                return Some(device);
            }
            if let Some(device) = self.roster_name_for_pn_device(sender) {
                return Some(device);
            }
        }
        CallRegistry::canonical_group_participant_for_entry(self, sender)
    }

    /// The roster's name for a device-qualified PN alias, such as an `<accept>`
    /// routed as `number:3@s.whatsapp.net`. The roster spells its devices in
    /// LID, so no exact-device match can succeed; the participant carrying that
    /// phone number owns the device, and a device id is the same on both
    /// spellings of one account. Falls back to the participant when the roster
    /// does not carry that device -- still a name playout reads, unlike the
    /// alias itself.
    fn roster_name_for_pn_device(&self, sender: &Jid) -> Option<Jid> {
        let snapshot = self.group.as_ref().and_then(GroupCallState::snapshot)?;
        let sender_user = sender.to_non_ad();
        let participant = snapshot.participants.iter().find(|participant| {
            participant.is_connected()
                && participant
                    .pn
                    .as_ref()
                    .is_some_and(|pn| pn.to_non_ad() == sender_user)
        })?;
        // Only the device itself. The bare participant is what group playout
        // falls back to for every one of its devices, so filing an unadmitted
        // device there would turn one camera's rotation into all of them --
        // and, being a name the roster does know, it would never be moved onto
        // the right device once that device is admitted. The alias waits.
        participant
            .devices
            .iter()
            .find(|device| device.jid.device == sender.device)
            .map(|device| device.jid.clone())
    }

    fn group_mut(&mut self) -> &mut GroupCallState {
        self.is_group_call = true;
        let call_id = self.session.call_id.clone();
        let call_creator = self.session.call_creator.clone();
        self.group
            .get_or_insert_with(|| GroupCallState::new(call_id, call_creator))
    }

    fn heap_bytes(&self) -> usize {
        use crate::stats::HeapSize;

        let queued_bytes = self
            .media
            .as_ref()
            .map_or(0, |media| media.retained_bytes());
        self.session.heap_bytes()
            + self.group.as_ref().map_or(0, HeapSize::heap_bytes)
            + self
                .group_invite_self_device
                .as_ref()
                .map_or(0, HeapSize::heap_bytes)
            + self
                .group_invite_peer_device
                .as_ref()
                .map_or(0, HeapSize::heap_bytes)
            + self.peer_video_orientations.capacity() * size_of::<PeerOrientation>()
            + self
                .peer_video_orientations
                .iter()
                .map(|entry| entry.announcer.heap_bytes())
                .sum::<usize>()
            + self
                .peer_announced_capability
                .capacity()
                .saturating_mul(size_of::<(Jid, crate::stanza::call::CapabilityBit)>())
            + self
                .peer_announced_capability
                .iter()
                .map(|(device, _)| device.heap_bytes())
                .sum::<usize>()
            + size_of::<AsyncMutex<()>>() * 2
            + size_of::<event_listener::Event>()
            + queued_bytes
    }

    fn retained_bytes(&self, call_id: &str) -> usize {
        use crate::stats::HeapSize;

        size_of::<String>()
            .saturating_add(call_id.heap_bytes())
            .saturating_add(size_of::<CallEntry>())
            .saturating_add(self.heap_bytes())
    }
}

/// Make room for `event` without losing a keyframe request.
///
/// Displacing the queue's oldest entry is the right trade for the events that
/// come through here, with one exception: the engine latches its keyframe
/// requirement before publishing, so a request the consumer never sees is never
/// made again while every delta keeps being dropped. A displaced one goes back,
/// shedding the next entry instead -- the same shape as
/// `GroupControlQueue::force_send_preserving_epoch`, which the media session owns now.
///
/// `false` when the queue is closed, and when `event` did not survive the
/// request going back: a single-slot queue has no next entry to shed instead,
/// so the restore displaces the event just inserted. The request is the one
/// whose loss is permanent, so it is what stays, and the caller is told its own
/// event never reached the consumer rather than being left to assume it did.
/// Publish one event with the per-event byte budget, then force-send it.
///
/// A single event larger than `MAX_CALL_EVENT_QUEUE_BYTES / capacity` is refused rather than
/// displacing the whole bounded queue; everything else is force-sent, dropping the oldest entry
/// when full. This is the same policy the registry applied through its event queue, kept beside the
/// session that now owns the stream.
pub(crate) fn publish_call_event(tx: &async_channel::Sender<CallEvent>, event: CallEvent) -> bool {
    let payload_bytes = event.heap_bytes();
    let queue_capacity = tx
        .capacity()
        .unwrap_or(DEFAULT_CALL_EVENT_QUEUE_CAPACITY)
        .max(1);
    let max_event_bytes = MAX_CALL_EVENT_QUEUE_BYTES / queue_capacity;
    if size_of::<CallEvent>().saturating_add(payload_bytes) > max_event_bytes {
        return false;
    }
    force_send_call_event(tx, event)
}

pub(crate) fn force_send_call_event(
    tx: &async_channel::Sender<CallEvent>,
    event: CallEvent,
) -> bool {
    match tx.force_send(event) {
        Ok(Some(CallEvent::VideoKeyframeNeeded)) => {
            let _ = tx.force_send(CallEvent::VideoKeyframeNeeded);
            tx.capacity().is_none_or(|capacity| capacity > 1)
        }
        Ok(_) => true,
        Err(_) => false,
    }
}

/// Exclusive publication right for an actionable signaling event awaiting its typed ack.
pub struct CallEventPermit {
    media: Arc<dyn VoipMediaSession>,
    reserved: Arc<AtomicBool>,
    generation: u64,
}

impl CallEventPermit {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn send(&self, event: CallEvent) -> bool {
        // The latest committed state must remain observable even when its consumer is behind.
        self.media.publish(event)
    }
}

impl Drop for CallEventPermit {
    fn drop(&mut self) {
        self.reserved.store(false, Ordering::Release);
    }
}

impl Drop for CallEntry {
    fn drop(&mut self) {
        self.group_update_event.notify(usize::MAX);
        if let Some(teardown) = self.video_teardown.take() {
            teardown();
        }
        // Real close, through the neutral seam: every backend ends its own media here, including
        // aborting the drive task it owns. The reason is whatever the terminal path recorded,
        // `Local` (a hangup/terminate) by default.
        if let Some(media) = self.media.take() {
            let reason = std::mem::replace(
                &mut self.close_reason,
                crate::voip_control::MediaCloseReason::Local,
            );
            media.close(reason);
        }
    }
}

fn routed_call_sender(call: &IncomingCall) -> &Jid {
    call.participant.as_ref().unwrap_or(&call.from)
}

struct PendingInitialGroupControl {
    call: IncomingCall,
    expires_at: crate::time::Instant,
}

fn pending_initial_group_control_heap_bytes(call: &IncomingCall) -> usize {
    use crate::stats::HeapSize;

    let envelope = call.from.heap_bytes()
        + call.stanza_id.heap_bytes()
        + call.notify.as_ref().map_or(0, HeapSize::heap_bytes)
        + call.platform.as_ref().map_or(0, HeapSize::heap_bytes)
        + call.version.as_ref().map_or(0, HeapSize::heap_bytes)
        + call.participant.as_ref().map_or(0, HeapSize::heap_bytes)
        + call.recipient.as_ref().map_or(0, HeapSize::heap_bytes);
    envelope
        + match &call.action {
            CallAction::GroupUpdate { update } => {
                size_of::<GroupCallUpdate>() + update.heap_bytes()
            }
            CallAction::EncRekey { rekey } => {
                size_of_val(rekey.as_ref())
                    + rekey.call_id.heap_bytes()
                    + rekey.call_creator.heap_bytes()
                    + rekey.encryption_type.heap_bytes()
                    + rekey.ciphertext.heap_bytes()
            }
            _ => 0,
        }
}

fn pending_initial_group_control_retained_bytes(call: &IncomingCall) -> usize {
    size_of::<PendingInitialGroupControl>()
        .saturating_add(pending_initial_group_control_heap_bytes(call))
}

fn pending_initial_group_control_matches(
    call: &IncomingCall,
    call_id: &str,
    call_creator: &Jid,
) -> bool {
    call.action.call_id() == call_id
        && call.action.call_creator().to_non_ad() == call_creator.to_non_ad()
}

/// Lifecycle state of one retained ringing slot. A terminal send in flight keeps
/// the same slot and quota as the ringing offer it consumed the token from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RingingOfferState {
    Ringing(u64),
    TerminalPending(u64),
}

/// Thread-safe map of active calls keyed by call-id.
pub struct CallRegistry {
    inner: Mutex<HashMap<String, CallEntry>>,
    next_gen: AtomicU64,
    /// The media backend every new call's session comes from. The registry never names a concrete
    /// implementation: it asks the injected backend to `reserve` one per registration, so a build
    /// that ships no engine (or a test that ships a fake) is substituted at construction.
    ///
    /// Settable at most once, from the client builder: calls can only be registered after a client
    /// exists, so the install always wins. Until then the in-process resident backend answers, which
    /// is what registry-only tests and `Default` get.
    backend: std::sync::OnceLock<Arc<dyn VoipMediaBackend>>,
    /// Creator-authenticated controls that overtook their initial group offer. A bounded value
    /// queue avoids retaining one task per fabricated call id while preserving the real offer race.
    pending_initial_group_controls: Mutex<VecDeque<PendingInitialGroupControl>>,
    /// Set while one task owns sweeping expired pre-offer `<enc_rekey>` controls, so a burst of
    /// buffered rekeys schedules a single sweeper rather than one task each.
    initial_rekey_sweep: AtomicBool,
    /// Wakes controls that arrived just before the corresponding offer registered its generation.
    registration_event: Arc<event_listener::Event>,
    /// Incoming offers we've rung but not yet answered, keyed by call-id. Mirrors WA Web's
    /// `_ringingCalls`: it is the ONLY signal that distinguishes a genuine missed call (a `<terminate>`
    /// for an offer still ringing) from a `<terminate>` for an answered or outgoing call. Active-call
    /// absence cannot tell them apart, since an answered call leaves the map on teardown too.
    ringing: Mutex<HashMap<String, RingingOfferState>>,
}

impl Default for CallRegistry {
    fn default() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            next_gen: AtomicU64::new(0),
            backend: std::sync::OnceLock::new(),
            pending_initial_group_controls: Mutex::new(VecDeque::new()),
            initial_rekey_sweep: AtomicBool::new(false),
            registration_event: Arc::new(event_listener::Event::new()),
            ringing: Mutex::new(HashMap::new()),
        }
    }
}

impl CallRegistry {
    /// A registry with the in-process resident backend.
    ///
    /// Kept so every existing construction site (registry unit tests, and any caller that only
    /// needs a registry) compiles unchanged; a client injects its own backend through
    /// [`with_backend`](Self::with_backend).
    pub fn new() -> Self {
        Self::default()
    }

    /// A registry whose calls get their media session from `backend`.
    ///
    /// This is the one place the choice of media implementation enters the control plane. The
    /// registry stores the trait object and asks it to `reserve`; it never names `ResidentMediaSession`
    /// or any other engine type.
    pub fn with_backend(backend: Arc<dyn VoipMediaBackend>) -> Self {
        let registry = Self::default();
        let _ = registry.backend.set(backend);
        registry
    }

    /// Install the media backend, at most once. Called during client assembly.
    ///
    /// Returns `false` if a backend was already installed, which is a programming error rather than
    /// a runtime condition: nothing installs twice.
    pub fn install_backend(&self, backend: Arc<dyn VoipMediaBackend>) -> bool {
        self.backend.set(backend).is_ok()
    }

    /// The media backend this registry reserves sessions from.
    #[must_use]
    pub fn backend(&self) -> Arc<dyn VoipMediaBackend> {
        self.backend
            .get_or_init(|| Arc::new(NoMediaBackend))
            .clone()
    }

    /// The active-call map, recovering the guard from a poisoned mutex instead of panicking.
    ///
    /// Poisoning would be permanent and process-wide: one panic under any of these guards would
    /// turn every later VoIP call into a panic, including [`abort_all`](Self::abort_all), the one
    /// operation a caller needs after a failure -- and it would not undo whatever the panic left
    /// behind. Recovery is sound because the damage an unwind can do is bounded to the one call it
    /// was already failing: the map has no cross-entry invariant, entries are only ever removed
    /// whole, and no individual field is ever left torn. A multi-field update can still stop
    /// partway -- `set_video_channels` writes three fields, and a superseded value panicking in
    /// `Drop` between them leaves that call's own update incomplete -- but every entry stays
    /// individually well-formed, and reachable, which poisoning would not have preserved.
    fn active_calls(&self) -> std::sync::MutexGuard<'_, HashMap<String, CallEntry>> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The ringing-offer set. Poison policy as in [`active_calls`](Self::active_calls).
    fn ringing_calls(&self) -> std::sync::MutexGuard<'_, HashMap<String, RingingOfferState>> {
        self.ringing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The pre-offer control buffer. Poison policy as in [`active_calls`](Self::active_calls).
    fn pending_controls(&self) -> std::sync::MutexGuard<'_, VecDeque<PendingInitialGroupControl>> {
        self.pending_initial_group_controls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Remove expired pre-offer controls. The expired `<enc_rekey>` controls are returned: an
    /// enc_rekey is answered with a receipt and never acked, so its sender is still owed one.
    fn expire_pending_controls(
        pending: &mut VecDeque<PendingInitialGroupControl>,
        now: crate::time::Instant,
        discarded: &mut Vec<IncomingCall>,
    ) {
        if pending.iter().all(|queued| queued.expires_at > now) {
            return;
        }
        let mut retained = VecDeque::with_capacity(pending.len());
        for queued in pending.drain(..) {
            if queued.expires_at > now {
                retained.push_back(queued);
            } else {
                Self::discard_pending_control(queued.call, discarded);
            }
        }
        *pending = retained;
    }

    fn discard_pending_control(call: IncomingCall, discarded: &mut Vec<IncomingCall>) {
        if matches!(call.action, CallAction::EncRekey { .. }) {
            discarded.push(call);
        }
    }

    /// Remove every expired pre-offer control and return the `<enc_rekey>` ones among them, so
    /// the caller can answer each with a receipt.
    pub fn take_expired_initial_rekeys_with_now(
        &self,
        now: impl FnOnce() -> crate::time::Instant,
    ) -> Vec<IncomingCall> {
        let mut discarded = Vec::new();
        Self::expire_pending_controls(&mut self.pending_controls(), now(), &mut discarded);
        discarded
    }

    /// Whether a pre-offer `<enc_rekey>` is still buffered.
    pub fn has_pending_initial_rekeys(&self) -> bool {
        self.pending_controls()
            .iter()
            .any(|queued| matches!(queued.call.action, CallAction::EncRekey { .. }))
    }

    /// Claim the single expired-rekey sweeper. `false` when another task already owns it.
    pub fn claim_initial_rekey_sweep(&self) -> bool {
        !self.initial_rekey_sweep.swap(true, Ordering::AcqRel)
    }

    /// Give up the expired-rekey sweeper claimed with [`Self::claim_initial_rekey_sweep`].
    pub fn release_initial_rekey_sweep(&self) {
        self.initial_rekey_sweep.store(false, Ordering::Release);
    }

    fn ringing_group_update_fits(
        ringing: &HashMap<String, RingingOfferState>,
        map: &HashMap<String, CallEntry>,
        call_id: &str,
        entry: &CallEntry,
        preview: &GroupCallState,
        preview_session: &CallSession,
    ) -> bool {
        use crate::stats::HeapSize;

        if !ringing.contains_key(call_id)
            || !entry.is_group_call
            || entry.session.phase() != CallPhase::Ringing
        {
            return true;
        }
        let current_state_bytes = entry
            .group
            .as_ref()
            .map_or(0, HeapSize::heap_bytes)
            .saturating_add(entry.session.heap_bytes());
        let preview_state_bytes = preview
            .heap_bytes()
            .saturating_add(preview_session.heap_bytes());
        let prospective_entry_bytes = entry
            .retained_bytes(call_id)
            .saturating_sub(current_state_bytes)
            .saturating_add(preview_state_bytes);
        let ringing_group_bytes = map
            .iter()
            .filter(|(candidate_call_id, candidate)| {
                ringing.contains_key(*candidate_call_id)
                    && candidate.is_group_call
                    && candidate.session.phase() == CallPhase::Ringing
            })
            .fold(0usize, |bytes, (candidate_call_id, candidate)| {
                bytes.saturating_add(candidate.retained_bytes(candidate_call_id))
            });
        ringing_group_bytes
            .saturating_sub(entry.retained_bytes(call_id))
            .saturating_add(prospective_entry_bytes)
            <= MAX_RINGING_GROUP_CALL_BYTES
    }

    /// Snapshot active registry retention without cloning call state or exposing identifiers.
    pub fn memory_stats(&self) -> crate::stats::CollectionStats {
        self.memory_stats_with_now(crate::time::Instant::now)
    }

    pub fn memory_stats_with_now(
        &self,
        _now: impl FnOnce() -> crate::time::Instant,
    ) -> crate::stats::CollectionStats {
        use crate::stats::HeapSize;

        let (active_entries, active_bytes) = {
            let map = self.active_calls();
            let bytes = map
                .iter()
                .map(|(call_id, entry)| entry.retained_bytes(call_id))
                .sum::<usize>();
            (map.len(), bytes)
        };
        // Expired controls are counted, not dropped: they stay retained until a buffer, drain or
        // sweep removes them, and an expired rekey must reach a caller that owes its receipt.
        let (pending_entries, pending_bytes) = {
            let pending = self.pending_controls();
            let bytes = pending
                .iter()
                .map(|queued| pending_initial_group_control_retained_bytes(&queued.call))
                .sum::<usize>();
            (pending.len(), bytes)
        };
        let (ringing_entries, ringing_bytes) = {
            let ringing = self.ringing_calls();
            let bytes = ringing
                .keys()
                .map(|call_id| size_of::<(String, RingingOfferState)>() + call_id.heap_bytes())
                .sum::<usize>();
            (ringing.len(), bytes)
        };
        crate::stats::CollectionStats::new(
            active_entries
                .saturating_add(pending_entries)
                .saturating_add(ringing_entries)
                .try_into()
                .unwrap_or(u64::MAX),
            active_bytes
                .saturating_add(pending_bytes)
                .saturating_add(ringing_bytes)
                .try_into()
                .unwrap_or(u64::MAX),
        )
    }

    /// Retain an initial roster/key control until its matching group offer registers.
    ///
    /// The pending lock is acquired before checking the active map. The offer path inserts first
    /// and drains second, so either ordering leaves the control with exactly one consumer.
    pub fn buffer_initial_group_control(&self, call: IncomingCall) -> bool {
        self.buffer_initial_group_control_with_now(call, crate::time::Instant::now)
    }

    pub fn buffer_initial_group_control_with_now(
        &self,
        call: IncomingCall,
        now: impl FnOnce() -> crate::time::Instant,
    ) -> bool {
        self.buffer_initial_group_control_reporting_discards(call, now)
            .0
    }

    /// [`Self::buffer_initial_group_control_with_now`], also returning the buffered `<enc_rekey>`
    /// controls this call expired or evicted. Each still owes its sender a receipt.
    pub fn buffer_initial_group_control_reporting_discards(
        &self,
        call: IncomingCall,
        now: impl FnOnce() -> crate::time::Instant,
    ) -> (bool, Vec<IncomingCall>) {
        let mut discarded = Vec::new();
        let buffered = self.buffer_initial_group_control_inner(call, now, &mut discarded);
        (buffered, discarded)
    }

    fn buffer_initial_group_control_inner(
        &self,
        call: IncomingCall,
        now: impl FnOnce() -> crate::time::Instant,
        discarded: &mut Vec<IncomingCall>,
    ) -> bool {
        if !matches!(
            call.action,
            CallAction::GroupUpdate { .. } | CallAction::EncRekey { .. }
        ) || call.action.call_id().is_empty()
            || routed_call_sender(&call).to_non_ad() != call.action.call_creator().to_non_ad()
        {
            return false;
        }

        let mut pending = self.pending_controls();
        let now = now();
        Self::expire_pending_controls(&mut pending, now, discarded);
        if self.active_calls().contains_key(call.action.call_id()) {
            return false;
        }
        if !call.stanza_id.is_empty()
            && pending.iter().any(|queued| {
                queued.call.stanza_id == call.stanza_id
                    && pending_initial_group_control_matches(
                        &queued.call,
                        call.action.call_id(),
                        call.action.call_creator(),
                    )
            })
        {
            return true;
        }
        let retained_bytes = pending_initial_group_control_retained_bytes(&call);
        if retained_bytes > MAX_PENDING_INITIAL_GROUP_CONTROL_BYTES {
            return false;
        }
        let mut pending_bytes = pending
            .iter()
            .map(|queued| pending_initial_group_control_retained_bytes(&queued.call))
            .sum::<usize>();
        // A control may replace older state for its own prospective call, but unrelated traffic
        // cannot make room by discarding a roster or epoch that already won the bounded race.
        let (matching_entries, matching_bytes) = pending
            .iter()
            .filter(|queued| {
                pending_initial_group_control_matches(
                    &queued.call,
                    call.action.call_id(),
                    call.action.call_creator(),
                )
            })
            .fold((0usize, 0usize), |(entries, bytes), queued| {
                (
                    entries.saturating_add(1),
                    bytes
                        .saturating_add(pending_initial_group_control_retained_bytes(&queued.call)),
                )
            });
        if pending.len().saturating_sub(matching_entries) >= MAX_PENDING_INITIAL_GROUP_CONTROLS
            || pending_bytes
                .saturating_sub(matching_bytes)
                .saturating_add(retained_bytes)
                > MAX_PENDING_INITIAL_GROUP_CONTROL_BYTES
        {
            return false;
        }
        while pending.len() >= MAX_PENDING_INITIAL_GROUP_CONTROLS
            || pending_bytes.saturating_add(retained_bytes)
                > MAX_PENDING_INITIAL_GROUP_CONTROL_BYTES
        {
            let index = pending
                .iter()
                .position(|queued| {
                    pending_initial_group_control_matches(
                        &queued.call,
                        call.action.call_id(),
                        call.action.call_creator(),
                    )
                })
                .expect("preflight proved a matching control can be evicted");
            let evicted = pending
                .remove(index)
                .expect("matching pending control must remain present");
            pending_bytes = pending_bytes
                .saturating_sub(pending_initial_group_control_retained_bytes(&evicted.call));
            Self::discard_pending_control(evicted.call, discarded);
        }
        pending.push_back(PendingInitialGroupControl {
            call,
            expires_at: now + PENDING_INITIAL_GROUP_CONTROL_TTL,
        });
        true
    }

    /// Put back controls a delivery drained with
    /// [`take_initial_group_controls_with_deadlines`](Self::take_initial_group_controls_with_deadlines)
    /// but could not replay (it was cancelled), ahead of anything buffered since, so the next
    /// delivery of the call drains them in wire order. Each keeps the deadline it was buffered
    /// with, so a handback never extends a control's life; one that lapsed meanwhile is expired
    /// by the next drain or sweep like any other. They were within the buffer's bounds when
    /// taken, so they are restored without being charged against it again.
    pub fn restore_initial_group_controls(
        &self,
        controls: Vec<(IncomingCall, crate::time::Instant)>,
    ) {
        let mut pending = self.pending_controls();
        for (call, expires_at) in controls.into_iter().rev() {
            pending.push_front(PendingInitialGroupControl { call, expires_at });
        }
    }

    /// [`Self::restore_initial_group_controls`] only while `generation` is still this call id's.
    /// The check runs under the queue lock, and [`Self::abort_all`] removes calls before it
    /// clears the queue, so controls drained on a connection that is gone never reach the next
    /// one. Returns whether they were restored.
    pub fn restore_initial_group_controls_if_current(
        &self,
        call_id: &str,
        generation: u64,
        controls: Vec<(IncomingCall, crate::time::Instant)>,
    ) -> bool {
        // Both locks, queue first as everywhere else: a same-id removal or replacement takes the
        // calls lock, so it cannot slip between the generation check and the push.
        let mut pending = self.pending_controls();
        let calls = self.active_calls();
        if !calls
            .get(call_id)
            .is_some_and(|entry| entry.generation == generation)
        {
            return false;
        }
        for (call, expires_at) in controls.into_iter().rev() {
            pending.push_front(PendingInitialGroupControl { call, expires_at });
        }
        drop(calls);
        true
    }

    /// Consume controls buffered before this exact group identity registered, preserving wire order.
    pub fn take_initial_group_controls(
        &self,
        call_id: &str,
        call_creator: &Jid,
    ) -> Vec<IncomingCall> {
        self.take_initial_group_controls_with_now(call_id, call_creator, crate::time::Instant::now)
    }

    pub fn take_initial_group_controls_with_now(
        &self,
        call_id: &str,
        call_creator: &Jid,
        now: impl FnOnce() -> crate::time::Instant,
    ) -> Vec<IncomingCall> {
        self.take_initial_group_controls_reporting_discards(call_id, call_creator, now)
            .0
    }

    /// [`Self::take_initial_group_controls_with_now`], also returning the buffered `<enc_rekey>`
    /// controls that had expired. Each still owes its sender a receipt.
    pub fn take_initial_group_controls_reporting_discards(
        &self,
        call_id: &str,
        call_creator: &Jid,
        now: impl FnOnce() -> crate::time::Instant,
    ) -> (Vec<IncomingCall>, Vec<IncomingCall>) {
        let (matched, discarded) =
            self.take_initial_group_controls_with_deadlines(call_id, call_creator, now);
        (
            matched.into_iter().map(|(call, _)| call).collect(),
            discarded,
        )
    }

    /// [`Self::take_initial_group_controls_reporting_discards`], keeping each control's buffer
    /// deadline so a cancelled replay can hand it back unchanged
    /// ([`Self::restore_initial_group_controls`]).
    pub fn take_initial_group_controls_with_deadlines(
        &self,
        call_id: &str,
        call_creator: &Jid,
        now: impl FnOnce() -> crate::time::Instant,
    ) -> (Vec<(IncomingCall, crate::time::Instant)>, Vec<IncomingCall>) {
        let mut discarded = Vec::new();
        let creator = call_creator.to_non_ad();
        let mut pending = self.pending_controls();
        Self::expire_pending_controls(&mut pending, now(), &mut discarded);
        let mut retained = VecDeque::with_capacity(pending.len());
        let mut matched = Vec::new();
        while let Some(queued) = pending.pop_front() {
            if queued.call.action.call_id() == call_id
                && queued.call.action.call_creator().to_non_ad() == creator
            {
                matched.push((queued.call, queued.expires_at));
            } else {
                retained.push_back(queued);
            }
        }
        *pending = retained;
        (matched, discarded)
    }

    /// Listen for any call registration, then recheck the desired call id.
    pub fn listen_registration(&self) -> event_listener::EventListener {
        self.registration_event.listen()
    }

    /// Deliver a signaling event through the call's session-owned public stream.
    pub fn send_call_event(&self, call_id: &str, event: CallEvent) -> bool {
        self.active_calls()
            .get(call_id)
            .and_then(|entry| entry.media.clone())
            .is_some_and(|media| media.publish(event))
    }

    /// Deliver an event only while `generation` still owns this call-id.
    pub fn send_call_event_if_current(
        &self,
        call_id: &str,
        generation: u64,
        event: CallEvent,
    ) -> bool {
        self.active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == generation)
            .and_then(|entry| entry.media.clone())
            .is_some_and(|media| media.publish(event))
    }

    /// Atomically apply a newer authoritative group snapshot to an active call.
    pub fn apply_group_update(&self, update: GroupCallUpdate) -> GroupStateApply {
        self.apply_group_update_inner(update, None, false).0
    }

    /// Apply a group snapshot only while `generation` still owns this call-id.
    pub fn apply_group_update_if_current(
        &self,
        update: GroupCallUpdate,
        generation: u64,
    ) -> GroupStateApply {
        self.apply_group_update_inner(update, Some(generation), false)
            .0
    }

    /// Admit the partial snapshot an initial `offer` ack carries, only while `generation` still owns
    /// this call-id.
    ///
    /// The ack states the roster the service accepted before any roster transaction exists, so it
    /// is admitted where a roster the service has already ordered would be rejected. Bounded to a
    /// call that holds no snapshot yet: every later snapshot goes through the strict path.
    pub fn apply_initial_offer_ack_if_current(
        &self,
        update: GroupCallUpdate,
        generation: u64,
    ) -> GroupStateApply {
        self.apply_group_update_inner(update, Some(generation), true)
            .0
    }

    /// Park a same-transaction rekey request until that roster's PIDs are complete; see
    /// [`GroupCallState::defer_rekey`].
    pub fn defer_group_rekey_if_current(
        &self,
        call_id: &str,
        generation: u64,
        transaction_id: u32,
    ) {
        if let Some(group) = self
            .active_calls()
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
            .and_then(|entry| entry.group.as_mut())
        {
            group.defer_rekey(transaction_id);
        }
    }

    /// Take a request parked by [`Self::defer_group_rekey_if_current`] for `transaction_id` or an
    /// older transaction.
    pub fn take_deferred_group_rekey_if_current(
        &self,
        call_id: &str,
        generation: u64,
        transaction_id: u32,
    ) -> bool {
        self.active_calls()
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
            .and_then(|entry| entry.group.as_mut())
            .is_some_and(|group| group.take_deferred_rekey(transaction_id))
    }

    /// Take the rekey request an initial `offer` ack left outstanding for this call generation.
    ///
    /// A transaction-zero ack cannot carry a fan-out, so its request is parked when the ack is
    /// admitted and answered by the first fresh ordered roster on the update path. Consumed
    /// exactly once, and only while `generation` still owns the call-id: a superseded or
    /// removed generation hands nothing out.
    pub fn take_group_rekey_request_if_current(&self, call_id: &str, generation: u64) -> bool {
        let mut map = self.active_calls();
        let Some(entry) = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
        else {
            return false;
        };
        let Some(group) = entry.group.as_mut() else {
            return false;
        };
        group.take_owed_rekey()
    }

    /// Claim the fan-out answering a rekey requested at `transaction_id` for this call
    /// generation. True at most once per transaction; false for a superseded or removed
    /// generation, or a call that holds no group state.
    pub fn claim_group_rekey_if_current(
        &self,
        call_id: &str,
        generation: u64,
        transaction_id: u32,
    ) -> bool {
        let mut map = self.active_calls();
        map.get_mut(call_id)
            .filter(|entry| entry.generation == generation)
            .and_then(|entry| entry.group.as_mut())
            .is_some_and(|group| group.claim_rekey(transaction_id))
    }

    /// The committed snapshot for one call generation when it is at exactly `transaction_id`.
    pub fn group_snapshot_at_transaction_if_current(
        &self,
        call_id: &str,
        generation: u64,
        transaction_id: u32,
    ) -> Option<GroupCallUpdate> {
        self.group_state_if_current(call_id, generation)
            .and_then(|group| group.snapshot().cloned())
            .filter(|snapshot| snapshot.transaction_id == transaction_id)
    }

    /// Apply an update and return its exact committed roster only when the roster advances.
    ///
    /// Relay-only adoption still returns `Applied`, but is not a new roster/rekey transaction.
    /// The distinction and PID-stabilized snapshot are captured under the registry lock, so
    /// callers need not infer freshness from a separate, racy snapshot lookup.
    pub fn apply_group_update_if_current_with_roster(
        &self,
        update: GroupCallUpdate,
        generation: u64,
    ) -> (GroupStateApply, Option<GroupCallUpdate>) {
        self.apply_group_update_inner(update, Some(generation), false)
    }

    fn apply_group_update_inner(
        &self,
        update: GroupCallUpdate,
        generation: Option<u64>,
        initial_offer_ack: bool,
    ) -> (GroupStateApply, Option<GroupCallUpdate>) {
        if crate::voip_control::group::validate_group_relay_update(&update).is_err() {
            return (GroupStateApply::InvalidSnapshot, None);
        }
        // Held so the commit lookup survives `update` being moved into the preview.
        let call_id = update.call_id.clone();
        let (applied, roster, waiting_room_task, video_teardown, event) = {
            let ringing = self.ringing_calls();
            let mut map = self.active_calls();
            let Some(entry) = map
                .get(&call_id)
                .filter(|entry| generation.is_none_or(|current| entry.generation == current))
            else {
                return (GroupStateApply::UnknownCall, None);
            };
            if let (Some(established), Some(relay)) =
                (entry.group_warp_mi_tag_len, update.relay.as_ref())
                && relay.warp_mi_tag_len.unwrap_or(4) as usize != established
            {
                // Reject before GroupCallState consumes the transaction. The media pipelines retain
                // their original packet boundary, so a corrected same-transaction refresh must
                // remain admissible instead of splitting registry and driver state.
                return (GroupStateApply::InvalidSnapshot, None);
            }
            let had_video = entry.session.is_video
                || entry
                    .group
                    .as_ref()
                    .and_then(GroupCallState::snapshot)
                    .is_some_and(|snapshot| snapshot.media == "video");
            // One preview both decides admission and becomes the committed state. `apply_update`
            // mutates nothing on a rejected transaction, so a preview that did not apply is still
            // byte-identical to the entry's own state and can be stored back unconditionally.
            let mut preview = entry.group.clone().unwrap_or_else(|| {
                GroupCallState::new(
                    entry.session.call_id.clone(),
                    entry.session.call_creator.clone(),
                )
            });
            let previous_transaction = preview.snapshot().map(|snapshot| snapshot.transaction_id);
            let applied = if initial_offer_ack {
                preview.apply_initial_offer_ack(update)
            } else {
                preview.apply_update(update)
            };
            // Relay-only adoption cannot authorize membership from its obsolete carrying roster.
            let local_member = preview.snapshot().is_some_and(|committed| {
                entry
                    .group_invite_self_device
                    .as_ref()
                    .is_some_and(|device| {
                        Self::group_update_contains_connected_device(committed, &device.jid)
                    })
            });
            let downgrades_video = had_video
                && preview
                    .snapshot()
                    .is_some_and(|snapshot| snapshot.media == "audio");
            let roster = preview
                .snapshot()
                .filter(|snapshot| {
                    applied == GroupStateApply::Applied
                        && previous_transaction
                            .is_none_or(|previous| snapshot.transaction_id > previous)
                })
                .cloned();
            if applied == GroupStateApply::Applied {
                if entry.is_group_call && entry.session.phase() == CallPhase::Ringing {
                    let mut preview_session = entry.session.clone();
                    preview_session.group = preview.snapshot().cloned();
                    if !Self::ringing_group_update_fits(
                        &ringing,
                        &map,
                        &call_id,
                        entry,
                        &preview,
                        &preview_session,
                    ) {
                        // Preserve the transaction watermark so a corrected same-transaction
                        // snapshot can still be accepted.
                        return (GroupStateApply::InvalidSnapshot, None);
                    }
                }
                let committed = preview
                    .snapshot()
                    .expect("an applied preview owns a snapshot")
                    .clone();
                let fits = entry
                    .media
                    .as_ref()
                    .is_some_and(|media| media.group_update_fits(&committed, entry.is_call_link));
                if !fits {
                    // Do not consume the authoritative transaction when its committed form cannot
                    // fit one production media-driver slot, including before the sender attaches.
                    // A corrected same-transaction redelivery must remain admissible.
                    return (GroupStateApply::InvalidSnapshot, None);
                }
            }
            let entry = map.get_mut(&call_id).expect("entry presence checked");
            // `group_mut()`'s side effect: any update claims the call as group media, applied or not.
            entry.is_group_call = true;
            entry.group = Some(preview);
            if applied == GroupStateApply::Applied {
                // Every rotation is re-read against the roster that just landed.
                // One announced before its sender was in it is holding the name
                // it arrived under, and this is where it gets the roster's --
                // the only one playout looks under. One the roster can no longer
                // name is a participant who left: a long call outlives many of
                // them, and keeping their rotations would grow this without
                // bound and tell a replacement plane about people who are gone.
                // The engine retires its own map the same way.
                let announced = std::mem::take(&mut entry.peer_video_orientations);
                let mut renamed = Vec::with_capacity(announced.len());
                for announced in announced {
                    match entry.roster_name_for(&announced.announcer) {
                        Some(known) => upsert_peer_orientation(
                            &mut renamed,
                            PeerOrientation {
                                announcer: known,
                                named_by_roster: true,
                                ..announced
                            },
                        ),
                        // Never named, so this roster is not evidence of a
                        // departure -- only that the sender has not been
                        // admitted yet. Held for the roster that admits them,
                        // bounded by what a group call can hold.
                        None if !announced.named_by_roster
                            && renamed.len()
                                < crate::types::group_call::GROUP_CALL_MAX_PARTICIPANTS =>
                        {
                            renamed.push(announced)
                        }
                        None => {}
                    }
                }
                entry.peer_video_orientations = renamed;
                // Say them again. The engine prunes its own participant map on
                // this same update and matches only roster JIDs, never an
                // alias, so a rotation delivered under one is gone from it now
                // -- and the rename above only put this side right.
                let reassert: Vec<VideoControl> = entry
                    .peer_video_orientations
                    .iter()
                    .map(|announced| {
                        entry.peer_orientation_control(&announced.announcer, announced.orientation)
                    })
                    .collect();
                if let Some(media) = entry.media.as_ref() {
                    for control in reassert {
                        media.submit(video_control_to_command(control));
                    }
                }
            }
            let admitted = applied == GroupStateApply::Applied
                && entry.is_call_link
                && entry.session.phase() == CallPhase::WaitingRoom
                && local_member;
            if admitted {
                let _ = entry.session.transition_to(CallPhase::Connecting);
            }
            let waiting_room_task = if admitted {
                entry.waiting_room_task.take()
            } else {
                None
            };
            let video_teardown = if applied == GroupStateApply::Applied && downgrades_video {
                entry.video = VideoNegotiation::new(false);
                entry.session.is_video = false;
                entry.video_teardown.take()
            } else {
                // Group participants cannot answer a direct upgrade. Adopt the video roster
                // as authorization for our existing endpoints and invalidate the old timeout.
                if roster.is_some() && entry.video.pending_peer_request.take().is_some() {
                    entry.video.peer_state = VideoState::Disabled;
                    entry.session.is_video = entry.video.is_video();
                }
                if roster.is_some()
                    && entry.group.as_ref().is_some_and(|group| {
                        group
                            .snapshot()
                            .is_some_and(|snapshot| snapshot.media == "video")
                            && !group.waiting_room().is_some_and(|room| {
                                room.media == crate::types::group_call::CallLinkMedia::Audio
                            })
                    })
                    && entry.video.pending_self_request.take().is_some()
                {
                    entry.video.self_state = VideoState::Enabled;
                    entry.session.is_video = true;
                }
                None
            };
            (
                applied,
                roster,
                waiting_room_task,
                video_teardown,
                (applied == GroupStateApply::Applied).then(|| entry.group_update_event.clone()),
            )
        };
        // Abort the heartbeat outside the registry lock: executor cancellation is an external
        // callback and must never be able to re-enter while the map is borrowed.
        drop(waiting_room_task);
        if let Some(video_teardown) = video_teardown {
            video_teardown();
        }
        if let Some(event) = event {
            event.notify(usize::MAX);
        }
        (applied, roster)
    }

    fn group_update_contains_connected_device(update: &GroupCallUpdate, device: &Jid) -> bool {
        update.participants.iter().any(|participant| {
            participant.is_connected()
                && participant
                    .devices
                    .iter()
                    .any(|candidate| group_device_is_local(participant, candidate, device))
        })
    }

    /// Atomically apply a newer waiting-room snapshot to an active call-link call.
    pub fn apply_waiting_room(&self, room: WaitingRoom) -> GroupStateApply {
        self.apply_waiting_room_inner(room, None)
    }

    /// Apply a waiting-room snapshot only while `generation` still owns this call-id.
    pub fn apply_waiting_room_if_current(
        &self,
        room: WaitingRoom,
        generation: u64,
    ) -> GroupStateApply {
        self.apply_waiting_room_inner(room, Some(generation))
    }

    fn apply_waiting_room_inner(
        &self,
        room: WaitingRoom,
        generation: Option<u64>,
    ) -> GroupStateApply {
        let mut map = self.active_calls();
        let Some(entry) = map
            .get_mut(&room.call_id)
            .filter(|entry| generation.is_none_or(|current| entry.generation == current))
        else {
            return GroupStateApply::UnknownCall;
        };
        if !entry.is_call_link
            && !entry
                .group
                .as_ref()
                .is_some_and(|group| group.waiting_room().is_some())
        {
            return GroupStateApply::InvalidSnapshot;
        }
        entry.group_mut().apply_waiting_room(room)
    }

    /// Commit a local waiting-room toggle only while `generation` owns this call-id.
    pub fn set_waiting_room_enabled_if_current(
        &self,
        call_id: &str,
        generation: u64,
        enabled: bool,
    ) -> bool {
        self.active_calls()
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
            .and_then(|entry| entry.group.as_mut())
            .is_some_and(|group| group.set_waiting_room_enabled(enabled))
    }

    /// Update one participant's persistent hand state for an active group call.
    pub fn set_raised_hand(&self, call_id: &str, participant: &Jid, raised: bool) -> bool {
        let mut map = self.active_calls();
        let Some(group) = map.get_mut(call_id).and_then(|entry| entry.group.as_mut()) else {
            return false;
        };
        group.set_raised_hand(participant, raised);
        true
    }

    /// Update local hand state only while `generation` still owns this call-id.
    pub fn set_raised_hand_if_current(
        &self,
        call_id: &str,
        generation: u64,
        participant: &Jid,
        raised: bool,
    ) -> bool {
        let mut map = self.active_calls();
        let Some(group) = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
            .and_then(|entry| entry.group.as_mut())
        else {
            return false;
        };
        group.set_raised_hand(participant, raised);
        true
    }

    /// Update one participant's screen-share state for an active group call.
    pub fn set_screen_share(
        &self,
        call_id: &str,
        participant: &Jid,
        screen_share: ScreenShare,
    ) -> bool {
        let mut map = self.active_calls();
        let Some(group) = map.get_mut(call_id).and_then(|entry| entry.group.as_mut()) else {
            return false;
        };
        group.set_screen_share(participant, screen_share);
        true
    }

    /// Update local screen-share state only while `generation` still owns this call-id.
    pub fn set_screen_share_if_current(
        &self,
        call_id: &str,
        generation: u64,
        participant: &Jid,
        screen_share: ScreenShare,
    ) -> bool {
        let mut map = self.active_calls();
        let Some(group) = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
            .and_then(|entry| entry.group.as_mut())
        else {
            return false;
        };
        group.set_screen_share(participant, screen_share);
        true
    }

    /// Read a clone of the current group-call state.
    pub fn group_state(&self, call_id: &str) -> Option<GroupCallState> {
        self.active_calls()
            .get(call_id)
            .and_then(|entry| entry.group.clone())
    }

    /// Whether the registered call-id belongs to a group-call generation.
    pub fn is_group_call(&self, call_id: &str) -> bool {
        self.active_calls()
            .get(call_id)
            .is_some_and(|entry| entry.is_group_call)
    }

    /// Whether the registered call-id is a call this side placed.
    pub fn is_outgoing_call(&self, call_id: &str) -> bool {
        self.active_calls().get(call_id).is_some_and(|entry| {
            entry.session.direction == crate::voip_control::CallDirection::Outgoing
        })
    }

    /// Whether one exact call generation is registered as group media.
    pub fn is_group_call_if_current(&self, call_id: &str, generation: u64) -> bool {
        self.active_calls()
            .get(call_id)
            .is_some_and(|entry| entry.generation == generation && entry.is_group_call)
    }

    /// The exact ringing group generation matching its signaling creator.
    pub fn ringing_group_generation(&self, call_id: &str, call_creator: &Jid) -> Option<u64> {
        self.active_calls()
            .get(call_id)
            .filter(|entry| {
                entry.is_group_call
                    && entry.session.phase() == CallPhase::Ringing
                    && entry.session.call_creator == *call_creator
            })
            .map(|entry| entry.generation)
    }

    /// Read group state only when `generation` still owns this call-id.
    pub fn group_state_if_current(&self, call_id: &str, generation: u64) -> Option<GroupCallState> {
        self.active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == generation)
            .and_then(|entry| entry.group.clone())
    }

    /// The committed roster and the WARP tag width already established for a call, so a backend's
    /// `open` can replay them into the group mailbox it installs. `None` when the call is gone.
    #[must_use]
    pub fn group_attach_replay(
        &self,
        call_id: &str,
        generation: u64,
    ) -> Option<(Option<GroupCallUpdate>, Option<usize>)> {
        let map = self.active_calls();
        let entry = map
            .get(call_id)
            .filter(|entry| entry.generation == generation)?;
        let committed = entry
            .group
            .as_ref()
            .and_then(GroupCallState::snapshot)
            .cloned();
        let established = entry
            .group
            .as_ref()
            .and_then(GroupCallState::snapshot)
            .and_then(|snapshot| snapshot.relay.as_ref())
            .map(|relay| relay.warp_mi_tag_len.unwrap_or(4) as usize);
        Some((committed, established))
    }

    /// Whether one exact active group generation carries the supplied signaling creator.
    pub fn group_creator_matches_if_current(
        &self,
        call_id: &str,
        generation: u64,
        call_creator: &Jid,
    ) -> bool {
        self.active_calls().get(call_id).is_some_and(|entry| {
            entry.generation == generation
                && entry.is_group_call
                && entry.session.call_creator == *call_creator
        })
    }

    /// Whether a routed signaling sender is the creator or belongs to this exact active group call.
    ///
    /// The creator is the only trusted bootstrap sender before a call-link admission installs its
    /// first authoritative roster. Once a roster exists, its participants are authorized too.
    pub fn group_sender_authorized(&self, call_id: &str, call_creator: &Jid, sender: &Jid) -> bool {
        if sender.to_non_ad() == call_creator.to_non_ad()
            && self
                .active_calls()
                .get(call_id)
                .is_some_and(|entry| entry.session.call_creator == *call_creator)
        {
            return true;
        }
        self.canonical_group_participant(call_id, call_creator, sender)
            .is_some()
    }

    /// Whether a routed sender belongs to one exact active call generation.
    pub fn group_sender_authorized_if_current(
        &self,
        call_id: &str,
        generation: u64,
        call_creator: &Jid,
        sender: &Jid,
    ) -> bool {
        if sender.to_non_ad() == call_creator.to_non_ad()
            && self.active_calls().get(call_id).is_some_and(|entry| {
                entry.generation == generation && entry.session.call_creator == *call_creator
            })
        {
            return true;
        }
        self.canonical_group_participant_if_current(call_id, generation, call_creator, sender)
            .is_some()
    }

    /// Whether the routed sender is the creator of this exact active group-call generation.
    pub fn group_creator_authorized_if_current(
        &self,
        call_id: &str,
        generation: u64,
        call_creator: &Jid,
        sender: &Jid,
    ) -> bool {
        self.active_calls().get(call_id).is_some_and(|entry| {
            entry.generation == generation
                && entry.session.call_creator == *call_creator
                && sender.to_non_ad() == call_creator.to_non_ad()
        })
    }

    /// Resolve an authenticated routed sender to the roster's stable participant JID.
    ///
    /// Bare PN aliases are accepted by signaling but must not become persistent control keys:
    /// roster and media state are keyed by the authoritative participant LID.
    pub fn canonical_group_participant(
        &self,
        call_id: &str,
        call_creator: &Jid,
        sender: &Jid,
    ) -> Option<Jid> {
        let map = self.active_calls();
        let entry = map
            .get(call_id)
            .filter(|entry| entry.session.call_creator == *call_creator)?;
        Self::canonical_group_participant_for_entry(entry, sender)
    }

    /// Resolve a sender only while `generation` still owns this call-id.
    pub fn canonical_group_participant_if_current(
        &self,
        call_id: &str,
        generation: u64,
        call_creator: &Jid,
        sender: &Jid,
    ) -> Option<Jid> {
        let map = self.active_calls();
        let entry = map.get(call_id).filter(|entry| {
            entry.generation == generation && entry.session.call_creator == *call_creator
        })?;
        Self::canonical_group_participant_for_entry(entry, sender)
    }

    /// Resolve a routed device to the exact device JID retained by the authoritative roster.
    pub fn canonical_group_device_if_current(
        &self,
        call_id: &str,
        generation: u64,
        call_creator: &Jid,
        sender: &Jid,
    ) -> Option<Jid> {
        let map = self.active_calls();
        let entry = map.get(call_id).filter(|entry| {
            entry.generation == generation && entry.session.call_creator == *call_creator
        })?;
        Self::canonical_group_device_for_entry(entry, sender)
    }

    fn canonical_group_device_for_entry(entry: &CallEntry, sender: &Jid) -> Option<Jid> {
        let snapshot = entry.group.as_ref().and_then(GroupCallState::snapshot)?;
        snapshot
            .participants
            .iter()
            .filter(|participant| participant.is_connected())
            .flat_map(|participant| participant.devices.iter())
            .find(|device| device.jid.device_eq(sender))
            .map(|device| device.jid.clone())
    }

    fn canonical_group_participant_for_entry(entry: &CallEntry, sender: &Jid) -> Option<Jid> {
        let snapshot = entry.group.as_ref().and_then(GroupCallState::snapshot)?;
        let sender_user = sender.to_non_ad();
        snapshot.participants.iter().find_map(|participant| {
            if !participant.is_connected() {
                return None;
            }
            let authorized = if sender.device == 0 {
                participant.jid.to_non_ad() == sender_user
                    || participant
                        .pn
                        .as_ref()
                        .is_some_and(|pn| pn.to_non_ad() == sender_user)
            } else {
                participant
                    .devices
                    .iter()
                    .any(|device| device.jid.device_eq(sender))
            };
            authorized.then(|| participant.jid.to_non_ad())
        })
    }

    /// Register a call, returning its generation token. A same-call-id re-offer (retry/glare)
    /// REPLACES the prior registration, aborting its media task; the returned generation
    /// distinguishes the new call from the old. Pass it to [`set_media_task`](Self::set_media_task)
    /// and [`remove_if_current`](Self::remove_if_current) so a finishing task only ever reaps its
    /// OWN entry, never a newer replacement.
    pub fn insert(&self, session: CallSession) -> u64 {
        self.insert_inner(session, true, false, false)
    }

    /// Register a group call before its first authoritative roster is available.
    pub fn insert_group(&self, session: CallSession) -> u64 {
        self.insert_inner(session, true, true, false)
    }

    /// Register a group call only after validating any initial authoritative snapshot.
    ///
    /// Waiting-room call links may not have a roster yet, so an absent snapshot remains valid.
    pub fn insert_group_checked(&self, session: CallSession) -> Result<u64, GroupStateApply> {
        self.insert_group_checked_inner(session, false)
    }

    /// Register a call-link generation after validating any immediately admitted group snapshot.
    pub fn insert_call_link_checked(&self, session: CallSession) -> Result<u64, GroupStateApply> {
        self.insert_group_checked_inner(session, true)
    }

    fn insert_group_checked_inner(
        &self,
        session: CallSession,
        is_call_link: bool,
    ) -> Result<u64, GroupStateApply> {
        if let Some(initial_update) = session.group.as_ref() {
            if crate::voip_control::group::validate_group_relay_update(initial_update).is_err() {
                return Err(GroupStateApply::InvalidSnapshot);
            }
            let mut initial_state =
                GroupCallState::new(session.call_id.clone(), session.call_creator.clone());
            let applied = initial_state.apply_update(initial_update.clone());
            if applied != GroupStateApply::Applied {
                return Err(applied);
            }
            if is_call_link {
                let committed = initial_state
                    .snapshot()
                    .expect("an applied initial state owns a snapshot")
                    .clone();
                if !GroupControlQueue::accepts_with_capacity(
                    &GroupControl::Update(Box::new(committed)),
                    DEFAULT_CALL_EVENT_QUEUE_CAPACITY,
                ) {
                    return Err(GroupStateApply::InvalidSnapshot);
                }
            }
        }
        Ok(self.insert_inner(session, true, true, is_call_link))
    }

    /// Register an active-group invitation without marking it answered.
    ///
    /// Roster and epoch updates can land while the user decides, while the separate ringing set
    /// still classifies a remote timeout as a missed call.
    pub fn insert_ringing_group(&self, session: CallSession) -> u64 {
        self.insert_inner(session, false, true, false)
    }

    /// Register an incoming group offer unless this call id already belongs to an active call.
    ///
    /// The ringing marker and entry replacement are committed under the same lock pair so a
    /// redelivered offer cannot race an acceptance and supersede the accepted generation.
    pub fn insert_ringing_group_if_inactive(
        &self,
        session: CallSession,
    ) -> Result<Option<u64>, GroupStateApply> {
        self.insert_ringing_group_inner(session, false)
            .map(|admitted| admitted.map(|admitted| admitted.generation))
    }

    /// [`insert_ringing_group_if_inactive`](Self::insert_ringing_group_if_inactive) for one
    /// delivery of an incoming group offer, counting it as an attempt on the generation it rang
    /// in the same registry claim. Each `Ok(Some(_))` must be paired with exactly one
    /// [`finish_ringing_group_offer`](Self::finish_ringing_group_offer).
    pub fn admit_ringing_group_offer(
        &self,
        session: CallSession,
    ) -> Result<Option<GroupOfferAdmission>, GroupStateApply> {
        self.insert_ringing_group_inner(session, true)
    }

    /// Mark one delivery of `generation` as replaying controls buffered ahead of it. Returns
    /// false when the generation is no longer this call id's ringing group entry.
    pub fn begin_ringing_group_offer_replay(&self, call_id: &str, generation: u64) -> bool {
        let mut map = self.active_calls();
        let Some(entry) = map.get_mut(call_id).filter(|entry| {
            entry.generation == generation && entry.session.phase() == CallPhase::Ringing
        }) else {
            return false;
        };
        entry.offer_replays_pending = entry.offer_replays_pending.saturating_add(1);
        true
    }

    /// End a replay begun with
    /// [`begin_ringing_group_offer_replay`](Self::begin_ringing_group_offer_replay).
    pub fn end_ringing_group_offer_replay(&self, call_id: &str, generation: u64) {
        if let Some(entry) = self
            .active_calls()
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
        {
            entry.offer_replays_pending = entry.offer_replays_pending.saturating_sub(1);
        }
    }

    /// Whether a delivery of `generation` may present the offer now: the generation still rings
    /// for this creator and no delivery is replaying controls buffered ahead of it.
    pub fn ringing_group_offer_presentable(
        &self,
        call_id: &str,
        call_creator: &Jid,
        generation: u64,
    ) -> bool {
        self.active_calls().get(call_id).is_some_and(|entry| {
            entry.generation == generation
                && entry.is_group_call
                && entry.session.phase() == CallPhase::Ringing
                && entry.session.call_creator == *call_creator
                && entry.offer_replays_pending == 0
        })
    }

    /// Finish one delivery admitted by [`admit_ringing_group_offer`](Self::admit_ringing_group_offer).
    /// When the last delivery of a generation an offer created, and that no delivery presented,
    /// finishes while the generation still rings, the entry and its ringing marker are released:
    /// nothing reached the app, so nothing else would end it. Returns whether that release happened.
    pub fn finish_ringing_group_offer(
        &self,
        call_id: &str,
        generation: u64,
        presented: bool,
    ) -> bool {
        let removed = {
            let mut ringing = self.ringing_calls();
            let mut map = self.active_calls();
            let Some(entry) = map
                .get_mut(call_id)
                .filter(|entry| entry.generation == generation)
            else {
                // The generation already ended (a buffered rekey whose fan-out failed tears it
                // down, say) without consuming its marker: release that marker too, so a later
                // terminate does not report a missed call nobody was shown.
                if !map.contains_key(call_id)
                    && matches!(
                        ringing.get(call_id),
                        Some(RingingOfferState::Ringing(existing)) if *existing == generation
                    )
                {
                    ringing.remove(call_id);
                }
                return false;
            };
            entry.offer_attempts = entry.offer_attempts.saturating_sub(1);
            entry.offer_unpresented &= !presented;
            if entry.offer_attempts != 0
                || !entry.offer_unpresented
                || entry.session.phase() != CallPhase::Ringing
                || !matches!(
                    ringing.get(call_id),
                    Some(RingingOfferState::Ringing(existing)) if *existing == generation
                )
            {
                return false;
            }
            ringing.remove(call_id);
            map.remove(call_id)
        };
        // Dropped off-lock, like every other removal.
        removed.is_some()
    }

    fn insert_ringing_group_inner(
        &self,
        mut session: CallSession,
        count_attempt: bool,
    ) -> Result<Option<GroupOfferAdmission>, GroupStateApply> {
        let Some(initial_update) = session.group.as_ref() else {
            return Err(GroupStateApply::InvalidSnapshot);
        };
        if crate::voip_control::group::validate_group_relay_update(initial_update).is_err() {
            return Err(GroupStateApply::InvalidSnapshot);
        }
        let mut initial_state =
            GroupCallState::new(session.call_id.clone(), session.call_creator.clone());
        let initial_apply = initial_state.apply_update(initial_update.clone());
        if initial_apply != GroupStateApply::Applied {
            return Err(initial_apply);
        }
        let call_id = session.call_id.clone();
        let generation = {
            let mut ringing = self.ringing_calls();
            let mut map = self.active_calls();
            if let Some(entry) = map.get(&call_id) {
                if entry.session.phase() != CallPhase::Ringing {
                    return Ok(None);
                }
                if entry.session.call_creator != session.call_creator {
                    return Err(GroupStateApply::IdentityMismatch);
                }
                let preview = if let Some(update) = session.group.take() {
                    let mut preview = entry.group.clone().unwrap_or_else(|| {
                        GroupCallState::new(
                            entry.session.call_id.clone(),
                            entry.session.call_creator.clone(),
                        )
                    });
                    match preview.apply_update(update) {
                        GroupStateApply::Applied => {
                            let mut preview_session = entry.session.clone();
                            preview_session.group = preview.snapshot().cloned();
                            if !Self::ringing_group_update_fits(
                                &ringing,
                                &map,
                                &call_id,
                                entry,
                                &preview,
                                &preview_session,
                            ) {
                                return Err(GroupStateApply::InvalidSnapshot);
                            }
                            Some((preview, preview_session.group))
                        }
                        GroupStateApply::Stale => None,
                        reason => return Err(reason),
                    }
                } else {
                    None
                };
                let entry = map.get_mut(&call_id).expect("entry presence checked");
                if let Some((preview, preview_group)) = preview {
                    entry.session.group = preview_group;
                    entry.group = Some(preview);
                }
                session.group = entry
                    .group
                    .as_ref()
                    .and_then(GroupCallState::snapshot)
                    .cloned();
                entry.video = VideoNegotiation::new(session.is_video);
                entry.adopt_session(session);
                let joined_in_flight = entry.offer_attempts != 0;
                if count_attempt {
                    entry.offer_attempts = entry.offer_attempts.saturating_add(1);
                }
                ringing.insert(call_id, RingingOfferState::Ringing(entry.generation));
                GroupOfferAdmission {
                    generation: entry.generation,
                    joined_in_flight,
                }
            } else {
                if !Self::ringing_admits(&ringing, &call_id) {
                    return Err(GroupStateApply::InvalidSnapshot);
                }
                // Only a brand-new registration is charged against the aggregate, so the walk over
                // every ringing group call belongs here rather than ahead of the update branch.
                let (ringing_group_entries, ringing_group_bytes) = map
                    .iter()
                    .filter(|(call_id, entry)| {
                        ringing.contains_key(*call_id)
                            && entry.is_group_call
                            && entry.session.phase() == CallPhase::Ringing
                    })
                    .fold((0usize, 0usize), |(entries, bytes), (call_id, entry)| {
                        (
                            entries.saturating_add(1),
                            bytes.saturating_add(entry.retained_bytes(call_id)),
                        )
                    });
                let generation = self.next_gen.fetch_add(1, Ordering::Relaxed);
                let mut entry = Self::new_entry(&self.backend(), session, generation, true, false);
                entry.offer_attempts = u32::from(count_attempt);
                entry.offer_unpresented = count_attempt;
                if ringing_group_entries >= MAX_RINGING_GROUP_CALLS
                    || ringing_group_bytes.saturating_add(entry.retained_bytes(&call_id))
                        > MAX_RINGING_GROUP_CALL_BYTES
                {
                    return Err(GroupStateApply::InvalidSnapshot);
                }
                ringing.insert(call_id.clone(), RingingOfferState::Ringing(generation));
                map.insert(call_id, entry);
                GroupOfferAdmission {
                    generation,
                    joined_in_flight: false,
                }
            }
        };
        self.registration_event.notify(usize::MAX);
        Ok(Some(generation))
    }

    fn insert_inner(
        &self,
        session: CallSession,
        consume_ringing: bool,
        force_group: bool,
        is_call_link: bool,
    ) -> u64 {
        let generation = self.next_gen.fetch_add(1, Ordering::Relaxed);
        // Registering a call as active answers (accept) or places (outgoing) it: it is no longer
        // merely ringing. A no-op for an outgoing call (never ringing); for an accepted incoming
        // offer this clears the ringing flag so a later `<terminate>` reads as ended, not missed.
        if consume_ringing {
            self.take_ringing(&session.call_id);
        }
        let prev = {
            let mut map = self.active_calls();
            map.insert(
                session.call_id.clone(),
                Self::new_entry(
                    &self.backend(),
                    session,
                    generation,
                    force_group,
                    is_call_link,
                ),
            )
        };
        // The superseded entry drops here, OUTSIDE the lock: its media-task AbortHandle aborts and its
        // on_terminal hook fires (the old generation ended). Running those closures off-lock keeps them
        // from re-entering or poisoning the registry mutex.
        drop(prev);
        self.registration_event.notify(usize::MAX);
        generation
    }

    /// Register a direct answer only while its dispatched offer still owns the ringing token.
    pub fn insert_direct_for_offer(&self, session: CallSession, token: u64) -> Option<u64> {
        let generation = {
            let mut ringing = self.ringing_calls();
            if !matches!(
                ringing.get(&session.call_id),
                Some(RingingOfferState::Ringing(existing)) if *existing == token
            ) {
                return None;
            }
            let mut map = self.active_calls();
            if map.contains_key(&session.call_id) {
                return None;
            }
            let generation = self.next_gen.fetch_add(1, Ordering::Relaxed);
            ringing.remove(&session.call_id);
            map.insert(
                session.call_id.clone(),
                Self::new_entry(&self.backend(), session, generation, false, false),
            );
            generation
        };
        self.registration_event.notify(usize::MAX);
        Some(generation)
    }

    /// Accept exactly the ringing generation observed before the signaling await.
    pub fn accept_ringing_if_current(&self, call_id: &str, generation: u64) -> bool {
        let mut ringing = self.ringing_calls();
        let mut map = self.active_calls();
        let Some(entry) = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
        else {
            return false;
        };
        if !entry.session.transition_to(CallPhase::Connecting) {
            return false;
        }
        ringing.remove(call_id);
        true
    }

    /// Remove exactly the ringing generation carried by a dispatched offer.
    pub fn reject_ringing_if_current(&self, call_id: &str, generation: u64) -> bool {
        let removed = {
            let mut ringing = self.ringing_calls();
            let mut map = self.active_calls();
            if map.get(call_id).is_some_and(|entry| {
                entry.generation == generation && entry.session.phase() == CallPhase::Ringing
            }) {
                ringing.remove(call_id);
                map.remove(call_id)
            } else {
                None
            }
        };
        let rejected = removed.is_some();
        drop(removed);
        rejected
    }

    fn new_entry(
        backend: &Arc<dyn VoipMediaBackend>,
        session: CallSession,
        generation: u64,
        force_group: bool,
        is_call_link: bool,
    ) -> CallEntry {
        // `CallSession.direction` is the neutral `CallDirection` already, so it moves straight
        // through to the backend with no translation.
        let direction = session.direction;
        // Reserved through the injected backend, so the registry never names a concrete media
        // implementation. The key carries the generation from the first step, so a command from a
        // superseded generation can never reach this session.
        let key = MediaSessionKey {
            call_id: session.call_id.clone(),
            generation,
        };
        let media = backend.reserve(&key, direction);
        let video = VideoNegotiation::new(session.is_video);
        let is_group_call = force_group || session.group.is_some();
        let group = session.group.as_ref().map(|update| {
            let mut state =
                GroupCallState::new(session.call_id.clone(), session.call_creator.clone());
            let _ = state.apply_update(update.clone());
            state
        });
        let announced = session.peer_video_orientation.clone();
        let mut entry = CallEntry {
            direct_media_connected: false,
            // A fresh call starts upright; the app announces a rotation when it
            // has one, and it then outlives every negotiation rebuild.
            self_video_orientation: 0,
            // Seeded below, once the entry can resolve its own roster;
            // `set_video_channels` replays what lands here.
            peer_video_orientations: Vec::new(),
            peer_orientation_seq: 0,
            session,
            media: Some(media),
            close_reason: crate::voip_control::MediaCloseReason::Local,
            waiting_room_task: None,
            generation,
            group_warp_mi_tag_len: None,
            video_teardown: None,
            event_publication_reserved: Arc::new(AtomicBool::new(false)),
            video_transition_lock: Arc::new(AsyncMutex::new(())),
            group_transition_lock: Arc::new(AsyncMutex::new(())),
            group_update_event: Arc::new(event_listener::Event::new()),
            video,
            is_group_call,
            is_call_link,
            group,
            group_invite_self_device: None,
            group_invite_peer_device: None,
            group_invite_peer_selected: false,
            peer_announced_capability: Vec::new(),
            on_terminal: None,
            offer_attempts: 0,
            offer_unpresented: false,
            offer_replays_pending: 0,
        };
        if let Some((announcer, orientation)) = announced {
            entry.retain_peer_orientation(announcer, orientation);
        }
        entry
    }

    /// Promote a previously registered active-group invitation into media setup without replacing
    /// its entry. This preserves any newer roster and buffered epoch that arrived during acceptance.
    pub fn promote_ringing_group(&self, mut session: CallSession) -> Option<u64> {
        let call_id = session.call_id.clone();
        let generation = {
            let mut map = self.active_calls();
            let entry = map.get_mut(&call_id)?;
            if !matches!(
                entry.session.phase(),
                CallPhase::Ringing | CallPhase::Connecting
            ) || entry.session.call_creator != session.call_creator
                || entry.group.is_none()
            {
                return None;
            }
            if let Some(latest) = entry
                .group
                .as_ref()
                .and_then(GroupCallState::snapshot)
                .cloned()
            {
                session.group = Some(latest);
            }
            entry.video = VideoNegotiation::new(session.is_video);
            entry.adopt_session(session);
            entry.generation
        };
        self.take_ringing(&call_id);
        Some(generation)
    }

    /// Promote only the exact ringing group generation captured for an incoming offer.
    pub fn promote_ringing_group_if_current(
        &self,
        mut session: CallSession,
        generation: u64,
    ) -> bool {
        let call_id = session.call_id.clone();
        let mut ringing = self.ringing_calls();
        let mut map = self.active_calls();
        let Some(entry) = map.get_mut(&call_id).filter(|entry| {
            entry.generation == generation
                && matches!(
                    entry.session.phase(),
                    CallPhase::Ringing | CallPhase::Connecting
                )
                && entry.session.call_creator == session.call_creator
                && entry.group.is_some()
        }) else {
            return false;
        };
        if let Some(latest) = entry
            .group
            .as_ref()
            .and_then(GroupCallState::snapshot)
            .cloned()
        {
            session.group = Some(latest);
        }
        entry.video = VideoNegotiation::new(session.is_video);
        entry.adopt_session(session);
        ringing.remove(&call_id);
        true
    }

    /// Media counters for one call generation, read through the neutral seam.
    ///
    /// A backend that owns a foreign engine reports its own [`MediaStats`](crate::voip_control::MediaStats)
    /// here; the resident session reports the same counters its drive loop publishes. All-zero is
    /// the honest answer before media attaches, not an error.
    pub fn media_stats(&self, call_id: &str, generation: u64) -> crate::voip_control::MediaStats {
        self.active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == generation)
            .and_then(|entry| entry.media.as_ref())
            .map(|media| media.stats())
            .unwrap_or_default()
    }

    /// Test-only: the concrete resident session for a generation, so a unit test can drive its
    /// concrete wiring. Production never downcasts; a foreign backend yields `None`.
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn resident_session(
        &self,
        call_id: &str,
        generation: u64,
    ) -> Option<Arc<crate::voip_control::resident_session::ResidentMediaSession>> {
        let media = self
            .active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == generation)
            .and_then(|entry| entry.media.clone())?;
        let resident = media.as_any().and_then(|any| {
            any.downcast_ref::<crate::voip_control::resident_session::ResidentMediaSession>()
        })?;
        resident.resident_arc()
    }

    /// The peer rotations retained for a call, resolved to the neutral `(participant, orientation)`
    /// shape an opener submits. `participant` is `None` for a 1:1 call and the roster's name for a
    /// group sender.
    #[must_use]
    pub fn peer_video_orientations(
        &self,
        call_id: &str,
        generation: u64,
    ) -> Option<Vec<(Option<Jid>, u8)>> {
        let map = self.active_calls();
        let entry = map
            .get(call_id)
            .filter(|entry| entry.generation == generation)?;
        Some(
            entry
                .peer_video_orientations
                .iter()
                .map(|announced| {
                    match entry
                        .peer_orientation_control(&announced.announcer, announced.orientation)
                    {
                        VideoControl::SetOrientation(orientation) => (None, orientation),
                        VideoControl::SetParticipantOrientation {
                            participant,
                            orientation,
                        } => (Some(participant), orientation),
                        _ => (None, announced.orientation),
                    }
                })
                .collect(),
        )
    }

    /// Test-only: install the drive task's abort handle on the resident session of a generation.
    #[cfg(any(test, feature = "test-util"))]
    pub fn set_media_task(&self, call_id: &str, generation: u64, handle: AbortHandle) {
        let resident = self.resident_session(call_id, generation);
        match resident {
            Some(session) => session.install_media_task(handle),
            // No matching generation: abort the task immediately, as the old path did.
            None => drop(handle),
        }
    }

    /// Test-only: install the shared counters cell on the resident session of a generation.
    #[cfg(any(test, feature = "test-util"))]
    pub fn set_media_stats(
        &self,
        call_id: &str,
        generation: u64,
        cell: Arc<crate::voip_control::media_stats::MediaStatsCell>,
    ) {
        if let Some(session) = self.resident_session(call_id, generation) {
            session.install_stats_cell(cell);
        }
    }

    /// The media session for one call generation, so a consumer can hold it and read live counters
    /// through [`VoipMediaSession::stats`] even after the registry entry is gone.
    #[must_use]
    pub fn media_session(
        &self,
        call_id: &str,
        generation: u64,
    ) -> Option<Arc<dyn VoipMediaSession>> {
        self.active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == generation)
            .and_then(|entry| entry.media.clone())
    }

    /// Attach the repeating waiting-room heartbeat to one call generation.
    pub fn set_waiting_room_task(&self, call_id: &str, generation: u64, handle: AbortHandle) {
        let replaced = {
            let mut map = self.active_calls();
            let Some(entry) = map.get_mut(call_id).filter(|entry| {
                entry.generation == generation && entry.session.phase() == CallPhase::WaitingRoom
            }) else {
                drop(map);
                drop(handle);
                return;
            };
            entry.waiting_room_task.replace(handle)
        };
        drop(replaced);
    }

    /// Listen for a committed group update or terminal replacement of this generation.
    pub fn listen_group_update(
        &self,
        call_id: &str,
        generation: u64,
    ) -> Option<event_listener::EventListener> {
        self.active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == generation)
            .map(|entry| entry.group_update_event.listen())
    }

    /// Seed the local active device used for group media and call-link admission.
    pub fn set_group_invite_self_device(
        &self,
        call_id: &str,
        generation: u64,
        device: GroupCallDevice,
    ) -> bool {
        let (waiting_room_task, event) = {
            let mut map = self.active_calls();
            let Some(entry) = map
                .get_mut(call_id)
                .filter(|entry| entry.generation == generation)
            else {
                return false;
            };
            let admitted = entry.is_call_link
                && entry.session.phase() == CallPhase::WaitingRoom
                && entry.group.as_ref().is_some_and(|state| {
                    state.snapshot().is_some_and(|update| {
                        Self::group_update_contains_connected_device(update, &device.jid)
                    })
                });
            entry.group_invite_self_device = Some(device);
            if admitted {
                let _ = entry.session.transition_to(CallPhase::Connecting);
            }
            (
                if admitted {
                    entry.waiting_room_task.take()
                } else {
                    None
                },
                admitted.then(|| entry.group_update_event.clone()),
            )
        };
        drop(waiting_room_task);
        if let Some(event) = event {
            event.notify(usize::MAX);
        }
        true
    }

    /// Record the peer device and capability selected by preaccept/accept signaling.
    pub fn set_group_invite_peer_device(
        &self,
        call_id: &str,
        generation: u64,
        device: GroupCallDevice,
    ) -> bool {
        self.active_calls()
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
            .is_some_and(|entry| {
                if entry.group_invite_peer_selected {
                    return false;
                }
                entry.group_invite_peer_device = Some(device);
                true
            })
    }

    /// Select the device that actually accepted the 1:1 call for later group promotion.
    ///
    /// The first accept wins. It replaces (or clears) capability learned from an earlier sibling
    /// preaccept, and subsequent accepts or delayed preaccepts cannot replace that decision.
    pub fn select_group_invite_peer_device(
        &self,
        call_id: &str,
        generation: u64,
        device: Option<GroupCallDevice>,
    ) -> bool {
        self.active_calls()
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
            .is_some_and(|entry| {
                if entry.group_invite_peer_selected {
                    return false;
                }
                entry.group_invite_peer_device = device;
                entry.group_invite_peer_selected = true;
                true
            })
    }

    /// Select an accepting device that omitted capability signaling.
    ///
    /// Capability retained from a preaccept belongs to the accepting device only when their exact
    /// device JIDs match. A sibling accept clears it so promotion cannot borrow another device's
    /// keys or feature advertisement.
    pub fn select_group_invite_peer_without_capability(
        &self,
        call_id: &str,
        generation: u64,
        accepting_device: &Jid,
    ) -> bool {
        self.active_calls()
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
            .is_some_and(|entry| {
                if entry.group_invite_peer_selected {
                    return false;
                }
                if !entry
                    .group_invite_peer_device
                    .as_ref()
                    .is_some_and(|device| device.jid.device_eq(accepting_device))
                {
                    entry.group_invite_peer_device = None;
                }
                entry.group_invite_peer_selected = true;
                true
            })
    }

    /// Build the connected two-user roster needed to add the first ad-hoc participant.
    pub fn group_invite_fallback_roster(
        &self,
        call_id: &str,
        generation: u64,
    ) -> Option<Vec<GroupCallParticipant>> {
        let map = self.active_calls();
        let entry = map
            .get(call_id)
            .filter(|entry| entry.generation == generation)?;
        let self_device = entry.group_invite_self_device.clone()?;
        let peer_device = entry.group_invite_peer_device.clone()?;
        Some(vec![
            GroupCallParticipant::builder()
                .jid(self_device.jid.to_non_ad())
                .state("connected".to_string())
                .devices(vec![self_device])
                .build(),
            GroupCallParticipant::builder()
                .jid(peer_device.jid.to_non_ad())
                .state("connected".to_string())
                .devices(vec![peer_device])
                .build(),
        ])
    }

    /// Attach the wake-on-removal hook for the call under `generation`: when the entry is removed
    /// (terminal stanza / disconnect / supersession), `notify` runs to wake a parked `wait_ended()`,
    /// even if no media task was attached yet. Generation-guarded and ignored if removed/superseded.
    pub fn set_ended_notify(
        &self,
        call_id: &str,
        generation: u64,
        notify: impl FnOnce() + Send + 'static,
    ) {
        if let Some(entry) = self.active_calls()
            .get_mut(call_id)
            && entry.generation == generation
            // Set-once: a second call for the same generation would otherwise drop (and fire) the
            // existing hook in place, a false terminal notification. The first hook wins.
            && entry.on_terminal.is_none()
        {
            entry.on_terminal = Some(EndedNotify(Some(Box::new(notify))));
        }
    }

    /// Store the call's consumer-facing event sender, video-control sender, and the local-video
    /// teardown hook, so the signaling handler can surface `<video state>` changes, steer the video
    /// plane mid-call, and fully release the endpoints on a refused upgrade. Generation-guarded like
    /// the rekey sender.
    #[cfg(any(test, feature = "test-util"))]
    pub fn set_video_channels(
        &self,
        call_id: &str,
        generation: u64,
        event_tx: async_channel::Sender<CallEvent>,
        video_ctl_tx: VideoControlSender,
        video_teardown: VideoTeardownHook,
    ) {
        if let Some(entry) = self.active_calls().get_mut(call_id)
            && entry.generation == generation
        {
            // The caller created the stream so its `CallHandle` holds the receiver; the session
            // adopts the sender and becomes the one publisher.
            if let Some(resident) = entry.resident_test() {
                resident.install_event_sender(event_tx);
            }
            // Before the sender is published, so the rotation the offer
            // announced is the first thing the drive loop reads rather than
            // racing the first inbound frame.
            let replayed: Vec<VideoControl> = entry
                .peer_video_orientations
                .clone()
                .into_iter()
                .map(|announced| {
                    entry.peer_orientation_control(&announced.announcer, announced.orientation)
                })
                .collect();
            entry.video_teardown = Some(video_teardown);
            let Some(resident) = entry.resident_test() else {
                return;
            };
            resident.install_video_sender(video_ctl_tx);
            for control in replayed {
                resident.submit(video_control_to_command(control));
            }
        }
    }

    /// Apply the rotation a peer announced on its `<offer>` or `<accept>`.
    /// Rejects an out-of-range value for the same reason
    /// [`Self::set_local_video_orientation`] does.
    ///
    /// Which of the two arms runs depends on which side dialed. An incoming
    /// call parses the offer before there is any media plane, so the rotation
    /// waits on the entry for [`Self::set_video_channels`]. An outgoing one has
    /// already attached its channels before the offer went out, so the peer's
    /// `<accept>` arrives with a live control sender and nothing left to drain
    /// it -- send it straight through instead, or the answering device's whole
    /// stream stays stamped upright until it happens to rotate.
    ///
    /// `false` when the value is out of range or the call is gone.
    pub fn set_peer_video_orientation(
        &self,
        call_id: &str,
        generation: u64,
        peer: &Jid,
        orientation: u8,
    ) -> bool {
        if orientation > 3 {
            return false;
        }
        let mut calls = self.active_calls();
        let Some(entry) = calls
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
        else {
            return false;
        };
        // A 1:1 call has one inbound stream, keyed to whichever callee device won
        // the answer race. A late sibling's `<accept>` announces a camera whose
        // frames never arrive, so letting it through would stamp the winner's
        // picture with a rotation nobody sent. A group call has no such race: each
        // announcer owns its own slot.
        if !entry.is_group_call
            && let Some(answering) = entry.session.answering_device.as_ref()
            && answering != peer
        {
            return false;
        }
        let control = entry.peer_orientation_control(peer, orientation);
        // Kept whether or not it lands: unsent it waits for the first plane,
        // sent it is what a replacement plane has to be told. Filed under the
        // same name the control carries, so a participant announced once by its
        // roster identity and once by a PN alias occupies one slot rather than
        // two that later reconciliation would merge in whatever order they were
        // pushed -- letting the stale alias overwrite the newest rotation.
        entry.retain_peer_orientation(peer.clone(), orientation);
        if let Some(media) = entry.media.as_ref() {
            media.submit(video_control_to_command(control));
        }
        true
    }

    /// Attach the group-media control sender for this call generation.
    #[cfg(any(test, feature = "test-util"))]
    pub fn set_group_control_sender(
        &self,
        call_id: &str,
        generation: u64,
        warp_mi_tag_len: Option<usize>,
        tx: async_channel::Sender<GroupControl>,
    ) -> bool {
        // Publish and flush under one guard: a concurrent epoch router that observes the sender
        // cannot enqueue a newer epoch before the buffered startup epoch.
        let mut map = self.active_calls();
        let Some(entry) = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
        else {
            return false;
        };
        let committed = entry
            .group
            .as_ref()
            .and_then(GroupCallState::snapshot)
            .cloned();
        // The established width is what the call's own roster recorded; a refresh that would move
        // the packet boundary under an attached pipeline is refused inside the session.
        let established = entry
            .group
            .as_ref()
            .and_then(GroupCallState::snapshot)
            .and_then(|snapshot| snapshot.relay.as_ref())
            .map(|relay| relay.warp_mi_tag_len.unwrap_or(4) as usize);
        let Some(resident) = entry.resident_test() else {
            return false;
        };
        if !resident.install_group_sender(tx, warp_mi_tag_len, committed, established) {
            return false;
        }
        entry.group_warp_mi_tag_len = warp_mi_tag_len;
        true
    }

    /// Deliver an authoritative roster only while `generation` owns this call-id. Before media
    /// attaches, the committed registry snapshot is itself the retained delivery; attaching the
    /// group-control sender replays that latest snapshot.
    pub fn send_group_update_if_current(
        &self,
        call_id: &str,
        generation: u64,
        update: GroupCallUpdate,
    ) -> bool {
        let map = self.active_calls();
        let Some(entry) = map
            .get(call_id)
            .filter(|entry| entry.generation == generation)
        else {
            return false;
        };
        let Some(media) = entry.media.clone() else {
            return false;
        };
        // `apply_group_update_if_current` may have inherited relay material omitted by this
        // wire update. Route that committed snapshot so mailbox coalescing cannot replace a
        // relay refresh with a later roster-only payload that drops it.
        let update = entry
            .group
            .as_ref()
            .and_then(GroupCallState::snapshot)
            .filter(|committed| committed.transaction_id >= update.transaction_id)
            .cloned()
            .unwrap_or(update);
        media.deliver_group_update(Box::new(update))
    }

    /// Deliver one decrypted shared epoch only while `generation` owns this call-id.
    pub fn send_group_epoch_if_current(
        &self,
        call_id: &str,
        generation: u64,
        transaction_id: u32,
        raw_epoch: Vec<u8>,
    ) -> bool {
        let map = self.active_calls();
        let Some(entry) = map
            .get(call_id)
            .filter(|entry| entry.generation == generation)
        else {
            return false;
        };
        let Some(media) = entry.media.clone() else {
            return false;
        };
        let committed = entry
            .group
            .as_ref()
            .and_then(GroupCallState::snapshot)
            .cloned();
        media.deliver_group_epoch(
            transaction_id,
            crate::voip_control::MediaGroupEpoch::new(raw_epoch),
            committed,
        )
    }

    /// The retained epoch transaction for one call generation before its media driver attaches.
    pub fn pending_group_epoch_transaction_if_current(
        &self,
        call_id: &str,
        generation: u64,
    ) -> Option<u32> {
        self.active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == generation)
            .and_then(|entry| entry.media.as_ref())
            .and_then(|media| media.pending_group_epoch())
    }

    /// Queue one RTC reaction on the active group media stream.
    pub fn send_group_reaction(&self, call_id: &str, emoji: String) -> bool {
        if crate::voip_control::app_data::encode_reaction(1, &emoji).is_err() {
            return false;
        }
        self.active_calls()
            .get(call_id)
            .filter(|entry| entry.group.is_some())
            .and_then(|entry| entry.media.clone())
            .is_some_and(|media| media.submit(MediaCommand::SendGroupReaction(emoji)))
    }

    /// Queue one validated reaction only while `generation` owns an active group call.
    pub fn send_group_reaction_if_current(
        &self,
        call_id: &str,
        generation: u64,
        emoji: String,
    ) -> bool {
        if crate::voip_control::app_data::encode_reaction(1, &emoji).is_err() {
            return false;
        }
        self.active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == generation && entry.group.is_some())
            .and_then(|entry| entry.media.clone())
            .is_some_and(|media| media.submit(MediaCommand::SendGroupReaction(emoji)))
    }

    /// Queue one validated RTC app-data reaction for an active direct or group call.
    pub fn send_reaction_if_current(&self, call_id: &str, generation: u64, emoji: String) -> bool {
        if crate::voip_control::app_data::encode_reaction(1, &emoji).is_err() {
            return false;
        }
        self.active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == generation)
            .and_then(|entry| entry.media.clone())
            .is_some_and(|media| media.submit(MediaCommand::SendGroupReaction(emoji)))
    }

    /// Replace the one-shot endpoint teardown for the current call generation.
    pub fn set_video_teardown(
        &self,
        call_id: &str,
        generation: u64,
        video_teardown: VideoTeardownHook,
    ) -> bool {
        let mut map = self.active_calls();
        let Some(entry) = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
        else {
            return false;
        };
        entry.video_teardown = Some(video_teardown);
        true
    }

    /// Release the local video endpoints once for the current call generation.
    pub fn run_video_teardown(&self, call_id: &str, generation: u64) -> bool {
        let hook = self
            .active_calls()
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
            .and_then(|entry| entry.video_teardown.take());
        if let Some(hook) = hook {
            hook();
            true
        } else {
            false
        }
    }

    /// Serialize an actionable signaling event across its typed ack. The permit force-inserts the
    /// committed transition, so queue pressure cannot hide peer-visible state from the consumer.
    pub fn reserve_call_event(&self, call_id: &str) -> Option<CallEventPermit> {
        let (media, reserved, generation) = {
            let map = self.active_calls();
            let entry = map.get(call_id)?;
            (
                entry.media.clone()?,
                entry.event_publication_reserved.clone(),
                entry.generation,
            )
        };
        if reserved
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return None;
        }
        Some(CallEventPermit {
            media,
            reserved,
            generation,
        })
    }

    /// The current call generation and its shared video-transition lock.
    pub fn current_video_transition(&self, call_id: &str) -> Option<(u64, Arc<AsyncMutex<()>>)> {
        self.active_calls()
            .get(call_id)
            .map(|entry| (entry.generation, entry.video_transition_lock.clone()))
    }

    /// The current call generation and its shared group-transition lock.
    pub fn current_group_transition(&self, call_id: &str) -> Option<(u64, Arc<AsyncMutex<()>>)> {
        self.active_calls()
            .get(call_id)
            .map(|entry| (entry.generation, entry.group_transition_lock.clone()))
    }

    /// The group-transition lock for one known call generation.
    pub fn group_transition_lock(
        &self,
        call_id: &str,
        generation: u64,
    ) -> Option<Arc<AsyncMutex<()>>> {
        self.active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == generation)
            .map(|entry| entry.group_transition_lock.clone())
    }

    /// The video-transition lock for one known call generation.
    pub fn video_transition_lock(
        &self,
        call_id: &str,
        generation: u64,
    ) -> Option<Arc<AsyncMutex<()>>> {
        self.active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == generation)
            .map(|entry| entry.video_transition_lock.clone())
    }

    /// Apply a peer state while the caller holds this generation's video-transition lock.
    pub fn apply_peer_video_state(
        &self,
        call_id: &str,
        generation: u64,
        state: VideoState,
    ) -> PeerVideoTransition {
        let mut map = self.active_calls();
        let Some(entry) = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
        else {
            return PeerVideoTransition::Ignored;
        };

        let outcome = match state {
            VideoState::UpgradeRequest | VideoState::UpgradeRequestV2 => {
                if entry.video.peer_state.is_upgrade_request()
                    && let Some(epoch) = entry.video.pending_peer_request
                {
                    PeerVideoTransition::UpgradeRequested(VideoUpgradeToken { generation, epoch })
                } else if entry.video.self_state.is_upgrade_request()
                    && entry.video.pending_self_request.is_some()
                {
                    entry.video.self_state = VideoState::Enabled;
                    entry.video.peer_state = VideoState::Enabled;
                    entry.video.pending_self_request = None;
                    entry.video.pending_peer_request = None;
                    PeerVideoTransition::Applied {
                        enable_plane: true,
                        teardown_local: false,
                        answer_upgrade: true,
                    }
                } else if !entry.video.self_state.is_inactive_for_call_mode() {
                    PeerVideoTransition::Ignored
                } else {
                    entry.video.peer_state = state;
                    let token = entry.video.next_peer_request(generation);
                    PeerVideoTransition::UpgradeRequested(token)
                }
            }
            VideoState::UpgradeAccept => {
                if entry.video.self_state.is_upgrade_request()
                    && entry.video.pending_self_request.is_some()
                {
                    entry.video.self_state = VideoState::Enabled;
                    entry.video.peer_state = VideoState::Enabled;
                    entry.video.pending_self_request = None;
                    PeerVideoTransition::Applied {
                        enable_plane: true,
                        teardown_local: false,
                        answer_upgrade: false,
                    }
                } else {
                    PeerVideoTransition::Ignored
                }
            }
            VideoState::Enabled => {
                if entry.video.self_state.is_upgrade_request() {
                    entry.video.self_state = VideoState::Enabled;
                    entry.video.pending_self_request = None;
                }
                entry.video.peer_state = VideoState::Enabled;
                entry.video.pending_peer_request = None;
                PeerVideoTransition::Applied {
                    enable_plane: true,
                    teardown_local: false,
                    answer_upgrade: false,
                }
            }
            VideoState::UpgradeReject | VideoState::UpgradeRejectByTimeout => {
                if entry.video.self_state.is_upgrade_request()
                    && entry.video.pending_self_request.is_some()
                {
                    entry.video.self_state = VideoState::Disabled;
                    entry.video.peer_state = state;
                    entry.video.pending_self_request = None;
                    PeerVideoTransition::Applied {
                        enable_plane: false,
                        teardown_local: true,
                        answer_upgrade: false,
                    }
                } else {
                    PeerVideoTransition::Ignored
                }
            }
            VideoState::Disabled
            | VideoState::UpgradeCancel
            | VideoState::UpgradeCancelByTimeout
            | VideoState::Error => {
                entry.video.self_state = VideoState::Disabled;
                entry.video.peer_state = state;
                entry.video.pending_self_request = None;
                entry.video.pending_peer_request = None;
                PeerVideoTransition::Applied {
                    enable_plane: false,
                    teardown_local: true,
                    answer_upgrade: false,
                }
            }
            VideoState::Stopped => {
                entry.video.peer_state = VideoState::Stopped;
                entry.video.pending_peer_request = None;
                PeerVideoTransition::Applied {
                    enable_plane: false,
                    teardown_local: false,
                    answer_upgrade: false,
                }
            }
            VideoState::Paused | VideoState::UnknownPeer => {
                entry.video.peer_state = state;
                PeerVideoTransition::Applied {
                    enable_plane: false,
                    teardown_local: false,
                    answer_upgrade: false,
                }
            }
            VideoState::Unknown(_) => PeerVideoTransition::Ignored,
        };
        entry.session.is_video = entry.video.is_video();
        outcome
    }

    /// Begin a local upgrade and return its timeout epoch.
    ///
    /// Refuses when the peer direction is already video: the receiver ignores
    /// an upgrade request against its active direction, so asking would only
    /// arm the upgrade timeout, which then cancels both directions. Re-add a
    /// stopped direction inside an already-video call without the handshake
    /// instead.
    pub fn begin_local_video_request(&self, call_id: &str, generation: u64) -> Option<u64> {
        let mut map = self.active_calls();
        let entry = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)?;
        if !entry.video.self_state.is_inactive_for_call_mode()
            || entry.video.pending_peer_request.is_some()
            || !entry.video.peer_state.is_inactive_for_call_mode()
        {
            return None;
        }
        entry.video.self_state = VideoState::UpgradeRequestV2;
        let epoch = entry.video.next_self_request();
        entry.session.is_video = entry.video.is_video();
        Some(epoch)
    }

    /// Re-issue a local upgrade request for an OUTSTANDING local upgrade and
    /// return its previous and fresh epochs.
    ///
    /// Unlike [`Self::begin_local_video_request`], which refuses once local
    /// video is requested or enabled, this is the retry path: a local upgrade
    /// was initiated and the peer has not answered yet. It mints a fresh epoch
    /// and re-arms the pending self request without touching the reached
    /// state, so a peer answer still applies and the previous timeout goes
    /// inert (its epoch no longer matches). Returns `None` unless a local
    /// upgrade is actually pending: with no outstanding request there is
    /// nothing to re-ask, and states like fresh-Enabled stay on the begin
    /// path. Like begin, it refuses once the peer direction is video: the
    /// retry is as unanswerable as the ask. Pair with
    /// [`Self::rollback_re_request`] when the re-ask never reaches the peer.
    pub fn re_request_local_video(
        &self,
        call_id: &str,
        generation: u64,
    ) -> Option<(Option<u64>, u64)> {
        let mut map = self.active_calls();
        let entry = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)?;
        if entry.video.self_state.is_inactive_for_call_mode()
            || entry.video.pending_self_request.is_none()
            || !entry.video.peer_state.is_inactive_for_call_mode()
        {
            return None;
        }
        let previous = entry.video.pending_self_request;
        Some((previous, entry.video.next_self_request()))
    }

    /// Undo a re-request whose stanza never reached the peer: restores the
    /// previous pending epoch, but only when the fresh one is still current,
    /// so a concurrent newer request is never clobbered. Returns false when
    /// there was nothing of ours to restore.
    pub fn rollback_re_request(
        &self,
        call_id: &str,
        generation: u64,
        previous: Option<u64>,
        current: u64,
    ) -> bool {
        let mut map = self.active_calls();
        let Some(entry) = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
        else {
            return false;
        };
        if entry.video.pending_self_request != Some(current) {
            return false;
        }
        entry.video.pending_self_request = previous;
        true
    }

    /// Complete a peer request only when the same request is still pending.
    pub fn complete_peer_video_request(&self, call_id: &str, token: VideoUpgradeToken) -> bool {
        let mut map = self.active_calls();
        let Some(entry) = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == token.generation)
        else {
            return false;
        };
        if entry.video.pending_peer_request != Some(token.epoch)
            || !entry.video.peer_state.is_upgrade_request()
        {
            return false;
        }
        entry.video.self_state = VideoState::Enabled;
        entry.video.peer_state = VideoState::Enabled;
        entry.video.pending_peer_request = None;
        entry.session.is_video = entry.video.is_video();
        true
    }

    pub fn peer_video_request_is_current(&self, call_id: &str, token: VideoUpgradeToken) -> bool {
        self.active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == token.generation)
            .is_some_and(|entry| {
                entry.video.pending_peer_request == Some(token.epoch)
                    && entry.video.peer_state.is_upgrade_request()
            })
    }

    /// Roll back or expire one local request without touching a newer request.
    pub fn end_local_video_request(&self, call_id: &str, generation: u64, epoch: u64) -> bool {
        let mut map = self.active_calls();
        let Some(entry) = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
        else {
            return false;
        };
        if entry.video.pending_self_request != Some(epoch)
            || !entry.video.self_state.is_upgrade_request()
        {
            return false;
        }
        entry.video.self_state = VideoState::Disabled;
        entry.video.peer_state = VideoState::Disabled;
        entry.video.pending_self_request = None;
        entry.video.pending_peer_request = None;
        entry.session.is_video = entry.video.is_video();
        true
    }

    /// Stand our unanswered upgrade down without touching the peer's direction.
    ///
    /// The upgrade timeout's direction-local half: our request went to a peer
    /// that stayed video (it ignores requests against its active direction),
    /// so there is no parked peer request to withdraw with
    /// `UpgradeCancelByTimeout` -- only our own pending request to clear. Our
    /// direction reads `Stopped` afterwards (we are not sending), which keeps
    /// it re-addable, and the call stays video on the peer's direction. The
    /// caller announces `Stopped`, which the peer applies without touching
    /// its own direction. Returns false unless our request is still the
    /// outstanding one against an active peer; the genuine kill
    /// ([`Self::end_local_video_request`]) owns every other case.
    pub fn abort_local_video_request(&self, call_id: &str, generation: u64, epoch: u64) -> bool {
        let mut map = self.active_calls();
        let Some(entry) = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
        else {
            return false;
        };
        if entry.video.pending_self_request != Some(epoch)
            || !entry.video.self_state.is_upgrade_request()
            || entry.video.peer_state.is_inactive_for_call_mode()
        {
            return false;
        }
        entry.video.self_state = VideoState::Stopped;
        entry.video.pending_self_request = None;
        entry.session.is_video = entry.video.is_video();
        true
    }

    /// Clear both directions after a failed handshake or full downgrade.
    pub fn reset_video(&self, call_id: &str, generation: u64) -> bool {
        let mut map = self.active_calls();
        let Some(entry) = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
        else {
            return false;
        };
        entry.video.self_state = VideoState::Disabled;
        entry.video.peer_state = VideoState::Disabled;
        entry.video.pending_self_request = None;
        entry.video.pending_peer_request = None;
        entry.session.is_video = false;
        true
    }

    /// Mark only our direction stopped; the peer may keep sending video.
    pub fn stop_local_video(&self, call_id: &str, generation: u64) -> bool {
        let mut map = self.active_calls();
        let Some(entry) = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
        else {
            return false;
        };
        entry.video.self_state = VideoState::Stopped;
        entry.video.pending_self_request = None;
        entry.session.is_video = entry.video.is_video();
        true
    }

    /// Re-add our direction inside an already-video call and return its
    /// previous state for rollback.
    ///
    /// The mute-path re-add: no handshake epoch is minted and no timeout is
    /// armed, because the call is already video and the peer applies a bare
    /// `Enabled` unconditionally. Allowed only with no upgrade outstanding in
    /// either direction and an inactive self direction while the peer's is
    /// active: the same rule [`Self::begin_local_video_request`] refuses
    /// on, so one predicate owns both paths and no negotiation refuses both.
    /// A fresh upgrade belongs on begin, and a pending peer request belongs
    /// on [`Self::complete_peer_video_request`], which answers it explicitly.
    ///
    /// A group entry needs no active peer: participant `<video>` states never
    /// feed this negotiation, so `peer_state` says nothing about the call.
    /// Whether the roster allows video is the caller's check.
    pub fn resume_local_video(&self, call_id: &str, generation: u64) -> Option<VideoState> {
        let mut map = self.active_calls();
        let entry = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)?;
        if entry.video.pending_self_request.is_some() || entry.video.pending_peer_request.is_some()
        {
            return None;
        }
        let resumable = entry.video.self_state == VideoState::Stopped
            || (entry.video.self_state.is_inactive_for_call_mode()
                && (entry.group.is_some() || !entry.video.peer_state.is_inactive_for_call_mode()));
        if !resumable {
            return None;
        }
        let previous = entry.video.self_state;
        entry.video.self_state = VideoState::Enabled;
        entry.session.is_video = entry.video.is_video();
        Some(previous)
    }

    /// Return our direction to `state` after a failed resume whose stanza
    /// never reached the peer, so a retry stays a resume instead of wedging
    /// on an enabled direction that is not sending.
    pub fn restore_self_video_state(
        &self,
        call_id: &str,
        generation: u64,
        state: VideoState,
    ) -> bool {
        let mut map = self.active_calls();
        let Some(entry) = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
        else {
            return false;
        };
        entry.video.self_state = state;
        entry.session.is_video = entry.video.is_video();
        true
    }

    pub fn video_states(&self, call_id: &str, generation: u64) -> Option<(VideoState, VideoState)> {
        self.active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == generation)
            .map(|entry| (entry.video.self_state, entry.video.peer_state))
    }

    /// The rotation this side announces on `<video>`, or `None` when the call is
    /// gone. Always in `0..=3`.
    pub fn local_video_orientation(&self, call_id: &str, generation: u64) -> Option<u8> {
        self.active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == generation)
            .map(|entry| entry.self_video_orientation)
    }

    /// Record the rotation to announce, rejecting a value the wire has no room
    /// for rather than folding it into range: `4` is a caller that counted
    /// something other than quarter turns, and answering it with `0` would turn
    /// that into an upright picture that stays wrong for the rest of the call.
    ///
    /// `false` when the value is out of range or the call is gone — the two the
    /// caller has to tell apart anyway, and it knows which it asked about.
    pub fn set_local_video_orientation(
        &self,
        call_id: &str,
        generation: u64,
        orientation: u8,
    ) -> bool {
        if orientation > 3 {
            return false;
        }
        self.active_calls()
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
            .map(|entry| entry.self_video_orientation = orientation)
            .is_some()
    }

    /// Send a mid-call video-plane command to the current drive loop.
    pub fn send_video_ctl(&self, call_id: &str, generation: u64, ctl: VideoControl) {
        let media = self
            .active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == generation)
            .and_then(|e| e.media.clone());
        if let Some(media) = media {
            media.submit(video_control_to_command(ctl));
        }
    }

    /// Track whether the call currently has video negotiated (offer `<video>`, upgrade accepted, or
    /// downgraded back). No-op for an unknown call.
    pub fn set_is_video(&self, call_id: &str, generation: u64, is_video: bool) -> bool {
        if let Some(entry) = self.active_calls().get_mut(call_id)
            && entry.generation == generation
        {
            entry.session.is_video = is_video;
            entry.video = VideoNegotiation::new(is_video);
            true
        } else {
            false
        }
    }

    pub fn is_current(&self, call_id: &str, generation: u64) -> bool {
        self.active_calls()
            .get(call_id)
            .is_some_and(|entry| entry.generation == generation)
    }

    /// Remember what one peer device stated about `use_mlow_codec_v1`.
    ///
    /// [`CapabilityBit::Unknown`](crate::stanza::call::CapabilityBit::Unknown) is not recorded and
    /// never overwrites a statement: it means the
    /// stanza carried no `<capability>` at all, which is the absence this exists to fill in. A
    /// device that states the bit twice keeps its latest statement.
    pub fn note_peer_capability(
        &self,
        call_id: &str,
        generation: u64,
        device: &Jid,
        peer: crate::stanza::call::CapabilityBit,
    ) {
        use crate::stanza::call::CapabilityBit;

        if peer == CapabilityBit::Unknown {
            return;
        }
        let mut calls = self.active_calls();
        // Generation-guarded like every other asynchronous write here: a delayed `<preaccept>` from
        // a superseded call would otherwise write its statement into the retry that replaced it,
        // and a later capability-less `<accept>` from that same device would resolve against it and
        // pick the wrong codec for a call that never said anything of the sort.
        let Some(entry) = calls
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
        else {
            return;
        };
        if let Some(slot) = entry
            .peer_announced_capability
            .iter_mut()
            .find(|(known, _)| known == device)
        {
            slot.1 = peer;
        } else if entry.peer_announced_capability.len() < PEER_CAPABILITY_DEVICE_CAP {
            entry.peer_announced_capability.push((device.clone(), peer));
        }
    }

    /// What `device` has stated about `use_mlow_codec_v1`, preferring what THIS stanza carried.
    ///
    /// A stanza that carries a `<capability>` is the peer speaking now and always wins, including
    /// when it clears the bit. Only an absent one falls back, and only to the same device: two
    /// devices of one account can sit on opposite sides of a rollout, so another device's statement
    /// is not evidence about this one.
    #[must_use]
    pub fn resolve_peer_capability(
        &self,
        call_id: &str,
        device: &Jid,
        stated: crate::stanza::call::CapabilityBit,
    ) -> crate::stanza::call::CapabilityBit {
        use crate::stanza::call::CapabilityBit;

        if stated != CapabilityBit::Unknown {
            return stated;
        }
        self.active_calls()
            .get(call_id)
            .and_then(|entry| {
                entry
                    .peer_announced_capability
                    .iter()
                    .find(|(known, _)| known == device)
                    .map(|(_, bit)| *bit)
            })
            .unwrap_or(CapabilityBit::Unknown)
    }

    /// The audio codec a peer's `<capability>` selects for a live call, or `None` when the
    /// negotiated choice already stands.
    ///
    /// The gate is mutual: MLow survives only if we asked for it **and** the peer announced it. A
    /// peer that announced nothing changes nothing, which is what the official client does with a
    /// participant that sent no blob.
    pub fn peer_selected_audio_codec(
        &self,
        call_id: &str,
        peer: crate::stanza::call::CapabilityBit,
    ) -> Option<crate::voip_control::MediaAudioCodec> {
        use crate::voip_control::MediaAudioCodec as AudioCodec;

        let format = self
            .active_calls()
            .get(call_id)
            .and_then(|entry| entry.session.audio_format)?;
        // What the capability gates is MLOW's CONTAINER, not the codec inside it: the escape
        // profile carries standard Opus in MLOW's framing, so a peer that cleared the bit cannot
        // parse it either. Keyed on the codec, an escape call would sail past this check and put a
        // rewritten TOC on the wire for a peer that registered native Opus on the same payload type.
        let local_mlow = format.rtp_profile == crate::voip_control::MediaAudioRtpProfile::Mlow;
        let effective_mlow = crate::stanza::call::mlow_after_peer_capability(local_mlow, peer);
        (effective_mlow != local_mlow).then_some(if effective_mlow {
            AudioCodec::Mlow
        } else {
            AudioCodec::Opus
        })
    }

    /// Caller side: deliver what the callee's `<accept>` taught us — the answering device's LID and
    /// the codec its capability selects — so the drive loop applies both before media flows.
    ///
    /// One-shot: the sender is TAKEN, so a duplicate or late `<accept>` from another device is a
    /// no-op (first answerer wins, matching WA Web). Silently ignored when absent (no engine yet, an
    /// incoming call, or the call is torn down).
    pub fn send_rekey(&self, call_id: &str, answer: crate::voip_control::control::PeerAnswer) {
        let media = self
            .active_calls()
            .get(call_id)
            .and_then(|e| e.media.clone());
        if let Some(media) = media {
            media.submit(MediaCommand::RekeyRecv {
                answering_lid: answer.answering_lid,
                audio_codec: answer.audio_codec,
            });
        }
    }

    /// Commit a verified direct outgoing answer against its original generation. Identities must
    /// already be canonicalized using the client's trusted PN/LID mapping. The captured media
    /// belongs to this generation, so a replacement racing delivery never receives these keys.
    /// Competing answers wait for the backend's verdict: refusal leaves the next answer eligible.
    pub async fn accept_direct_if_current(
        &self,
        call_id: &str,
        generation: u64,
        creator: &Jid,
        device: Jid,
        answer: crate::voip_control::control::PeerAnswer,
    ) -> bool {
        if answer.answering_lid != device.to_string() {
            return false;
        }
        let Some(transition) = self.group_transition_lock(call_id, generation) else {
            return false;
        };
        let _transition = transition.lock().await;
        let eligible = |entry: &CallEntry| {
            entry.generation == generation
                && !entry.is_group_call
                && entry.session.phase() != CallPhase::Ended
                && entry.session.direction == crate::voip_control::CallDirection::Outgoing
                && entry.session.call_creator.to_non_ad() == creator.to_non_ad()
                && entry.session.peer_jid.to_non_ad() == device.to_non_ad()
                && entry.session.answering_device.is_none()
        };
        let media = {
            let map = self.active_calls();
            let Some(entry) = map.get(call_id).filter(|entry| eligible(entry)) else {
                return false;
            };
            entry.media.clone()
        };
        // External implementations may read the registry here. Never call them under its mutex,
        // or expose a provisional winner that would discard contenders if this submit refuses.
        let delivered = media.is_some_and(|media| {
            media.submit(MediaCommand::RekeyRecv {
                answering_lid: answer.answering_lid,
                audio_codec: answer.audio_codec,
            })
        });
        if !delivered {
            return false;
        }
        let mut map = self.active_calls();
        let Some(entry) = map.get_mut(call_id).filter(|entry| eligible(entry)) else {
            return false;
        };
        entry.session.answering_device = Some(device);
        let _ = entry.session.transition_to(CallPhase::Connecting);
        true
    }

    /// Caller side: record the callee device that answered (the inbound `<accept>`'s `call.from`), so a
    /// later `<terminate>` can target it instead of the bare peer the offer rang. Set-once -- the first
    /// answerer wins, matching the rekey and WA Web's accepted-elsewhere handling. No-op if the call is
    /// unknown or a device was already recorded.
    pub fn set_answering_device(&self, call_id: &str, device: Jid) {
        if let Some(entry) = self.active_calls().get_mut(call_id)
            && entry.session.answering_device.is_none()
        {
            entry.session.answering_device = Some(device);
        }
    }

    /// The callee device that answered the call registered under `generation`, if one has, for
    /// addressing a `<terminate>`. Generation-guarded so a stale handle (superseded by a same-call-id
    /// replacement) can't read the newer call's device; it falls back to its own bare peer instead.
    pub fn answering_device_if_current(&self, call_id: &str, generation: u64) -> Option<Jid> {
        self.active_calls()
            .get(call_id)
            .filter(|e| e.generation == generation)
            .and_then(|e| e.session.answering_device.clone())
    }

    /// The current generation token registered under `call_id`, or `None` if unknown. Lets a caller
    /// confirm its registration still owns the call (not superseded/removed) before attaching to it.
    pub fn generation_of(&self, call_id: &str) -> Option<u64> {
        self.active_calls().get(call_id).map(|e| e.generation)
    }

    pub fn phase(&self, call_id: &str) -> Option<CallPhase> {
        self.active_calls().get(call_id).map(|e| e.session.phase())
    }

    /// Read phase only while `generation` still owns this call-id.
    pub fn phase_if_current(&self, call_id: &str, generation: u64) -> Option<CallPhase> {
        self.active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == generation)
            .map(|entry| entry.session.phase())
    }

    /// Advance a call's phase; returns false if the call is unknown or the transition is illegal.
    pub fn transition(&self, call_id: &str, next: CallPhase) -> bool {
        self.active_calls()
            .get_mut(call_id)
            .is_some_and(|e| e.session.transition_to(next))
    }

    /// Advance a call phase only while `generation` still owns this call-id.
    pub fn transition_if_current(&self, call_id: &str, generation: u64, next: CallPhase) -> bool {
        self.active_calls()
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
            .is_some_and(|entry| entry.session.transition_to(next))
    }

    /// Commit accepted direct media readiness. A stale engine or a call promoted to a group
    /// cannot activate a replacement or borrow a direct call's readiness.
    pub fn direct_media_connected_if_current(&self, call_id: &str, generation: u64) -> bool {
        self.active_calls()
            .get_mut(call_id)
            .filter(|entry| {
                entry.generation == generation && !entry.is_group_call && !entry.is_call_link
            })
            .is_some_and(|entry| {
                if !entry.session.transition_to(CallPhase::Active) {
                    return false;
                }
                entry.direct_media_connected = true;
                true
            })
    }

    /// Whether this current direct generation has reached accepted media readiness.
    /// This is retained state, independent of delivery into the public event queue.
    pub fn media_connected_if_current(&self, call_id: &str, generation: u64) -> bool {
        self.active_calls().get(call_id).is_some_and(|entry| {
            entry.generation == generation
                && !entry.is_group_call
                && !entry.is_call_link
                && !entry.session.is_ended()
                && entry.direct_media_connected
        })
    }

    /// A weak, generation-scoped callback for the neutral backend's opening context.
    pub fn direct_media_connected_hook(
        self: &Arc<Self>,
        key: MediaSessionKey,
    ) -> super::MediaConnectedHook {
        let registry = Arc::downgrade(self);
        Box::new(move || {
            registry.upgrade().is_some_and(|registry| {
                registry.direct_media_connected_if_current(&key.call_id, key.generation)
            })
        })
    }

    /// Read a clone of a call's session snapshot.
    pub fn snapshot(&self, call_id: &str) -> Option<CallSession> {
        self.active_calls().get(call_id).map(|e| e.session.clone())
    }

    /// Read a call session only when `generation` still owns this call-id.
    pub fn snapshot_if_current(&self, call_id: &str, generation: u64) -> Option<CallSession> {
        self.active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == generation)
            .map(|entry| entry.session.clone())
    }

    /// Take an outgoing call's sibling-dismiss targets: `(call_creator, rung_device_jids)`, leaving
    /// the session's `ring_devices` empty so a duplicate accept/reject can't re-dismiss. Returns
    /// `None` when the call is unknown or has no devices to dismiss (already taken, single-device, or
    /// incoming). The device list is consumed here, but the entry stays -- an accepted call is live.
    /// Each device JID already names its user, so the bare peer is not returned (the dismiss
    /// terminate is addressed per device JID, not to the bare peer).
    pub fn take_dismiss_targets(&self, call_id: &str) -> Option<(Jid, Vec<Jid>)> {
        let mut map = self.active_calls();
        let entry = map.get_mut(call_id)?;
        if entry.session.ring_devices.is_empty() {
            return None;
        }
        let devices = std::mem::take(&mut entry.session.ring_devices);
        Some((entry.session.call_creator.clone(), devices))
    }

    /// Like [`take_dismiss_targets`](Self::take_dismiss_targets), but the list is
    /// taken only while `generation` still owns this call ID, so a replacement
    /// generation's targets cannot be consumed by a stale operation.
    pub fn take_dismiss_targets_if_current(
        &self,
        call_id: &str,
        generation: u64,
    ) -> Option<(Jid, Vec<Jid>)> {
        let mut map = self.active_calls();
        let entry = map
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)?;
        if entry.session.ring_devices.is_empty() {
            return None;
        }
        let devices = std::mem::take(&mut entry.session.ring_devices);
        Some((entry.session.call_creator.clone(), devices))
    }

    pub fn active_count(&self) -> usize {
        self.active_calls().len()
    }

    /// Record an incoming offer as ringing (not yet answered) so a later `<terminate>` for it can be
    /// surfaced as a missed call. Idempotent; the flag is consumed by [`take_ringing`](Self::take_ringing)
    /// on answer or terminate. Do not call for an offline-queued offer: that one is already surfaced
    /// as missed-offline and must not double-fire. This compatibility helper is bounded best-effort:
    /// a new marker is ignored at 256 retained calls or 64 KiB of call IDs. Production dispatchers
    /// use [`admit_incoming_offer`](Self::admit_incoming_offer) and refuse an unadmitted offer.
    pub fn mark_incoming_ringing(&self, call_id: &str) {
        self.try_mark_incoming_ringing(call_id);
    }

    /// Admit an offer marker without allowing unsolicited call IDs to retain unbounded memory.
    /// Duplicates remain admitted at capacity; a new ID never evicts an existing ringing call.
    pub fn try_mark_incoming_ringing(&self, call_id: &str) -> bool {
        self.admit_ringing(call_id, false).is_some()
    }

    /// Admit one offer attempt and return a token that an asynchronous handler can fence against.
    /// A same-ID redelivery supersedes the previous attempt without consuming another slot.
    pub fn admit_incoming_offer(&self, call_id: &str) -> Option<u64> {
        self.admit_ringing(call_id, true)
    }

    /// Admit one offer attempt only while no call with this ID is registered active
    /// and no terminal send for it is in flight.
    /// The check and the marker insertion happen under the same registry locks, so a
    /// registration landing first makes this refuse instead of ringing the call again.
    /// Supersession of a still-unanswered attempt behaves as in
    /// [`admit_incoming_offer`](Self::admit_incoming_offer).
    pub fn admit_incoming_offer_if_inactive(&self, call_id: &str) -> Option<u64> {
        self.admit_ringing_inner(call_id, true, true)
    }

    fn admit_ringing(&self, call_id: &str, replace: bool) -> Option<u64> {
        self.admit_ringing_inner(call_id, replace, false)
    }

    fn admit_ringing_inner(
        &self,
        call_id: &str,
        replace: bool,
        refuse_if_active: bool,
    ) -> Option<u64> {
        let mut ringing = self.ringing_calls();
        if matches!(
            ringing.get(call_id),
            Some(RingingOfferState::TerminalPending(_))
        ) {
            return None;
        }
        if !replace && let Some(RingingOfferState::Ringing(token)) = ringing.get(call_id) {
            return Some(*token);
        }
        let active = refuse_if_active.then(|| self.active_calls());
        if active
            .as_ref()
            .is_some_and(|active| active.contains_key(call_id))
        {
            return None;
        }
        if !Self::ringing_admits(&ringing, call_id) {
            return None;
        }
        let token = self.next_gen.fetch_add(1, Ordering::Relaxed);
        ringing.insert(call_id.to_owned(), RingingOfferState::Ringing(token));
        Some(token)
    }

    fn ringing_admits(ringing: &HashMap<String, RingingOfferState>, call_id: &str) -> bool {
        ringing.contains_key(call_id)
            || (ringing.len() < MAX_RINGING_CALLS
                && call_id.len() <= MAX_RINGING_CALL_ID_BYTES
                && ringing.keys().map(String::len).sum::<usize>()
                    <= MAX_RINGING_CALL_ID_BYTES.saturating_sub(call_id.len()))
    }

    /// Whether this exact offer attempt still owns the ringing marker after an asynchronous wait.
    pub fn is_current_ringing_offer(&self, call_id: &str, token: u64) -> bool {
        matches!(
            self.ringing_calls().get(call_id),
            Some(RingingOfferState::Ringing(existing)) if *existing == token
        )
    }

    /// The token of the offer ringing under `call_id` right now, so a later consumer can take
    /// that offer without taking a same-ID one that started ringing meanwhile.
    #[must_use]
    pub fn ringing_token(&self, call_id: &str) -> Option<u64> {
        match self.ringing_calls().get(call_id) {
            Some(RingingOfferState::Ringing(token)) => Some(*token),
            _ => None,
        }
    }

    /// Whether `generation` is current and was registered by a call-link join.
    #[must_use]
    pub fn is_call_link_if_current(&self, call_id: &str, generation: u64) -> bool {
        self.active_calls()
            .get(call_id)
            .is_some_and(|entry| entry.generation == generation && entry.is_call_link)
    }

    /// Cancel an asynchronous offer attempt without removing a newer same-ID redelivery.
    pub fn take_current_ringing_offer(&self, call_id: &str, token: u64) -> bool {
        let mut ringing = self.ringing_calls();
        if !matches!(
            ringing.get(call_id),
            Some(RingingOfferState::Ringing(existing)) if *existing == token
        ) {
            return false;
        }
        ringing.remove(call_id);
        true
    }

    /// Move the current ringing marker for a terminal send into the terminal-pending
    /// state in the same slot. Admission through
    /// [`admit_incoming_offer_if_inactive`](Self::admit_incoming_offer_if_inactive)
    /// refuses while that state exists, so a redelivery cannot ring again mid-send.
    pub fn take_current_ringing_offer_for_terminal(&self, call_id: &str, token: u64) -> bool {
        let mut ringing = self.ringing_calls();
        let Some(state) = ringing.get_mut(call_id) else {
            return false;
        };
        if *state != RingingOfferState::Ringing(token) {
            return false;
        }
        *state = RingingOfferState::TerminalPending(token);
        true
    }

    /// Settle an in-flight terminal send recorded by
    /// [`take_current_ringing_offer_for_terminal`](Self::take_current_ringing_offer_for_terminal)
    /// by removing its slot. A failed or cancelled send is ambiguous delivery, so
    /// settling never restores the offer. Returns whether the pending state matched.
    pub fn settle_terminal_ringing_offer(&self, call_id: &str, token: u64) -> bool {
        let mut ringing = self.ringing_calls();
        if !matches!(
            ringing.get(call_id),
            Some(RingingOfferState::TerminalPending(existing)) if *existing == token
        ) {
            return false;
        }
        ringing.remove(call_id);
        true
    }

    /// Whether an incoming offer for `call_id` is still ringing. A slot whose
    /// terminal send is in flight is no longer ringing, even though it still
    /// occupies its ringing slot until the send settles.
    pub fn is_ringing(&self, call_id: &str) -> bool {
        matches!(
            self.ringing_calls().get(call_id),
            Some(RingingOfferState::Ringing(_))
        )
    }

    /// Consume the ringing flag for `call_id`, returning whether it was still ringing. True means a
    /// genuine missed call (an unanswered incoming offer the peer gave up on); false means the call
    /// was answered, was outgoing, or was already resolved (so a duplicate `<terminate>` is ended,
    /// never a second missed). One-shot.
    pub fn take_ringing(&self, call_id: &str) -> bool {
        self.ringing_calls().remove(call_id).is_some()
    }

    /// Remove a call, aborting its media task. Returns true if it existed.
    pub fn remove(&self, call_id: &str) -> bool {
        let removed = self.active_calls().remove(call_id);
        // `removed` drops here, after the lock guard: the media-task abort and on_terminal hook run
        // off-lock.
        removed.is_some()
    }

    /// Remove a call only if it is still on `generation` -- the safe self-cleanup for a finishing
    /// media task. A newer same-call-id replacement (different generation) is left untouched, so a
    /// task that ended after being superseded can't reap the live replacement. Returns true if this
    /// generation was the current entry and was removed.
    pub fn remove_if_current(&self, call_id: &str, generation: u64) -> bool {
        self.remove_if_current_with_phase(call_id, generation)
            .is_some()
    }

    /// Publish `event` and remove the call, both only while `generation` still owns this call-id
    /// in `phase`. One registry claim covers the check, the event and the removal, so a phase
    /// change committed just before (an admission out of the waiting room, say) wins over a
    /// terminal decision taken against the old phase. Returns whether the call was removed.
    pub fn end_if_current_in_phase(
        &self,
        call_id: &str,
        generation: u64,
        phase: CallPhase,
        event: CallEvent,
    ) -> bool {
        let removed = {
            let mut map = self.active_calls();
            if !map.get(call_id).is_some_and(|entry| {
                entry.generation == generation && entry.session.phase() == phase
            }) {
                return false;
            }
            map.remove(call_id)
        };
        // Claimed and removed under the lock; published off it, through the removed entry and
        // before that entry drops and closes its stream, so a media session whose `publish` reads
        // the registry cannot deadlock here.
        if let Some(media) = removed.as_ref().and_then(|entry| entry.media.clone()) {
            media.publish(event);
        }
        removed.is_some()
    }

    /// Remove exactly one call generation and return the phase it had at the atomic claim.
    ///
    /// Call-link setup uses the returned phase to distinguish local waiting-room cancellation from
    /// cancellation after server-side admission, which additionally requires a terminal stanza.
    pub fn remove_if_current_with_phase(
        &self,
        call_id: &str,
        generation: u64,
    ) -> Option<CallPhase> {
        let removed = {
            let mut map = self.active_calls();
            if map.get(call_id).is_some_and(|e| e.generation == generation) {
                map.remove(call_id)
            } else {
                None
            }
        };
        // `removed` drops here, off-lock: the media-task abort and on_terminal hook run without the
        // registry mutex held.
        removed.map(|entry| entry.session.phase())
    }

    /// Abort every call's media task and clear the registry. Returns the number cleared.
    /// Call this from your own disconnect/reconnect teardown; it is not wired into the client.
    pub fn abort_all(&self) -> usize {
        self.ringing_calls().clear();
        let drained: Vec<CallEntry> = {
            let mut map = self.active_calls();
            // The relay is gone, so every session ends for the same reason. Set before the entries
            // drop, so `VoipMediaSession::close` receives it instead of the `Local` default.
            for entry in map.values_mut() {
                entry.close_reason = crate::voip_control::MediaCloseReason::RelayDisconnected;
            }
            map.drain().map(|(_, entry)| entry).collect()
        };
        // The connection is gone, so a buffered rekey has no sender left to answer. Cleared after
        // the calls are removed: a cancelled replay restores its controls only under this lock
        // and only for a generation that still exists, so none survive into the next connection.
        self.pending_controls().clear();
        let n = drained.len();
        // `drained` drops here, off-lock: every entry closes its media, aborts its media task and
        // fires on_terminal.
        n
    }

    /// Record why a call generation's media is ending, so the entry's `Drop` hands the reason to
    /// [`VoipMediaSession::close`]. Generation-guarded and ignored for an unknown call.
    /// Where the terminates for this generation go, and the call's creator, chosen as hangup
    /// chooses them: the `@call` JID of a group or call-link call (including a 1:1 call promoted
    /// to one); otherwise the device that answered; before an answer, every device the offer
    /// rang, since the server does not fan a terminate out; else the peer the offer named.
    /// `None` once the generation is gone.
    pub fn terminate_targets_if_current(
        &self,
        call_id: &str,
        generation: u64,
    ) -> Option<(Vec<Jid>, Jid)> {
        self.active_calls()
            .get(call_id)
            .filter(|entry| entry.generation == generation)
            .map(|entry| {
                let targets = if entry.is_group_call || entry.group.is_some() {
                    vec![Jid::new(call_id, wacore_binary::Server::Call)]
                } else if let Some(device) = entry.session.answering_device.clone() {
                    vec![device]
                } else if !entry.session.ring_devices.is_empty() {
                    entry.session.ring_devices.clone()
                } else {
                    vec![entry.session.peer_jid.clone()]
                };
                (targets, entry.session.call_creator.clone())
            })
    }

    pub fn set_close_reason(
        &self,
        call_id: &str,
        generation: u64,
        reason: crate::voip_control::MediaCloseReason,
    ) {
        if let Some(entry) = self
            .active_calls()
            .get_mut(call_id)
            .filter(|entry| entry.generation == generation)
        {
            entry.close_reason = reason;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::group_call::{
        CallLinkMedia, GroupCallDevice, GroupCallEncRekey, GroupCallParticipant, GroupCallRelay,
        GroupCallRelayEndpoint, GroupCallUpdate, ScreenShareState, WaitingRoom,
    };
    use crate::voip_control::control::GroupRawEpoch;
    use crate::voip_control::control::video_control_channel;
    use futures::FutureExt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore_binary::{Jid, Server};

    fn session(id: &str) -> CallSession {
        CallSession::new_outgoing(
            id,
            Jid::new("222222222222222", Server::Lid),
            Jid::new("111111111111111", Server::Lid),
        )
    }

    #[test]
    fn a_fake_backend_drives_the_whole_vertical_slice_through_the_contract() {
        use crate::voip_control::fake_backend::FakeMediaBackend;
        use crate::voip_control::{MediaCommand, MediaGroupEpoch, MediaSessionKey};

        // The architectural gate: reserve through the injected backend, then drive commands, stats,
        // group roster/epoch and close without the registry ever naming the engine. If this test
        // needed `ResidentMediaSession`, `as_any` or a downcast, the seam would not be neutral.
        let backend = Arc::new(FakeMediaBackend::new());
        let registry = CallRegistry::with_backend(backend.clone());

        let generation = registry.insert(session("FAKE-CALL"));
        let key = MediaSessionKey {
            call_id: "FAKE-CALL".to_string(),
            generation,
        };
        let media = backend
            .session(&key)
            .expect("the backend reserved a session for this generation");

        // Pre-attach command: the key existed from reservation, so this lands on the right session.
        assert!(registry.send_group_epoch_if_current("FAKE-CALL", generation, 5, vec![1, 2, 3]));

        // Stats flow through the seam, set by the backend.
        let stats = wacore::voip_control::MediaStats::builder()
            .rtp_received(11)
            .audio_frames_decoded(7)
            .build();
        media.set_stats(stats);
        assert_eq!(
            registry.media_stats("FAKE-CALL", generation).rtp_received,
            11
        );
        assert_eq!(
            registry
                .media_stats("FAKE-CALL", generation)
                .audio_frames_decoded,
            7
        );

        // A roster and a decrypted epoch delivered through the neutral path.
        assert!(registry.send_group_update_if_current("FAKE-CALL", generation, group_update(1)));
        assert!(registry.send_group_epoch_if_current("FAKE-CALL", generation, 6, vec![4, 5, 6]));

        // The session publishes a media event on its own subscription, proving the neutral event
        // stream works end to end without the engine.
        let events = media.subscribe();
        assert!(media.publish(crate::voip_control::MediaEvent::RelayAllocated));
        assert_eq!(
            events.try_recv(),
            Ok(crate::voip_control::MediaEvent::RelayAllocated),
            "a backend event reaches a subscriber"
        );

        // Close ends this generation's media.
        registry.remove_if_current("FAKE-CALL", generation);

        let record = media.record();
        assert!(
            record
                .commands
                .iter()
                .any(|(c, _)| matches!(c, MediaCommand::ApplyGroupUpdate(_))),
            "the roster reached the neutral session"
        );
        assert!(
            record
                .commands
                .iter()
                .any(|(c, _)| matches!(c, MediaCommand::ApplyGroupEpoch { .. })),
            "the decrypted epoch reached the neutral session"
        );
        assert_eq!(
            record.closed,
            Some(crate::voip_control::MediaCloseReason::Local),
            "close reached the neutral session"
        );
        // The group epoch is erased by `MediaGroupEpoch` on drop; assert we built a neutral one.
        let _ = MediaGroupEpoch::new(vec![0; 32]);
    }

    #[tokio::test]
    async fn a_backend_open_is_a_real_lifecycle_step() {
        use crate::voip_control::fake_backend::FakeMediaBackend;
        use crate::voip_control::{MediaSessionKey, MediaSessionSpec, MediaSetupError};

        // `open` is a real operation on the backend: a spec it refuses comes back as its typed
        // error, and the same call on a permissive backend succeeds. No engine, no registry types.
        let refusing = FakeMediaBackend::refusing();
        let accepting = FakeMediaBackend::new();
        // Built twice rather than cloned: `MediaSessionSpec` is not `Clone`, so a spec is
        // consumed by exactly one `open`.
        let spec = || {
            MediaSessionSpec::builder()
                .key(MediaSessionKey {
                    call_id: "OPEN-CALL".to_string(),
                    generation: 1,
                })
                .direction(crate::voip_control::CallDirection::Outgoing)
                .self_lid("1:0@lid".into())
                .peer_lid("2:0@lid".into())
                .call_key(vec![0u8; 32])
                .ssrc(1)
                .audio(
                    crate::voip_control::MediaAudioSpec::builder()
                        .format(crate::voip_control::MediaAudioFormat::MLOW_16KHZ_60MS)
                        .io(crate::voip_control::MediaAudioIo::Pcm)
                        .build(),
                )
                .relay_token(vec![])
                .auth_token(vec![])
                .relay_ip("127.0.0.1".into())
                .relay_port(3478)
                .integrity_key(vec![])
                .warp_mi_tag_len(4)
                .enable_media(false)
                .enable_video(false)
                .enable_sframe(false)
                .build()
        };
        assert!(matches!(
            refusing
                .open(spec(), crate::voip_control::MediaOpenContext::for_test())
                .await,
            Err(MediaSetupError::Backend(_))
        ));
        assert!(
            accepting
                .open(spec(), crate::voip_control::MediaOpenContext::for_test())
                .await
                .is_ok()
        );
    }

    #[test]
    fn a_generation_aba_replacement_does_not_cross_sessions() {
        use crate::voip_control::fake_backend::FakeMediaBackend;
        use crate::voip_control::{MediaCommand, MediaSessionKey};

        // ABA: call_id X gen 10, then call_id X gen 11. A late command carrying gen 10 must not
        // reach gen 11's session, and vice versa.
        let backend = Arc::new(FakeMediaBackend::new());
        let registry = CallRegistry::with_backend(backend.clone());

        let generation_10 = registry.insert(session("X"));
        let old = backend
            .session(&MediaSessionKey {
                call_id: "X".to_string(),
                generation: generation_10,
            })
            .expect("gen 10 reserved");

        // Re-registering the same call-id supersedes gen 10.
        let generation_11 = registry.insert(session("X"));
        assert_ne!(generation_10, generation_11);
        let new = backend
            .session(&MediaSessionKey {
                call_id: "X".to_string(),
                generation: generation_11,
            })
            .expect("gen 11 reserved");

        // A late epoch for gen 10 is refused; the live generation accepts its own.
        assert!(!registry.send_group_epoch_if_current("X", generation_10, 1, vec![9]));
        assert!(registry.send_group_epoch_if_current("X", generation_11, 2, vec![8]));

        let old_record = old.record();
        let new_record = new.record();
        assert!(
            !old_record
                .commands
                .iter()
                .any(|(c, _)| matches!(c, MediaCommand::ApplyGroupEpoch { .. })),
            "a superseded generation must not receive commands"
        );
        assert!(
            new_record
                .commands
                .iter()
                .any(|(c, _)| matches!(c, MediaCommand::ApplyGroupEpoch { .. })),
            "the live generation receives its own command"
        );
    }

    #[test]
    fn dropping_a_call_closes_its_session_through_the_seam() {
        use crate::voip_control::fake_backend::FakeMediaBackend;
        use crate::voip_control::{MediaCloseReason, MediaSessionKey};

        // Gate 6: `close()` really ends the media. The registry never names the backend's session
        // type; it drops the entry and the session observes the call.
        let backend = Arc::new(FakeMediaBackend::new());
        let registry = CallRegistry::with_backend(backend.clone());
        let generation = registry.insert(session("CLOSE-CALL"));
        let media = backend
            .session(&MediaSessionKey {
                call_id: "CLOSE-CALL".to_string(),
                generation,
            })
            .expect("reserved");

        // A disconnect records the reason before the entries drop.
        assert_eq!(registry.abort_all(), 1);
        assert_eq!(
            media.record().closed,
            Some(MediaCloseReason::RelayDisconnected)
        );
    }

    #[test]
    fn a_superseded_generation_is_closed_with_the_local_reason() {
        use crate::voip_control::fake_backend::FakeMediaBackend;
        use crate::voip_control::{MediaCloseReason, MediaSessionKey};

        let backend = Arc::new(FakeMediaBackend::new());
        let registry = CallRegistry::with_backend(backend.clone());
        let first = registry.insert(session("X"));
        let first_media = backend
            .session(&MediaSessionKey {
                call_id: "X".to_string(),
                generation: first,
            })
            .expect("reserved");

        // Replacing the same call-id drops the old entry, which closes its session.
        let _second = registry.insert(session("X"));
        assert_eq!(first_media.record().closed, Some(MediaCloseReason::Local));
    }

    #[test]
    fn a_recorded_failure_reason_reaches_the_closed_session() {
        use crate::voip_control::fake_backend::FakeMediaBackend;
        use crate::voip_control::{MediaCloseReason, MediaSessionKey};

        // A setup or send failure must reach the backend as its own reason, not as the `Local`
        // default a plain hangup carries, or a foreign backend cannot tell a broken call from an
        // ended one. `set_close_reason` is the control plane's record; the entry's `Drop` delivers it.
        let backend = Arc::new(FakeMediaBackend::new());
        let registry = CallRegistry::with_backend(backend.clone());
        let generation = registry.insert(session("FAIL-CALL"));
        let media = backend
            .session(&MediaSessionKey {
                call_id: "FAIL-CALL".to_string(),
                generation,
            })
            .expect("reserved");

        registry.set_close_reason(
            "FAIL-CALL",
            generation,
            MediaCloseReason::SendFailed("sctp write failed".to_string()),
        );
        assert!(registry.remove_if_current("FAIL-CALL", generation));
        assert_eq!(
            media.record().closed,
            Some(MediaCloseReason::SendFailed(
                "sctp write failed".to_string()
            )),
            "the failure reason reaches close, not Local"
        );
    }

    #[test]
    fn a_stale_generation_close_reason_is_ignored() {
        use crate::voip_control::fake_backend::FakeMediaBackend;
        use crate::voip_control::{MediaCloseReason, MediaSessionKey};

        // The reason is generation-guarded: a late failure from a superseded generation must not
        // relabel the live one's close.
        let backend = Arc::new(FakeMediaBackend::new());
        let registry = CallRegistry::with_backend(backend.clone());
        let old = registry.insert(session("GEN"));
        let live = registry.insert(session("GEN"));
        let live_media = backend
            .session(&MediaSessionKey {
                call_id: "GEN".to_string(),
                generation: live,
            })
            .expect("reserved");

        registry.set_close_reason(
            "GEN",
            old,
            MediaCloseReason::SendFailed("stale".to_string()),
        );
        assert!(registry.remove_if_current("GEN", live));
        assert_eq!(live_media.record().closed, Some(MediaCloseReason::Local));
    }

    fn group_update(transaction_id: u32) -> GroupCallUpdate {
        GroupCallUpdate {
            call_id: "GROUP-CALL".to_string(),
            call_creator: Jid::new("111111111111111", Server::Lid),
            group_jid: None,
            transaction_id,
            media: "audio".to_string(),
            connected_limit: 32,
            joinable: true,
            av_upgradable: true,
            rekey_requested: false,
            participants: Vec::new(),
            relay: None,
        }
    }

    fn initial_group_update(call_id: &str, stanza_id: &str, sender: Jid) -> IncomingCall {
        let mut update = group_update(1);
        update.call_id = call_id.to_string();
        IncomingCall::new_for_test(
            sender,
            stanza_id.to_string(),
            crate::time::from_secs(1).expect("valid timestamp"),
            CallAction::GroupUpdate {
                update: Box::new(update),
            },
        )
    }

    fn initial_group_rekey(
        call_id: &str,
        stanza_id: &str,
        sender: Jid,
        ciphertext_len: usize,
    ) -> IncomingCall {
        IncomingCall::new_for_test(
            sender,
            stanza_id.to_string(),
            crate::time::from_secs(1).expect("valid timestamp"),
            CallAction::EncRekey {
                rekey: Box::new(
                    GroupCallEncRekey::builder()
                        .call_id(call_id.to_string())
                        .call_creator(Jid::new("111111111111111", Server::Lid))
                        .transaction_id(1)
                        .key_generation(1)
                        .encryption_type("msg".to_string())
                        .encryption_version(2)
                        .ciphertext(vec![7; ciphertext_len])
                        .build(),
                ),
            },
        )
    }

    #[test]
    fn initial_group_control_buffer_is_authenticated_bounded_and_drained_by_identity() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        assert!(!reg.buffer_initial_group_control(initial_group_update(
            "UNAUTHORIZED",
            "UNAUTHORIZED-STANZA",
            Jid::new("999999999999999", Server::Lid),
        )));

        for index in 0..MAX_PENDING_INITIAL_GROUP_CONTROLS {
            assert!(reg.buffer_initial_group_control(initial_group_update(
                &format!("GROUP-{index}"),
                &format!("STANZA-{index}"),
                creator.clone().with_device(1),
            )));
        }
        assert_eq!(
            reg.memory_stats().entries,
            MAX_PENDING_INITIAL_GROUP_CONTROLS as u64,
            "fabricated call IDs must not grow the pending-control buffer without bound"
        );
        assert!(
            !reg.buffer_initial_group_control(initial_group_update(
                "OVER-CAPACITY",
                "OVER-CAPACITY-STANZA",
                creator.clone().with_device(1),
            )),
            "a new prospective identity cannot evict an already-retained call"
        );
        assert!(reg.buffer_initial_group_control(initial_group_update(
            "GROUP-0",
            "REPLACEMENT-STANZA",
            creator.clone().with_device(1),
        )));
        let latest = reg.take_initial_group_controls("GROUP-0", &creator);
        assert_eq!(latest.len(), 1, "only the same identity may evict itself");
        assert_eq!(
            latest[0].stanza_id, "REPLACEMENT-STANZA",
            "same-identity replacement should retain the newest control"
        );
        reg.abort_all();
        assert_eq!(reg.memory_stats().entries, 0);
    }

    #[test]
    fn initial_group_control_buffer_preserves_update_and_epoch_order() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        assert!(reg.buffer_initial_group_control(initial_group_update(
            "GROUP-CALL",
            "UPDATE",
            creator.clone().with_device(1),
        )));
        assert!(
            reg.buffer_initial_group_control(IncomingCall::new_for_test(
                creator.clone().with_device(1),
                "EPOCH".to_string(),
                crate::time::from_secs(2).expect("valid timestamp"),
                CallAction::EncRekey {
                    rekey: Box::new(
                        GroupCallEncRekey::builder()
                            .call_id("GROUP-CALL".to_string())
                            .call_creator(creator.clone())
                            .transaction_id(2)
                            .key_generation(1)
                            .encryption_type("msg".to_string())
                            .encryption_version(2)
                            .ciphertext(vec![7; 32])
                            .build(),
                    ),
                },
            ))
        );

        let drained = reg.take_initial_group_controls("GROUP-CALL", &creator);
        assert_eq!(drained.len(), 2);
        assert!(matches!(drained[0].action, CallAction::GroupUpdate { .. }));
        assert!(matches!(drained[1].action, CallAction::EncRekey { .. }));
    }

    #[test]
    fn initial_group_control_buffer_is_bounded_by_retained_bytes() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let chunk = MAX_PENDING_INITIAL_GROUP_CONTROL_BYTES / 3;
        let mut accepted = 0;
        for index in 0..4 {
            accepted += usize::from(reg.buffer_initial_group_control(initial_group_rekey(
                &format!("GROUP-{index}"),
                &format!("EPOCH-{index}"),
                creator.clone().with_device(1),
                chunk,
            )));
        }
        let stats = reg.memory_stats();
        assert!(accepted < 4, "the byte cap must reject excess identities");
        assert!(
            stats.bytes <= MAX_PENDING_INITIAL_GROUP_CONTROL_BYTES as u64,
            "retained bootstrap controls must stay within the aggregate byte budget"
        );
        assert!(
            !reg.take_initial_group_controls("GROUP-0", &creator)
                .is_empty(),
            "byte pressure from unrelated identities must preserve the first control"
        );

        assert!(
            !reg.buffer_initial_group_control(initial_group_rekey(
                "OVERSIZED",
                "OVERSIZED-EPOCH",
                creator.with_device(1),
                MAX_PENDING_INITIAL_GROUP_CONTROL_BYTES,
            )),
            "one oversized control cannot consume the entire bootstrap budget"
        );
    }

    #[test]
    fn unrelated_pre_offer_controls_cannot_evict_a_retained_epoch() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        assert!(reg.buffer_initial_group_control(initial_group_rekey(
            "PROTECTED-GROUP",
            "PROTECTED-EPOCH",
            creator.clone().with_device(1),
            32,
        )));
        for index in 1..MAX_PENDING_INITIAL_GROUP_CONTROLS {
            assert!(reg.buffer_initial_group_control(initial_group_update(
                &format!("UNRELATED-GROUP-{index}"),
                &format!("UNRELATED-STANZA-{index}"),
                creator.clone().with_device(1),
            )));
        }
        assert!(
            !reg.buffer_initial_group_control(initial_group_update(
                "OVERFLOW-GROUP",
                "OVERFLOW-STANZA",
                creator.clone().with_device(1),
            )),
            "a new identity must be dropped once the global bound is occupied"
        );

        let retained = reg.take_initial_group_controls("PROTECTED-GROUP", &creator);
        assert_eq!(retained.len(), 1);
        assert!(matches!(retained[0].action, CallAction::EncRekey { .. }));
    }

    #[test]
    fn expired_pre_offer_controls_release_capacity_for_new_identity() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        for index in 0..MAX_PENDING_INITIAL_GROUP_CONTROLS {
            assert!(reg.buffer_initial_group_control(initial_group_update(
                &format!("STALE-GROUP-{index}"),
                &format!("STALE-STANZA-{index}"),
                creator.clone().with_device(1),
            )));
        }
        reg.pending_controls()
            .front_mut()
            .expect("one retained control")
            .expires_at = crate::time::Instant::ZERO;

        assert!(reg.buffer_initial_group_control(initial_group_update(
            "LEGITIMATE-GROUP",
            "LEGITIMATE-STANZA",
            creator.clone().with_device(1),
        )));
        assert!(
            reg.take_initial_group_controls("STALE-GROUP-0", &creator)
                .is_empty(),
            "expired reservations must be removed before capacity is evaluated"
        );
        assert_eq!(
            reg.take_initial_group_controls("LEGITIMATE-GROUP", &creator)
                .len(),
            1
        );
    }

    // An enc_rekey is answered with a receipt, never acked, so a buffered one that expires or is
    // replaced before its offer registers must be handed back for its receipt, and it stays in the
    // memory report until then.
    #[test]
    fn a_handed_back_control_keeps_its_original_deadline() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        assert!(reg.buffer_initial_group_control(initial_group_rekey(
            "HANDBACK-GROUP",
            "HANDBACK-EPOCH",
            creator.clone().with_device(1),
            32,
        )));
        let (drained, discarded) = reg.take_initial_group_controls_with_deadlines(
            "HANDBACK-GROUP",
            &creator,
            crate::time::Instant::now,
        );
        assert!(discarded.is_empty());
        let deadline = drained[0].1;
        reg.restore_initial_group_controls(drained);
        assert_eq!(
            reg.pending_controls()
                .iter()
                .map(|queued| queued.expires_at)
                .collect::<Vec<_>>(),
            [deadline],
            "a cancelled replay must not extend the control's life"
        );
        let swept = reg.take_expired_initial_rekeys_with_now(|| deadline);
        assert_eq!(
            swept
                .iter()
                .map(|call| call.stanza_id.as_str())
                .collect::<Vec<_>>(),
            ["HANDBACK-EPOCH"],
            "past its first deadline the returned rekey is answered, not replayed"
        );
    }

    #[test]
    fn expired_or_replaced_pre_offer_rekeys_are_handed_back_for_a_receipt() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        assert!(reg.buffer_initial_group_control(initial_group_rekey(
            "EXPIRED-GROUP",
            "EXPIRED-EPOCH",
            creator.clone().with_device(1),
            32,
        )));
        assert!(reg.buffer_initial_group_control(initial_group_update(
            "EXPIRED-GROUP",
            "EXPIRED-UPDATE",
            creator.clone().with_device(1),
        )));
        assert!(reg.has_pending_initial_rekeys());
        for queued in reg.pending_controls().iter_mut() {
            queued.expires_at = crate::time::Instant::ZERO;
        }
        assert_eq!(
            reg.memory_stats().entries,
            2,
            "expired controls are still retained until they are handed back"
        );
        let (matched, discarded) = reg.take_initial_group_controls_reporting_discards(
            "EXPIRED-GROUP",
            &creator,
            crate::time::Instant::now,
        );
        assert!(matched.is_empty());
        assert_eq!(
            discarded
                .iter()
                .map(|call| call.stanza_id.as_str())
                .collect::<Vec<_>>(),
            ["EXPIRED-EPOCH"],
            "only the expired enc_rekey owes a receipt"
        );
        assert!(!reg.has_pending_initial_rekeys());
        assert_eq!(reg.memory_stats().entries, 0);

        // The sweeper hands back an expired rekey that no later stanza touches.
        assert!(reg.buffer_initial_group_control(initial_group_rekey(
            "SWEPT-GROUP",
            "SWEPT-EPOCH",
            creator.clone().with_device(1),
            32,
        )));
        assert!(
            reg.take_expired_initial_rekeys_with_now(crate::time::Instant::now)
                .is_empty()
        );
        for queued in reg.pending_controls().iter_mut() {
            queued.expires_at = crate::time::Instant::ZERO;
        }
        let swept = reg.take_expired_initial_rekeys_with_now(crate::time::Instant::now);
        assert_eq!(swept.len(), 1);
        assert_eq!(swept[0].stanza_id, "SWEPT-EPOCH");
        assert!(reg.claim_initial_rekey_sweep());
        assert!(!reg.claim_initial_rekey_sweep(), "one sweeper at a time");
        reg.release_initial_rekey_sweep();
        assert!(reg.claim_initial_rekey_sweep());

        // A same-identity control that needs the room evicts the older epoch.
        let big = MAX_PENDING_INITIAL_GROUP_CONTROL_BYTES / 2 + 1;
        assert!(
            pending_initial_group_control_retained_bytes(&initial_group_rekey(
                "EVICTED-GROUP",
                "PROBE",
                creator.clone().with_device(1),
                big,
            )) <= MAX_PENDING_INITIAL_GROUP_CONTROL_BYTES
        );
        assert!(reg.buffer_initial_group_control(initial_group_rekey(
            "EVICTED-GROUP",
            "OLD-EPOCH",
            creator.clone().with_device(1),
            big,
        )));
        let (buffered, evicted) = reg.buffer_initial_group_control_reporting_discards(
            initial_group_rekey(
                "EVICTED-GROUP",
                "NEW-EPOCH",
                creator.clone().with_device(1),
                big,
            ),
            crate::time::Instant::now,
        );
        assert!(buffered);
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].stanza_id, "OLD-EPOCH");
    }

    fn group_relay(transaction_id: u32) -> GroupCallRelay {
        GroupCallRelay::builder()
            .transaction_id(transaction_id)
            .self_pid(1)
            .uuid("TEST-RELAY".to_string())
            .participant_uuid("TEST-PARTICIPANT".to_string())
            .attribute_padding(false)
            .warp_mi_tag_len(4)
            .key(vec![7; 32])
            .tokens(vec![vec![9; 16]])
            .endpoints(vec![GroupCallRelayEndpoint {
                relay_id: 1,
                token_id: 0,
                auth_token_id: 0,
                relay_name: "test-relay".to_string(),
                domain_name: None,
                rtt_ms: None,
                is_fna: false,
                address: Vec::new(),
                ipv4: Some("203.0.113.7".to_string()),
                port: Some(3478),
            }])
            .build()
    }

    #[test]
    fn relay_only_adoption_preserves_pending_direct_video_request() {
        let reg = CallRegistry::new();
        let mut initial = group_update(15);
        initial.media = "video".to_string();
        let mut session = session("GROUP-CALL");
        session.group = Some(initial);
        let generation = reg.insert_group_checked(session).expect("group");
        let epoch = reg
            .begin_local_video_request("GROUP-CALL", generation)
            .unwrap();

        let mut older = group_update(13);
        older.relay = Some(group_relay(1));
        let (applied, roster) = reg.apply_group_update_if_current_with_roster(older, generation);
        assert_eq!(applied, GroupStateApply::Applied);
        assert!(roster.is_none());
        assert!(reg.end_local_video_request("GROUP-CALL", generation, epoch));
    }

    #[test]
    fn fresh_group_commit_exposes_only_pid_stabilized_rekey_rosters() {
        let reg = CallRegistry::new();
        let mut initial = group_update(15);
        initial.media = "video".to_string();
        initial.participants = vec![crate::types::group_call::GroupCallParticipant {
            jid: Jid::new("100001", Server::Lid),
            pn: None,
            state: Some("connected".to_string()),
            participant_type: None,
            error: None,
            devices: vec![crate::types::group_call::GroupCallDevice {
                jid: Jid::new("100001", Server::Lid).with_device(1),
                platform: None,
                pid: Some(0),
                capability_version: None,
                capability: Vec::new(),
            }],
        }];
        let mut session = CallSession::new_outgoing(
            &initial.call_id,
            Jid::new(&initial.call_id, Server::Call),
            initial.call_creator.clone(),
        );
        session.is_video = true;
        session.group = Some(initial.clone());
        let generation = reg.insert_group_checked(session).expect("group");
        let mut older = group_update(13);
        older.rekey_requested = true;
        older.relay = Some(group_relay(1));
        let (applied, roster) = reg.apply_group_update_if_current_with_roster(older, generation);
        assert_eq!(applied, GroupStateApply::Applied);
        assert!(
            roster.is_none(),
            "relay-only adoption cannot request a new key epoch"
        );
        assert!(
            reg.snapshot_if_current(&initial.call_id, generation)
                .unwrap()
                .is_video,
            "an old relay-carrying audio roster cannot downgrade committed video"
        );
        let mut next = initial;
        next.transaction_id = 16;
        next.rekey_requested = true;
        next.participants[0].devices[0].pid = None;
        let (applied, roster) = reg.apply_group_update_if_current_with_roster(next, generation);
        assert_eq!(applied, GroupStateApply::Applied);
        let committed = roster.expect("fresh committed roster");
        assert_eq!(
            committed.transaction_id, 16,
            "never substitute a key transaction"
        );
        assert!(committed.rekey_requested);
        assert_eq!(committed.participants[0].devices[0].pid, Some(0));
        assert_eq!(
            committed.participants[0].devices[0].jid,
            Jid::new("100001", Server::Lid).with_device(1),
            "crypto namespace stays authoritative"
        );
    }

    #[test]
    fn an_unpresented_group_offer_is_released_by_its_last_delivery_only() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let incoming = || {
            let mut session =
                CallSession::new_incoming("GROUP-CALL", creator.clone(), creator.clone());
            session.group = Some(group_update(1));
            session
        };
        let first = reg
            .admit_ringing_group_offer(incoming())
            .expect("valid group snapshot")
            .expect("first delivery registers");
        assert!(!first.joined_in_flight);
        let redelivery = reg
            .admit_ringing_group_offer(incoming())
            .expect("valid group snapshot")
            .expect("a redelivery joins the ringing generation");
        assert_eq!(first.generation, redelivery.generation);
        assert!(redelivery.joined_in_flight);
        let first = first.generation;

        // A replay pending on one delivery keeps every delivery from presenting the offer.
        assert!(reg.begin_ringing_group_offer_replay("GROUP-CALL", first));
        assert!(!reg.ringing_group_offer_presentable("GROUP-CALL", &creator, first));
        reg.end_ringing_group_offer_replay("GROUP-CALL", first);
        assert!(reg.ringing_group_offer_presentable("GROUP-CALL", &creator, first));

        assert!(
            !reg.finish_ringing_group_offer("GROUP-CALL", first, false),
            "another delivery may still present the offer"
        );
        assert!(reg.is_ringing("GROUP-CALL"));
        assert!(
            reg.finish_ringing_group_offer("GROUP-CALL", first, false),
            "the last delivery releases an offer nobody presented"
        );
        assert!(!reg.is_ringing("GROUP-CALL"));
        assert_eq!(reg.generation_of("GROUP-CALL"), None);

        let presented = reg
            .admit_ringing_group_offer(incoming())
            .expect("valid group snapshot")
            .expect("a fresh delivery registers");
        let presented = presented.generation;
        assert!(!reg.finish_ringing_group_offer("GROUP-CALL", presented, true));
        let late = reg
            .admit_ringing_group_offer(incoming())
            .expect("valid group snapshot")
            .expect("a redelivery joins the ringing generation");
        assert!(
            !late.joined_in_flight,
            "the earlier delivery already finished"
        );
        let late = late.generation;
        assert!(
            !reg.finish_ringing_group_offer("GROUP-CALL", late, false),
            "a presented offer is the app's to answer or let time out"
        );
        assert_eq!(reg.generation_of("GROUP-CALL"), Some(presented));

        // A generation another path registered is never released by an offer delivery.
        reg.remove("GROUP-CALL");
        reg.take_ringing("GROUP-CALL");
        let invited = reg.insert_ringing_group(incoming());
        let delivery = reg
            .admit_ringing_group_offer(incoming())
            .expect("valid group snapshot")
            .expect("the offer joins the ringing generation");
        let delivery = delivery.generation;
        assert_eq!(invited, delivery);
        assert!(!reg.finish_ringing_group_offer("GROUP-CALL", delivery, false));
        assert_eq!(reg.generation_of("GROUP-CALL"), Some(invited));
    }

    #[test]
    fn duplicate_group_offer_cannot_replace_an_active_generation() {
        let reg = CallRegistry::new();
        let incoming = || {
            let mut session = CallSession::new_incoming(
                "GROUP-CALL",
                Jid::new("111111111111111", Server::Lid),
                Jid::new("111111111111111", Server::Lid),
            );
            session.group = Some(group_update(1));
            session
        };
        let generation = reg
            .insert_ringing_group_if_inactive(incoming())
            .expect("valid group snapshot")
            .expect("first offer registers");
        assert!(reg.transition("GROUP-CALL", CallPhase::Connecting));
        assert!(reg.take_ringing("GROUP-CALL"));

        for index in 0..256 {
            assert!(reg.try_mark_incoming_ringing(&format!("SATURATED-{index}")));
        }
        assert_eq!(reg.insert_ringing_group_if_inactive(incoming()), Ok(None));
        assert_eq!(reg.generation_of("GROUP-CALL"), Some(generation));
        assert!(
            !reg.take_ringing("GROUP-CALL"),
            "the duplicate must not mark an active call as ringing"
        );
    }

    #[test]
    fn ringing_group_offer_cannot_change_the_call_creator() {
        let reg = CallRegistry::new();
        let incoming = |creator: Jid| {
            let mut session =
                CallSession::new_incoming("GROUP-CALL", creator.clone(), creator.clone());
            let mut update = group_update(1);
            update.call_creator = creator;
            session.group = Some(update);
            session
        };
        let original_creator = Jid::new("111111111111111", Server::Lid);
        let replacement_creator = Jid::new("222222222222222", Server::Lid);
        let generation = reg
            .insert_ringing_group_if_inactive(incoming(original_creator.clone()))
            .expect("valid initial offer")
            .expect("first offer registers");

        assert_eq!(
            reg.insert_ringing_group_if_inactive(incoming(replacement_creator)),
            Err(GroupStateApply::IdentityMismatch)
        );
        assert_eq!(reg.generation_of("GROUP-CALL"), Some(generation));
        assert_eq!(
            reg.snapshot("GROUP-CALL")
                .map(|session| session.call_creator),
            Some(original_creator),
            "a conflicting redelivery must leave the original signaling/media identity intact"
        );
    }

    #[test]
    fn ringing_group_redelivery_rejects_conflicting_group_jid() {
        let reg = CallRegistry::new();
        let incoming = |transaction_id, group_jid: &str| {
            let creator = Jid::new("111111111111111", Server::Lid);
            let mut session = CallSession::new_incoming("GROUP-CALL", creator.clone(), creator);
            let mut update = group_update(transaction_id);
            update.group_jid = Some(Jid::new(group_jid, Server::Group));
            session.group = Some(update);
            session
        };
        let generation = reg
            .insert_ringing_group_if_inactive(incoming(1, "120363000000000001"))
            .expect("valid initial offer")
            .expect("first offer registers");

        assert_eq!(
            reg.insert_ringing_group_if_inactive(incoming(2, "120363000000000002")),
            Err(GroupStateApply::IdentityMismatch)
        );
        assert_eq!(reg.generation_of("GROUP-CALL"), Some(generation));
        assert_eq!(
            reg.group_state("GROUP-CALL")
                .and_then(|state| state.snapshot().and_then(|update| update.group_jid.clone())),
            Some(Jid::new("120363000000000001", Server::Group)),
            "a conflicting redelivery must leave the original group identity intact"
        );
    }

    #[test]
    fn ringing_group_registrations_are_bounded_by_count_and_bytes() {
        let incoming = |call_id: &str| {
            let creator = Jid::new("111111111111111", Server::Lid);
            let mut session = CallSession::new_incoming(call_id, creator.clone(), creator.clone());
            let mut update = group_update(1);
            update.call_id = call_id.to_string();
            update.call_creator = creator;
            session.group = Some(update);
            session
        };
        let reg = CallRegistry::new();
        let first_generation = (0..MAX_RINGING_GROUP_CALLS).fold(None, |first, index| {
            let call_id = format!("GROUP-CALL-{index}");
            let generation = reg
                .insert_ringing_group_if_inactive(incoming(&call_id))
                .expect("bounded offer")
                .expect("offer registers");
            first.or(Some(generation))
        });
        assert_eq!(
            reg.insert_ringing_group_if_inactive(incoming("GROUP-CALL-OVERFLOW")),
            Err(GroupStateApply::InvalidSnapshot)
        );
        assert_eq!(reg.active_count(), MAX_RINGING_GROUP_CALLS);

        assert!(reg.take_ringing("GROUP-CALL-0"));
        assert!(reg.remove_if_current("GROUP-CALL-0", first_generation.expect("first generation")));
        assert!(
            reg.insert_ringing_group_if_inactive(incoming("GROUP-CALL-RECOVERED"))
                .expect("recovered capacity")
                .is_some()
        );

        let oversized = CallRegistry::new();
        let mut session = incoming("GROUP-CALL-OVERSIZED");
        let mut relay = group_relay(1);
        relay.tokens = vec![vec![9; MAX_RINGING_GROUP_CALL_BYTES]];
        session.group.as_mut().expect("group snapshot").relay = Some(relay);
        assert_eq!(
            oversized.insert_ringing_group_if_inactive(session),
            Err(GroupStateApply::InvalidSnapshot)
        );
        assert_eq!(oversized.active_count(), 0);
        assert!(!oversized.take_ringing("GROUP-CALL-OVERSIZED"));

        let growing = CallRegistry::new();
        let generation = growing
            .insert_ringing_group_if_inactive(incoming("GROUP-CALL-GROWING"))
            .expect("valid initial offer")
            .expect("offer registers");
        let mut redelivery = incoming("GROUP-CALL-GROWING");
        redelivery
            .group
            .as_mut()
            .expect("group snapshot")
            .transaction_id = 2;
        let mut relay = group_relay(2);
        relay.tokens = vec![vec![9; MAX_RINGING_GROUP_CALL_BYTES]];
        redelivery.group.as_mut().expect("group snapshot").relay = Some(relay);
        assert_eq!(
            growing.insert_ringing_group_if_inactive(redelivery),
            Err(GroupStateApply::InvalidSnapshot)
        );
        assert_eq!(
            growing
                .group_state("GROUP-CALL-GROWING")
                .and_then(|state| state.snapshot().map(|update| update.transaction_id)),
            Some(1),
            "an oversized redelivery must not consume the authoritative transaction"
        );
        let mut corrected = incoming("GROUP-CALL-GROWING");
        corrected
            .group
            .as_mut()
            .expect("group snapshot")
            .transaction_id = 2;
        assert_eq!(
            growing.insert_ringing_group_if_inactive(corrected),
            Ok(Some(generation)),
            "a corrected same-transaction redelivery must remain admissible"
        );

        let generic = CallRegistry::new();
        let generic_generation = generic
            .insert_ringing_group_if_inactive(incoming("GROUP-CALL-GENERIC"))
            .expect("valid initial offer")
            .expect("offer registers");
        let mut unmarked = incoming("GROUP-CALL-UNMARKED");
        let mut relay = group_relay(1);
        relay.tokens = vec![vec![9; MAX_RINGING_GROUP_CALL_BYTES]];
        unmarked.group.as_mut().expect("group snapshot").relay = Some(relay);
        generic.insert_ringing_group(unmarked);
        let mut oversized_update = incoming("GROUP-CALL-GENERIC")
            .group
            .expect("group snapshot");
        oversized_update.transaction_id = 2;
        let mut relay = group_relay(2);
        relay.tokens = vec![vec![9; MAX_RINGING_GROUP_CALL_BYTES]];
        oversized_update.relay = Some(relay);
        assert_eq!(
            generic.apply_group_update_if_current(oversized_update, generic_generation),
            GroupStateApply::InvalidSnapshot,
            "generic signaling updates must not bypass the ringing aggregate byte budget"
        );
        assert_eq!(
            generic
                .group_state("GROUP-CALL-GENERIC")
                .and_then(|state| state.snapshot().map(|update| update.transaction_id)),
            Some(1)
        );
        let mut corrected = incoming("GROUP-CALL-GENERIC")
            .group
            .expect("group snapshot");
        corrected.transaction_id = 2;
        assert_eq!(
            generic.apply_group_update_if_current(corrected, generic_generation),
            GroupStateApply::Applied,
            "a corrected same-transaction update must ignore group entries not in the ringing set"
        );
    }

    /// The single preview that decides admission is the one that gets committed. Pins the admission
    /// boundary and the accounted bytes on both sides of it, plus the claim-as-group-media side
    /// effect a rejected transaction still carries.
    #[test]
    fn group_update_admission_boundary_and_accounting_are_unchanged_by_the_shared_preview() {
        let creator = Jid::new("111111111111111", Server::Lid);
        let ringing_offer = || {
            let mut session =
                CallSession::new_incoming("GROUP-CALL", creator.clone(), creator.clone());
            session.group = Some(group_update(1));
            session
        };

        let reg = CallRegistry::new();
        let generation = reg
            .insert_ringing_group_if_inactive(ringing_offer())
            .expect("valid initial offer")
            .expect("offer registers");
        let baseline_bytes = reg.memory_stats().bytes;

        let mut oversized = group_update(2);
        let mut relay = group_relay(2);
        relay.tokens = vec![vec![9; MAX_RINGING_GROUP_CALL_BYTES]];
        oversized.relay = Some(relay);
        assert_eq!(
            reg.apply_group_update_if_current(oversized, generation),
            GroupStateApply::InvalidSnapshot
        );
        assert_eq!(
            reg.group_state("GROUP-CALL")
                .and_then(|state| state.snapshot().map(|update| update.transaction_id)),
            Some(1),
            "a rejected transaction must not be consumed"
        );
        assert_eq!(
            reg.memory_stats().bytes,
            baseline_bytes,
            "a rejected preview must not be accounted"
        );

        assert_eq!(
            reg.apply_group_update_if_current(group_update(2), generation),
            GroupStateApply::Applied,
            "a corrected same-transaction update stays admissible"
        );
        assert_eq!(
            reg.group_state("GROUP-CALL")
                .and_then(|state| state.snapshot().map(|update| update.transaction_id)),
            Some(2)
        );
        assert_eq!(
            reg.apply_group_update_if_current(group_update(2), generation),
            GroupStateApply::Stale
        );

        // A non-applying update still claims the call as group media, exactly as routing the update
        // through `group_mut()` did.
        let plain = CallRegistry::new();
        let plain_generation = plain.insert(session("CID"));
        let mut foreign = group_update(1);
        foreign.call_id = "CID".to_string();
        foreign.call_creator = Jid::new("999999999999999", Server::Lid);
        assert_eq!(
            plain.apply_group_update_if_current(foreign, plain_generation),
            GroupStateApply::IdentityMismatch
        );
        assert!(plain.is_group_call("CID"));
        assert!(
            plain
                .group_state("CID")
                .is_some_and(|state| state.snapshot().is_none()),
            "the rejected transaction leaves an empty authoritative state behind"
        );
    }

    #[test]
    fn outgoing_group_identity_exists_before_the_first_roster() {
        let reg = CallRegistry::new();
        let generation = reg.insert_group(session("GROUP-CALL"));

        assert!(reg.is_group_call("GROUP-CALL"));
        assert!(reg.group_state("GROUP-CALL").is_none());
        assert!(reg.remove_if_current("GROUP-CALL", generation));
    }

    /// The partial snapshot an initial `offer` ack carries is admitted for the outgoing call it
    /// answers, and only there: the ordinary path still requires both update-plane integers, a
    /// superseded generation cannot admit it, and the ack's own snapshot is not admitted twice.
    #[test]
    fn a_partial_offer_ack_is_admitted_for_the_outgoing_call_it_answers() {
        let reg = CallRegistry::new();
        let generation = reg.insert_group(session("GROUP-CALL"));
        let mut partial = group_update(0);
        partial.connected_limit = 0;
        assert_eq!(
            partial.transaction_id, 0,
            "the ack names no roster transaction yet"
        );

        assert_eq!(
            reg.apply_group_update_if_current(partial.clone(), generation),
            GroupStateApply::InvalidSnapshot,
            "an ordered roster still states both update-plane integers"
        );
        assert_eq!(
            reg.apply_initial_offer_ack_if_current(partial.clone(), generation + 1),
            GroupStateApply::UnknownCall,
            "a superseded generation cannot admit the ack"
        );
        assert_eq!(
            reg.apply_initial_offer_ack_if_current(partial.clone(), generation),
            GroupStateApply::Applied
        );
        assert_eq!(
            reg.group_state("GROUP-CALL")
                .and_then(|state| state.snapshot().map(|snapshot| snapshot.transaction_id)),
            Some(0),
            "the ack's roster is the call's snapshot until the service orders one"
        );
        assert_eq!(
            reg.apply_initial_offer_ack_if_current(partial, generation),
            GroupStateApply::Stale,
            "the call already holds an ordered roster, so the partial ack is reported overtaken"
        );
        assert_eq!(
            reg.apply_group_update_if_current(group_update(1), generation),
            GroupStateApply::Applied,
            "the first ordered roster still advances the call"
        );
    }

    /// The ack's rekey request outlives the setup that could not answer it: parked only when
    /// the ack is actually admitted, held against this generation alone, and handed out once so
    /// the update path can answer it with the first ordered roster's real transaction.
    #[test]
    fn an_admitted_ack_parks_its_rekey_request_until_the_update_path_takes_it() {
        let reg = CallRegistry::new();
        let generation = reg.insert_group(session("GROUP-CALL"));
        let mut partial = group_update(0);
        partial.connected_limit = 0;
        partial.rekey_requested = true;

        assert_eq!(
            reg.apply_initial_offer_ack_if_current(partial.clone(), generation),
            GroupStateApply::Applied
        );
        assert!(
            !reg.take_group_rekey_request_if_current("GROUP-CALL", generation + 1),
            "a superseded generation holds nothing to take"
        );
        assert!(
            reg.take_group_rekey_request_if_current("GROUP-CALL", generation),
            "the admitted ack's request is available to the update path"
        );
        assert!(
            !reg.take_group_rekey_request_if_current("GROUP-CALL", generation),
            "and is consumed exactly once"
        );
        assert!(!reg.take_group_rekey_request_if_current("OTHER-CALL", generation));
        assert!(reg.remove_if_current("GROUP-CALL", generation));

        // An ack that asked for nothing parks nothing.
        let reg = CallRegistry::new();
        let generation = reg.insert_group(session("GROUP-CALL"));
        let mut quiet = group_update(0);
        quiet.connected_limit = 0;
        assert_eq!(
            reg.apply_initial_offer_ack_if_current(quiet, generation),
            GroupStateApply::Applied
        );
        assert!(!reg.take_group_rekey_request_if_current("GROUP-CALL", generation));
    }

    #[test]
    fn invalid_initial_group_snapshot_is_not_registered() {
        let reg = CallRegistry::new();
        let mut incoming = CallSession::new_incoming(
            "GROUP-CALL",
            Jid::new("111111111111111", Server::Lid),
            Jid::new("111111111111111", Server::Lid),
        );
        let mut invalid = group_update(1);
        invalid.connected_limit = 0;
        incoming.group = Some(invalid);

        assert_eq!(
            reg.insert_ringing_group_if_inactive(incoming),
            Err(GroupStateApply::InvalidSnapshot)
        );
        assert_eq!(reg.active_count(), 0);
        assert!(!reg.take_ringing("GROUP-CALL"));
    }

    #[test]
    fn redelivered_ringing_group_preserves_roster_epoch_and_generation() {
        let reg = CallRegistry::new();
        let incoming = |transaction_id| {
            let mut session = CallSession::new_incoming(
                "GROUP-CALL",
                Jid::new("111111111111111", Server::Lid),
                Jid::new("111111111111111", Server::Lid),
            );
            session.group = Some(group_update(transaction_id));
            session
        };
        let generation = reg
            .insert_ringing_group_if_inactive(incoming(1))
            .expect("valid group snapshot")
            .expect("first offer registers");
        assert_eq!(
            reg.apply_group_update(group_update(2)),
            GroupStateApply::Applied
        );
        assert!(reg.send_group_epoch_if_current("GROUP-CALL", generation, 2, vec![2; 32],));

        assert_eq!(
            reg.insert_ringing_group_if_inactive(incoming(1)),
            Ok(Some(generation)),
            "redelivery refreshes the ringing entry instead of replacing it"
        );
        assert_eq!(
            reg.group_state("GROUP-CALL")
                .and_then(|state| state.snapshot().map(|update| update.transaction_id)),
            Some(2),
            "the stale redelivery must not roll back the accumulated roster"
        );

        let (tx, rx) = async_channel::bounded(2);
        reg.set_group_control_sender("GROUP-CALL", generation, Some(4), tx);
        assert!(matches!(
            rx.try_recv(),
            Ok(GroupControl::Transition { update, epoch })
                if update.transaction_id == 2 && epoch.transaction_id == 2
        ));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn accepting_a_stale_ringing_generation_leaves_replacement_untouched() {
        let reg = CallRegistry::new();
        let incoming = || {
            CallSession::new_incoming(
                "GROUP-CALL",
                Jid::new("222222222222222", Server::Lid),
                Jid::new("111111111111111", Server::Lid),
            )
        };
        let stale = reg.insert_ringing_group(incoming());
        let current = reg.insert_ringing_group(incoming());
        reg.mark_incoming_ringing("GROUP-CALL");

        assert!(!reg.accept_ringing_if_current("GROUP-CALL", stale));
        assert_eq!(reg.generation_of("GROUP-CALL"), Some(current));
        assert_eq!(reg.phase("GROUP-CALL"), Some(CallPhase::Ringing));
        assert!(
            reg.ringing
                .lock()
                .expect("registry lock")
                .contains_key("GROUP-CALL"),
            "a stale accept must not consume the replacement's ringing marker"
        );
    }

    #[test]
    fn rejecting_a_stale_ringing_generation_leaves_replacement_untouched() {
        let reg = CallRegistry::new();
        let incoming = || {
            CallSession::new_incoming(
                "GROUP-CALL",
                Jid::new("222222222222222", Server::Lid),
                Jid::new("111111111111111", Server::Lid),
            )
        };
        let stale = reg.insert_ringing_group(incoming());
        let current = reg.insert_ringing_group(incoming());
        reg.mark_incoming_ringing("GROUP-CALL");

        assert!(!reg.reject_ringing_if_current("GROUP-CALL", stale));
        assert_eq!(reg.generation_of("GROUP-CALL"), Some(current));
        assert_eq!(reg.phase("GROUP-CALL"), Some(CallPhase::Ringing));
        assert!(
            reg.ringing
                .lock()
                .expect("registry lock")
                .contains_key("GROUP-CALL"),
            "a stale reject must not consume the replacement's ringing marker"
        );
    }

    #[test]
    fn ringing_group_promotion_preserves_newer_roster_and_latest_pending_epoch() {
        let reg = CallRegistry::new();
        reg.mark_incoming_ringing("GROUP-CALL");
        let mut ringing = CallSession::new_incoming(
            "GROUP-CALL",
            Jid::new("111111111111111", Server::Lid),
            Jid::new("111111111111111", Server::Lid),
        );
        ringing.group = Some(group_update(1));
        let generation = reg.insert_ringing_group(ringing);
        assert!(
            reg.ringing
                .lock()
                .expect("registry lock")
                .contains_key("GROUP-CALL"),
            "registering the enriched offer must not mark it answered"
        );

        assert_eq!(
            reg.apply_group_update(group_update(2)),
            GroupStateApply::Applied
        );
        assert!(reg.send_group_epoch_if_current("GROUP-CALL", generation, 2, vec![2; 32]));
        assert!(reg.send_group_epoch_if_current("GROUP-CALL", generation, 3, vec![3; 32]));
        assert!(reg.send_group_epoch_if_current("GROUP-CALL", generation, 3, vec![9; 32]));
        assert!(reg.send_group_epoch_if_current("GROUP-CALL", generation, 2, vec![9; 32]));
        assert!(reg.transition("GROUP-CALL", CallPhase::Connecting));

        let mut accepted = CallSession::new_incoming(
            "GROUP-CALL",
            Jid::new("111111111111111", Server::Lid),
            Jid::new("111111111111111", Server::Lid),
        );
        accepted.group = Some(group_update(1));
        assert_eq!(reg.promote_ringing_group(accepted), Some(generation));
        assert!(!reg.take_ringing("GROUP-CALL"));
        assert_eq!(
            reg.group_state("GROUP-CALL")
                .and_then(|state| state.snapshot().map(|update| update.transaction_id)),
            Some(2)
        );

        let (tx, rx) = async_channel::unbounded();
        reg.set_group_control_sender("GROUP-CALL", generation, Some(4), tx);
        match rx.try_recv().expect("latest roster and epoch") {
            GroupControl::Transition { update, epoch } => {
                assert_eq!(update.transaction_id, 2);
                assert_eq!(epoch.transaction_id, 3);
                // Raw key bytes exist only with the engine: without `voip` the identity
                // assertion above is the whole check.
                #[cfg(feature = "voip")]
                assert_eq!(
                    epoch.as_bytes(),
                    [3; 32],
                    "a duplicate transaction must preserve the first authenticated epoch"
                );
            }
            _ => panic!("expected buffered group transition"),
        }
        assert!(reg.send_group_epoch_if_current("GROUP-CALL", generation, 4, vec![4; 32],));
        match rx
            .try_recv()
            .expect("new epoch routed after buffered epoch")
        {
            GroupControl::Transition { update, epoch } => {
                assert_eq!(update.transaction_id, 2);
                assert_eq!(epoch.transaction_id, 4);
            }
            _ => panic!("expected live group transition"),
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn call_link_admission_transitions_wakes_and_releases_heartbeat() {
        let reg = CallRegistry::new();
        let mut waiting = session("GROUP-CALL");
        assert!(waiting.transition_to(CallPhase::Calling));
        assert!(waiting.transition_to(CallPhase::WaitingRoom));
        let generation = reg
            .insert_call_link_checked(waiting)
            .expect("valid call-link registration");

        let heartbeat_aborted = Arc::new(AtomicBool::new(false));
        reg.set_waiting_room_task("GROUP-CALL", generation, flag_handle(&heartbeat_aborted));
        let stale_aborted = Arc::new(AtomicBool::new(false));
        reg.set_waiting_room_task("GROUP-CALL", generation + 1, flag_handle(&stale_aborted));
        assert!(
            stale_aborted.load(Ordering::SeqCst),
            "a stale generation cannot retain a heartbeat"
        );

        let local_device = Jid::new("222222222222222", Server::Lid).with_device(1);
        let mut without_local = group_update(1);
        let mut creator = GroupCallParticipant::new(
            Jid::new("111111111111111", Server::Lid),
            vec![GroupCallDevice::new(
                Jid::new("111111111111111", Server::Lid).with_device(1),
            )],
        );
        creator.state = Some("connected".to_string());
        without_local.participants = vec![creator];
        assert_eq!(
            reg.apply_group_update_if_current(without_local, generation),
            GroupStateApply::Applied
        );
        assert_eq!(reg.phase("GROUP-CALL"), Some(CallPhase::WaitingRoom));
        assert!(
            !heartbeat_aborted.load(Ordering::SeqCst),
            "a roster that omits the local device cannot admit the call link"
        );
        assert!(reg.set_group_invite_self_device(
            "GROUP-CALL",
            generation,
            GroupCallDevice::new(local_device.clone()).with_capability(1, [1]),
        ));
        assert_eq!(
            reg.phase("GROUP-CALL"),
            Some(CallPhase::WaitingRoom),
            "recording a local device absent from the roster must not admit it"
        );

        let mut wrong_device = group_update(2);
        let mut local_participant = GroupCallParticipant::new(
            local_device.to_non_ad(),
            vec![GroupCallDevice::new(local_device.clone().with_device(2))],
        );
        local_participant.state = Some("connected".to_string());
        wrong_device.participants = vec![local_participant];
        assert_eq!(
            reg.apply_group_update_if_current(wrong_device, generation),
            GroupStateApply::Applied
        );
        assert_eq!(
            reg.phase("GROUP-CALL"),
            Some(CallPhase::WaitingRoom),
            "a sibling device is not proof that this device was admitted"
        );

        let listener = reg
            .listen_group_update("GROUP-CALL", generation)
            .expect("live listener");
        let mut admitted = group_update(3);
        let mut local_participant = GroupCallParticipant::new(
            local_device.to_non_ad(),
            vec![GroupCallDevice::new(local_device)],
        );
        local_participant.state = Some("connected".to_string());
        admitted.participants = vec![local_participant];
        assert_eq!(
            reg.apply_group_update_if_current(admitted, generation),
            GroupStateApply::Applied
        );
        assert_eq!(reg.phase("GROUP-CALL"), Some(CallPhase::Connecting));
        assert!(
            heartbeat_aborted.load(Ordering::SeqCst),
            "admission releases the waiting-room heartbeat"
        );
        assert!(
            listener.now_or_never().is_some(),
            "admission wakes the media attachment waiter"
        );
    }

    #[test]
    fn a_terminal_waiting_room_decision_spares_an_admitted_call() {
        let reg = CallRegistry::new();
        let mut waiting = session("GROUP-CALL");
        assert!(waiting.transition_to(CallPhase::Calling));
        assert!(waiting.transition_to(CallPhase::WaitingRoom));
        let generation = reg.insert_call_link_checked(waiting).expect("call-link");
        // Admission committed after the heartbeat decided against the waiting room.
        assert!(reg.transition_if_current("GROUP-CALL", generation, CallPhase::Connecting));
        assert!(!reg.end_if_current_in_phase(
            "GROUP-CALL",
            generation,
            CallPhase::WaitingRoom,
            CallEvent::WaitingRoomHeartbeatFailed,
        ));
        assert_eq!(reg.phase("GROUP-CALL"), Some(CallPhase::Connecting));

        let mut still_waiting = session("WAITING-CALL");
        assert!(still_waiting.transition_to(CallPhase::Calling));
        assert!(still_waiting.transition_to(CallPhase::WaitingRoom));
        let waiting_generation = reg
            .insert_call_link_checked(still_waiting)
            .expect("call-link");
        assert!(reg.end_if_current_in_phase(
            "WAITING-CALL",
            waiting_generation,
            CallPhase::WaitingRoom,
            CallEvent::WaitingRoomHeartbeatFailed,
        ));
        assert!(reg.generation_of("WAITING-CALL").is_none());
    }

    #[test]
    fn relay_only_old_roster_cannot_admit_a_waiting_room_device() {
        let reg = CallRegistry::new();
        let mut waiting = session("GROUP-CALL");
        assert!(waiting.transition_to(CallPhase::Calling));
        assert!(waiting.transition_to(CallPhase::WaitingRoom));
        let generation = reg.insert_call_link_checked(waiting).expect("call-link");
        let heartbeat_aborted = Arc::new(AtomicBool::new(false));
        reg.set_waiting_room_task("GROUP-CALL", generation, flag_handle(&heartbeat_aborted));
        assert_eq!(
            reg.apply_group_update_if_current(group_update(15), generation),
            GroupStateApply::Applied
        );
        let local_device = Jid::new("222222222222222", Server::Lid).with_device(1);
        assert!(reg.set_group_invite_self_device(
            "GROUP-CALL",
            generation,
            GroupCallDevice::new(local_device.clone()).with_capability(1, [1])
        ));
        let mut older = group_update(13);
        older.relay = Some(group_relay(1));
        let mut local_participant = GroupCallParticipant::new(
            local_device.to_non_ad(),
            vec![GroupCallDevice::new(local_device)],
        );
        local_participant.state = Some("connected".to_string());
        older.participants = vec![local_participant];
        assert_eq!(
            reg.apply_group_update_if_current(older, generation),
            GroupStateApply::Applied
        );
        assert_eq!(
            reg.phase("GROUP-CALL"),
            Some(CallPhase::WaitingRoom),
            "only the committed roster can authorize local admission"
        );
        assert!(
            !heartbeat_aborted.load(Ordering::SeqCst),
            "stale roster cannot cancel heartbeat"
        );
        let group = reg
            .group_state_if_current("GROUP-CALL", generation)
            .unwrap();
        let committed = group.snapshot().unwrap();
        assert_eq!(committed.transaction_id, 15);
        assert!(committed.participants.is_empty());
        assert!(committed.relay.is_some());
    }

    #[test]
    fn call_link_admission_accepts_the_local_device_through_its_pn_alias() {
        let reg = CallRegistry::new();
        let mut waiting = session("GROUP-CALL");
        assert!(waiting.transition_to(CallPhase::Calling));
        assert!(waiting.transition_to(CallPhase::WaitingRoom));
        let generation = reg
            .insert_call_link_checked(waiting)
            .expect("valid call-link registration");

        let local_lid = Jid::new("222222222222222", Server::Lid).with_device(1);
        let local_pn = Jid::new("12025550123", Server::Pn).with_device(1);
        assert!(reg.set_group_invite_self_device(
            "GROUP-CALL",
            generation,
            GroupCallDevice::new(local_lid),
        ));

        let mut admitted = group_update(1);
        let mut local_participant = GroupCallParticipant::new(
            Jid::new("222222222222222", Server::Lid),
            vec![GroupCallDevice::new(local_pn)],
        );
        local_participant.pn = Some(Jid::new("12025550123", Server::Pn));
        local_participant.state = Some("connected".to_string());
        admitted.participants = vec![local_participant];

        assert_eq!(
            reg.apply_group_update_if_current(admitted, generation),
            GroupStateApply::Applied
        );
        assert_eq!(
            reg.phase("GROUP-CALL"),
            Some(CallPhase::Connecting),
            "the accepted PN alias represents the exact local LID device"
        );
    }

    #[test]
    fn recording_the_local_device_rechecks_a_retained_admission_roster() {
        let reg = CallRegistry::new();
        let mut waiting = session("GROUP-CALL");
        assert!(waiting.transition_to(CallPhase::Calling));
        assert!(waiting.transition_to(CallPhase::WaitingRoom));
        let generation = reg
            .insert_call_link_checked(waiting)
            .expect("valid call-link registration");
        let local_device = Jid::new("222222222222222", Server::Lid).with_device(1);
        let mut local_participant = GroupCallParticipant::new(
            local_device.to_non_ad(),
            vec![GroupCallDevice::new(local_device.clone())],
        );
        local_participant.state = Some("connected".to_string());
        let mut update = group_update(1);
        update.participants = vec![local_participant];

        assert_eq!(
            reg.apply_group_update_if_current(update, generation),
            GroupStateApply::Applied
        );
        assert_eq!(
            reg.phase("GROUP-CALL"),
            Some(CallPhase::WaitingRoom),
            "the registry cannot trust membership before the local device is known"
        );
        assert!(reg.set_group_invite_self_device(
            "GROUP-CALL",
            generation,
            GroupCallDevice::new(local_device).with_capability(1, [1]),
        ));
        assert_eq!(
            reg.phase("GROUP-CALL"),
            Some(CallPhase::Connecting),
            "recording the exact retained roster member completes admission"
        );
    }

    #[test]
    fn memory_stats_include_active_group_state_and_clear_on_removal() {
        let reg = CallRegistry::new();
        let mut active = session("GROUP-CALL");
        active.group = Some(group_update(1));
        let generation = reg.insert(active);
        assert!(reg.send_group_epoch_if_current("GROUP-CALL", generation, 1, vec![7; 32],));

        let stats = reg.memory_stats();
        assert_eq!(stats.entries, 1);
        assert!(stats.bytes > 32, "session, roster and epoch are retained");

        assert!(reg.remove_if_current("GROUP-CALL", generation));
        let cleared = reg.memory_stats();
        assert_eq!(cleared.entries, 0);
        assert_eq!(cleared.bytes, 0);
    }

    #[test]
    fn memory_stats_include_queued_group_payload_allocations() {
        use crate::stats::HeapSize;

        let reg = CallRegistry::new();
        let mut active = session("GROUP-CALL");
        active.group = Some(group_update(1));
        let generation = reg.insert(active);
        let (event_tx, _event_rx) = async_channel::bounded(2);
        let (video_tx, _video_rx) = video_control_channel();
        reg.set_video_channels(
            "GROUP-CALL",
            generation,
            event_tx,
            video_tx,
            Box::new(|| {}),
        );
        let (group_tx, group_rx) = async_channel::bounded(2);
        reg.set_group_control_sender("GROUP-CALL", generation, Some(4), group_tx);
        group_rx.try_recv().expect("initial roster");

        let baseline = reg.memory_stats().bytes;
        let update = group_update(2);
        let payload_bytes = update.heap_bytes() as u64;
        assert!(reg.send_group_update_if_current("GROUP-CALL", generation, update.clone()));
        assert!(reg.send_call_event_if_current(
            "GROUP-CALL",
            generation,
            CallEvent::GroupUpdated(Box::new(update))
        ));

        assert!(
            reg.memory_stats().bytes >= baseline + payload_bytes.saturating_mul(2),
            "both queued boxes must include their retained roster allocations"
        );
    }

    #[test]
    fn group_control_queue_rejects_payloads_that_break_its_total_byte_budget() {
        let (control_tx, control_rx) = async_channel::bounded(DEFAULT_CALL_EVENT_QUEUE_CAPACITY);
        let queue = GroupControlQueue::new(control_tx);
        let mut update = group_update(1);
        update.participants.push(GroupCallParticipant {
            jid: Jid::new("222222222222222", Server::Lid),
            pn: None,
            state: Some("connected".to_string()),
            participant_type: None,
            error: None,
            devices: vec![GroupCallDevice {
                jid: Jid::new("222222222222222", Server::Lid).with_device(1),
                platform: Some("web".to_string()),
                pid: Some(2),
                capability_version: Some(1),
                capability: vec![7; MAX_GROUP_CONTROL_QUEUE_BYTES],
            }],
        });

        assert!(!queue.force_send_preserving_epoch(GroupControl::Update(Box::new(update)),));
        assert!(control_rx.is_empty());
        assert_eq!(queue.retained_bytes(), 0);
        assert!(
            queue.force_send_preserving_epoch(GroupControl::RawEpoch(GroupRawEpoch::new(
                1,
                vec![7; 32]
            ))),
            "rejecting an oversized roster must leave capacity for an epoch"
        );
    }

    #[test]
    fn group_media_attachment_splits_an_oversized_startup_transition() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("GROUP-CALL"));
        let mut update = group_update(1);
        update.participants.push(GroupCallParticipant {
            jid: Jid::new("222222222222222", Server::Lid),
            pn: None,
            state: Some("connected".to_string()),
            participant_type: None,
            error: None,
            devices: vec![GroupCallDevice {
                jid: Jid::new("222222222222222", Server::Lid).with_device(1),
                platform: Some("web".to_string()),
                pid: Some(2),
                capability_version: Some(1),
                capability: Vec::new(),
            }],
        });
        let (control_tx, control_rx) = async_channel::bounded(DEFAULT_CALL_EVENT_QUEUE_CAPACITY);
        let queue = GroupControlQueue::new(control_tx.clone());
        let base = GroupControl::Update(Box::new(update.clone()));
        let max_control_bytes = MAX_GROUP_CONTROL_QUEUE_BYTES / DEFAULT_CALL_EVENT_QUEUE_CAPACITY;
        let padding = max_control_bytes
            .checked_sub(size_of::<GroupControl>() + base.heap_bytes())
            .expect("fixture leaves room for capability padding");
        update.participants[0].devices[0].capability = vec![7; padding];

        let standalone = GroupControl::Update(Box::new(update.clone()));
        assert!(queue.accepts(&standalone));
        let transition = GroupControl::Transition {
            update: Box::new(update.clone()),
            epoch: GroupRawEpoch::new(1, vec![1; 32]),
        };
        assert!(
            !queue.accepts(&transition),
            "the epoch must be what tips the retained roster over one slot's budget"
        );
        drop(queue);

        assert_eq!(
            reg.apply_group_update_if_current(update, generation),
            GroupStateApply::Applied
        );
        assert!(reg.send_group_epoch_if_current("GROUP-CALL", generation, 1, vec![1; 32]));
        assert!(
            reg.set_group_control_sender("GROUP-CALL", generation, Some(4), control_tx),
            "attachment must replay the already-configured roster and its epoch separately"
        );
        assert!(matches!(
            control_rx.try_recv(),
            Ok(GroupControl::Update(update)) if update.transaction_id == 1
        ));
        assert!(matches!(
            control_rx.try_recv(),
            Ok(GroupControl::RawEpoch(epoch)) if epoch.transaction_id == 1
        ));
        assert!(control_rx.try_recv().is_err());
    }

    #[test]
    fn failed_group_media_attachment_retains_the_pending_epoch() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("GROUP-CALL"));
        assert_eq!(
            reg.apply_group_update_if_current(group_update(1), generation),
            GroupStateApply::Applied
        );
        assert!(reg.send_group_epoch_if_current("GROUP-CALL", generation, 1, vec![1; 32]));

        let (closed_tx, closed_rx) = async_channel::bounded(2);
        drop(closed_rx);
        assert!(
            !reg.set_group_control_sender("GROUP-CALL", generation, Some(4), closed_tx),
            "a closed driver mailbox must reject attachment"
        );
        assert_eq!(
            reg.pending_group_epoch_transaction_if_current("GROUP-CALL", generation),
            Some(1),
            "a failed handoff must leave the epoch available for a later attachment"
        );

        let (retry_tx, retry_rx) = async_channel::bounded(2);
        assert!(reg.set_group_control_sender("GROUP-CALL", generation, Some(4), retry_tx));
        assert!(matches!(
            retry_rx.try_recv(),
            Ok(GroupControl::Transition { update, epoch })
                if update.transaction_id == 1 && epoch.transaction_id == 1
        ));
    }

    #[test]
    fn partial_split_replay_retains_the_pending_epoch() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("GROUP-CALL"));
        let mut update = group_update(1);
        update.participants.push(GroupCallParticipant {
            jid: Jid::new("222222222222222", Server::Lid),
            pn: None,
            state: Some("connected".to_string()),
            participant_type: None,
            error: None,
            devices: vec![GroupCallDevice {
                jid: Jid::new("222222222222222", Server::Lid).with_device(1),
                platform: Some("web".to_string()),
                pid: Some(2),
                capability_version: Some(1),
                capability: Vec::new(),
            }],
        });
        let (control_tx, control_rx) = async_channel::bounded(1);
        let queue = GroupControlQueue::new(control_tx.clone());
        let base = GroupControl::Update(Box::new(update.clone()));
        let padding = MAX_GROUP_CONTROL_QUEUE_BYTES
            .checked_sub(size_of::<GroupControl>() + base.heap_bytes())
            .expect("fixture leaves room for capability padding");
        update.participants[0].devices[0].capability = vec![7; padding];
        assert!(queue.accepts(&GroupControl::Update(Box::new(update.clone()))));
        assert!(!queue.accepts(&GroupControl::Transition {
            update: Box::new(update.clone()),
            epoch: GroupRawEpoch::new(1, vec![1; 32]),
        }));
        drop(queue);

        assert_eq!(
            reg.apply_group_update_if_current(update, generation),
            GroupStateApply::Applied
        );
        assert!(reg.send_group_epoch_if_current("GROUP-CALL", generation, 1, vec![1; 32]));
        assert!(
            !reg.set_group_control_sender("GROUP-CALL", generation, Some(4), control_tx),
            "a one-slot mailbox cannot accept both halves of a split replay"
        );
        assert!(matches!(
            control_rx.try_recv(),
            Ok(GroupControl::Update(update)) if update.transaction_id == 1
        ));
        assert_eq!(
            reg.pending_group_epoch_transaction_if_current("GROUP-CALL", generation),
            Some(1)
        );

        let (retry_tx, retry_rx) = async_channel::unbounded();
        assert!(reg.set_group_control_sender("GROUP-CALL", generation, Some(4), retry_tx));
        assert!(matches!(
            retry_rx.try_recv(),
            Ok(GroupControl::Update(update)) if update.transaction_id == 1
        ));
        assert!(matches!(
            retry_rx.try_recv(),
            Ok(GroupControl::RawEpoch(epoch)) if epoch.transaction_id == 1
        ));
    }

    #[test]
    fn oversized_group_update_does_not_consume_the_registry_transaction() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("GROUP-CALL"));
        assert_eq!(
            reg.apply_group_update_if_current(group_update(1), generation),
            GroupStateApply::Applied
        );
        let (control_tx, control_rx) = async_channel::bounded(DEFAULT_CALL_EVENT_QUEUE_CAPACITY);
        reg.set_group_control_sender("GROUP-CALL", generation, Some(4), control_tx);
        control_rx.try_recv().expect("initial roster");

        let mut oversized = group_update(2);
        oversized.participants.push(GroupCallParticipant {
            jid: Jid::new("222222222222222", Server::Lid),
            pn: None,
            state: Some("connected".to_string()),
            participant_type: None,
            error: None,
            devices: vec![GroupCallDevice {
                jid: Jid::new("222222222222222", Server::Lid).with_device(1),
                platform: Some("web".to_string()),
                pid: Some(2),
                capability_version: Some(1),
                capability: vec![7; MAX_GROUP_CONTROL_QUEUE_BYTES],
            }],
        });
        assert_eq!(
            reg.apply_group_update_if_current(oversized, generation),
            GroupStateApply::InvalidSnapshot,
            "a snapshot that cannot fit one driver slot must be rejected before commit"
        );
        assert_eq!(
            reg.group_state_if_current("GROUP-CALL", generation)
                .and_then(|state| state.snapshot().map(|snapshot| snapshot.transaction_id)),
            Some(1)
        );
        assert!(control_rx.is_empty());

        let corrected = group_update(2);
        assert_eq!(
            reg.apply_group_update_if_current(corrected.clone(), generation),
            GroupStateApply::Applied,
            "a corrected redelivery at the same transaction must remain admissible"
        );
        assert!(reg.send_group_update_if_current("GROUP-CALL", generation, corrected));
        assert!(matches!(
            control_rx.try_recv(),
            Ok(GroupControl::Update(update)) if update.transaction_id == 2
        ));
    }

    #[test]
    fn oversized_pre_attachment_group_update_does_not_consume_the_transaction() {
        let reg = CallRegistry::new();
        let generation = reg
            .insert_call_link_checked(session("GROUP-CALL"))
            .expect("call-link registration without media");
        assert_eq!(
            reg.apply_group_update_if_current(group_update(1), generation),
            GroupStateApply::Applied
        );

        let mut oversized = group_update(2);
        oversized.participants.push(GroupCallParticipant {
            jid: Jid::new("222222222222222", Server::Lid),
            pn: None,
            state: Some("connected".to_string()),
            participant_type: None,
            error: None,
            devices: vec![GroupCallDevice {
                jid: Jid::new("222222222222222", Server::Lid).with_device(1),
                platform: Some("web".to_string()),
                pid: Some(2),
                capability_version: Some(1),
                capability: vec![7; MAX_GROUP_CONTROL_QUEUE_BYTES],
            }],
        });
        assert_eq!(
            reg.apply_group_update_if_current(oversized, generation),
            GroupStateApply::InvalidSnapshot,
            "a pre-attachment generation must not retain a snapshot too large for its future queue"
        );
        assert_eq!(
            reg.group_state_if_current("GROUP-CALL", generation)
                .and_then(|state| state.snapshot().map(|snapshot| snapshot.transaction_id)),
            Some(1)
        );

        assert_eq!(
            reg.apply_group_update_if_current(group_update(2), generation),
            GroupStateApply::Applied,
            "a corrected same-transaction redelivery must remain admissible"
        );
    }

    #[test]
    fn registration_listener_closes_offer_control_race() {
        let reg = CallRegistry::new();
        let listener = reg.listen_registration();
        assert!(
            listener.now_or_never().is_none(),
            "listener must remain pending before registration"
        );

        let listener = reg.listen_registration();
        let generation = reg.insert_ringing_group(session("GROUP-CALL"));
        assert!(
            listener.now_or_never().is_some(),
            "control waiters must wake when the offer generation registers"
        );
        assert_eq!(reg.generation_of("GROUP-CALL"), Some(generation));
    }

    #[test]
    fn bounded_group_mailbox_preserves_epoch_across_roster_bursts() {
        let (raw_tx, rx) = async_channel::bounded(2);
        let tx = GroupControlQueue::new(raw_tx);
        assert!(tx.force_send_preserving_epoch(GroupControl::Update(Box::new(group_update(7))),));
        assert!(tx.force_send_preserving_epoch(GroupControl::Reaction("queued".to_string()),));
        assert!(tx.force_send_preserving_epoch(GroupControl::Transition {
            update: Box::new(group_update(7)),
            epoch: GroupRawEpoch::new(7, vec![7; 32]),
        },));
        for transaction_id in 8..=9 {
            assert!(
                tx.force_send_preserving_epoch(GroupControl::Update(Box::new(group_update(
                    transaction_id
                ))),)
            );
        }

        let controls = [rx.try_recv().unwrap(), rx.try_recv().unwrap()];
        assert!(
            controls.iter().any(|control| matches!(
                control,
                GroupControl::Transition { update, epoch }
                    if update.transaction_id == 7 && epoch.transaction_id == 7
            )),
            "the epoch and the roster required to install it must remain indivisible"
        );
        assert!(
            controls.iter().any(
                |control| matches!(control, GroupControl::Update(update) if update.transaction_id == 9)
            ),
            "roster coalescing must retain the newest independent update"
        );
    }

    #[test]
    fn bounded_group_mailbox_preserves_roster_when_every_slot_has_an_epoch() {
        let (raw_tx, rx) = async_channel::bounded(2);
        let tx = GroupControlQueue::new(raw_tx);
        for transaction_id in 8..=9 {
            assert!(
                tx.force_send_preserving_epoch(GroupControl::RawEpoch(GroupRawEpoch::new(
                    transaction_id,
                    vec![transaction_id as u8; 32],
                )),)
            );
        }

        assert!(tx.force_send_preserving_epoch(GroupControl::Update(Box::new(group_update(10))),));

        let controls = [rx.try_recv().unwrap(), rx.try_recv().unwrap()];
        assert!(
            controls.iter().any(|control| matches!(
                control,
                GroupControl::Update(update) | GroupControl::Transition { update, .. }
                    if update.transaction_id == 10
            )),
            "epoch preservation must not evict the newest authoritative roster"
        );
        assert!(
            controls
                .iter()
                .filter_map(GroupControl::epoch_transaction_id)
                .max()
                .is_some_and(|transaction_id| transaction_id == 9),
            "the newest queued epoch must remain resident with the roster"
        );
    }

    #[test]
    fn group_sender_authorization_is_bound_to_creator_and_active_roster() {
        let reg = CallRegistry::new();
        reg.insert(session("GROUP-CALL"));
        let creator = Jid::new("111111111111111", Server::Lid);
        assert!(
            reg.group_sender_authorized("GROUP-CALL", &creator, &creator.clone().with_device(7)),
            "the creator must be able to install the first call-link admission snapshot"
        );
        assert_eq!(
            reg.canonical_group_participant(
                "GROUP-CALL",
                &creator,
                &creator.clone().with_device(7)
            ),
            None,
            "creator bootstrap must not authorize participant-scoped controls before a roster"
        );
        assert!(!reg.group_sender_authorized(
            "GROUP-CALL",
            &creator,
            &Jid::new("333333333333333", Server::Lid)
        ));

        let participant = Jid::new("333333333333333", Server::Lid);
        let device = participant.clone().with_device(3);
        let mut update = group_update(1);
        let mut roster_participant = GroupCallParticipant::new(
            participant.clone(),
            vec![GroupCallDevice::new(device.clone())],
        );
        let participant_pn = Jid::new("12025550113", Server::Pn);
        roster_participant.pn = Some(participant_pn.clone());
        roster_participant.state = Some("connected".to_string());
        update.participants = vec![
            {
                let mut creator = GroupCallParticipant::new(
                    update.call_creator.clone(),
                    vec![GroupCallDevice::new(
                        update.call_creator.clone().with_device(1),
                    )],
                );
                creator.state = Some("connected".to_string());
                creator
            },
            roster_participant,
        ];
        assert_eq!(reg.apply_group_update(update), GroupStateApply::Applied);

        assert!(reg.group_sender_authorized("GROUP-CALL", &creator, &device));
        assert!(reg.group_sender_authorized("GROUP-CALL", &creator, &participant));
        assert_eq!(
            reg.canonical_group_participant("GROUP-CALL", &creator, &participant_pn),
            Some(participant.clone())
        );
        assert!(!reg.group_sender_authorized("GROUP-CALL", &creator, &participant.with_device(4)));
        assert!(!reg.group_sender_authorized(
            "GROUP-CALL",
            &creator,
            &Jid::new("444444444444444", Server::Lid).with_device(4)
        ));
        assert!(!reg.group_sender_authorized(
            "GROUP-CALL",
            &Jid::new("555555555555555", Server::Lid),
            &device
        ));
        assert!(!reg.group_sender_authorized("OTHER-CALL", &creator, &device));

        let mut departed = group_update(2);
        let mut departed_participant = GroupCallParticipant::new(
            participant.clone(),
            vec![GroupCallDevice::new(device.clone())],
        );
        departed_participant.pn = Some(participant_pn.clone());
        departed_participant.state = Some("disconnected".to_string());
        departed.participants = vec![departed_participant];
        assert_eq!(reg.apply_group_update(departed), GroupStateApply::Applied);
        assert!(
            !reg.group_sender_authorized("GROUP-CALL", &creator, &device),
            "a retained but disconnected device must lose control authorization"
        );
        assert!(
            !reg.group_sender_authorized("GROUP-CALL", &creator, &participant_pn),
            "a disconnected participant's PN alias must lose control authorization"
        );
        assert!(
            reg.group_sender_authorized("GROUP-CALL", &creator, &creator.clone().with_device(7)),
            "the explicit creator bootstrap exception remains valid"
        );
        assert_eq!(
            reg.canonical_group_participant(
                "GROUP-CALL",
                &creator,
                &creator.clone().with_device(7)
            ),
            None,
            "a departed creator must not regain participant-scoped control authorization"
        );
    }

    #[test]
    fn invalid_relay_does_not_consume_the_registry_transaction() {
        let reg = CallRegistry::new();
        reg.insert(session("GROUP-CALL"));
        assert_eq!(
            reg.apply_group_update(group_update(1)),
            GroupStateApply::Applied
        );

        let mut invalid = group_update(2);
        let mut relay = group_relay(2);
        relay.key.clear();
        invalid.relay = Some(relay);
        assert_eq!(
            reg.apply_group_update(invalid),
            GroupStateApply::InvalidSnapshot
        );
        assert_eq!(
            reg.group_state("GROUP-CALL")
                .and_then(|state| state.snapshot().map(|update| update.transaction_id)),
            Some(1)
        );

        let mut corrected = group_update(2);
        corrected.relay = Some(group_relay(2));
        assert_eq!(
            reg.apply_group_update(corrected),
            GroupStateApply::Applied,
            "the corrected resend with the same transaction must remain retryable"
        );
    }

    #[test]
    fn relay_tag_change_does_not_consume_the_registry_transaction() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("GROUP-CALL"));
        let mut initial = group_update(1);
        initial.relay = Some(group_relay(1));
        assert_eq!(reg.apply_group_update(initial), GroupStateApply::Applied);
        let (tx, rx) = async_channel::bounded(4);
        assert!(reg.set_group_control_sender("GROUP-CALL", generation, Some(4), tx));
        let _ = rx.try_recv().expect("initial roster");

        let mut incompatible = group_update(2);
        let mut relay = group_relay(2);
        relay.warp_mi_tag_len = Some(6);
        incompatible.relay = Some(relay);
        assert_eq!(
            reg.apply_group_update_if_current(incompatible, generation),
            GroupStateApply::InvalidSnapshot
        );
        assert_eq!(
            reg.group_state_if_current("GROUP-CALL", generation)
                .and_then(|state| state.snapshot().map(|update| update.transaction_id)),
            Some(1),
            "an unsupported media-boundary change must not advance registry state"
        );

        let mut corrected = group_update(2);
        corrected.relay = Some(group_relay(2));
        assert_eq!(
            reg.apply_group_update_if_current(corrected, generation),
            GroupStateApply::Applied,
            "the corrected same-transaction refresh must remain retryable"
        );
    }

    #[test]
    fn group_media_attachment_rejects_a_retained_relay_tag_mismatch() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("GROUP-CALL"));
        let mut update = group_update(1);
        let mut relay = group_relay(1);
        relay.warp_mi_tag_len = Some(6);
        update.relay = Some(relay);
        assert_eq!(reg.apply_group_update(update), GroupStateApply::Applied);

        let (tx, _rx) = async_channel::bounded(4);
        assert!(
            !reg.set_group_control_sender("GROUP-CALL", generation, Some(4), tx),
            "a snapshot that overtook media attachment cannot be replayed into incompatible pipelines"
        );
    }

    #[test]
    fn session_and_group_snapshots_are_generation_scoped() {
        let reg = CallRegistry::new();
        let first = reg.insert(session("GROUP-CALL"));
        assert_eq!(
            reg.apply_group_update(group_update(1)),
            GroupStateApply::Applied
        );
        assert!(
            reg.snapshot_if_current("GROUP-CALL", first).is_some()
                && reg.group_state_if_current("GROUP-CALL", first).is_some()
        );

        let replacement = reg.insert(session("GROUP-CALL"));
        assert_ne!(replacement, first);
        assert!(reg.snapshot_if_current("GROUP-CALL", first).is_none());
        assert!(
            reg.group_state_if_current("GROUP-CALL", first).is_none(),
            "a stale invite handle must not read the replacement roster"
        );
        assert!(reg.snapshot_if_current("GROUP-CALL", replacement).is_some());
    }

    #[test]
    fn group_controls_and_invite_devices_reject_stale_generations() {
        let reg = CallRegistry::new();
        let stale = reg.insert(session("GROUP-CALL"));
        let current = reg.insert(session("GROUP-CALL"));
        assert_eq!(
            reg.apply_group_update(group_update(1)),
            GroupStateApply::Applied
        );
        let participant = Jid::new("111111111111111", Server::Lid);
        assert!(!reg.set_raised_hand_if_current("GROUP-CALL", stale, &participant, true,));
        assert!(reg.set_raised_hand_if_current("GROUP-CALL", current, &participant, true,));
        assert!(
            reg.group_state_if_current("GROUP-CALL", current)
                .expect("current group state")
                .raised_hands()
                .contains(&participant)
        );

        let self_device =
            GroupCallDevice::new(participant.clone().with_device(1)).with_capability(1, [1]);
        let peer_device =
            GroupCallDevice::new(Jid::new("222222222222222", Server::Lid).with_device(2))
                .with_capability(1, [2]);
        assert!(reg.set_group_invite_self_device("GROUP-CALL", current, self_device,));
        assert!(!reg.set_group_invite_peer_device("GROUP-CALL", stale, peer_device.clone(),));
        assert!(
            reg.group_invite_fallback_roster("GROUP-CALL", current)
                .is_none()
        );
        assert!(reg.set_group_invite_peer_device("GROUP-CALL", current, peer_device,));
        assert_eq!(
            reg.group_invite_fallback_roster("GROUP-CALL", current)
                .expect("current invite roster")
                .len(),
            2
        );
    }

    #[test]
    fn accepted_peer_capability_survives_delayed_sibling_preaccept() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("GROUP-CALL"));
        let self_device =
            GroupCallDevice::new(Jid::new("111111111111111", Server::Lid).with_device(1))
                .with_capability(1, [1]);
        assert!(reg.set_group_invite_self_device("GROUP-CALL", generation, self_device,));

        let early_sibling =
            GroupCallDevice::new(Jid::new("222222222222222", Server::Lid).with_device(2))
                .with_capability(1, [2]);
        assert!(reg.set_group_invite_peer_device("GROUP-CALL", generation, early_sibling,));

        let accepted =
            GroupCallDevice::new(Jid::new("222222222222222", Server::Lid).with_device(3))
                .with_capability(1, [3]);
        assert!(reg.select_group_invite_peer_device(
            "GROUP-CALL",
            generation,
            Some(accepted.clone()),
        ));

        let delayed_sibling =
            GroupCallDevice::new(Jid::new("222222222222222", Server::Lid).with_device(4))
                .with_capability(1, [4]);
        assert!(!reg.set_group_invite_peer_device("GROUP-CALL", generation, delayed_sibling,));
        assert!(!reg.select_group_invite_peer_device(
            "GROUP-CALL",
            generation,
            Some(GroupCallDevice::new(
                Jid::new("222222222222222", Server::Lid).with_device(5),
            )),
        ));

        let roster = reg
            .group_invite_fallback_roster("GROUP-CALL", generation)
            .expect("promotion roster");
        assert_eq!(roster[1].devices, vec![accepted]);
    }

    #[test]
    fn capabilityless_accept_retains_only_the_same_devices_preaccept() {
        let reg = CallRegistry::new();
        let self_device =
            GroupCallDevice::new(Jid::new("111111111111111", Server::Lid).with_device(1))
                .with_capability(1, [1]);
        let preaccepted =
            GroupCallDevice::new(Jid::new("222222222222222", Server::Lid).with_device(2))
                .with_capability(7, [2, 3]);

        let same_generation = reg.insert(session("SAME-DEVICE"));
        assert!(reg.set_group_invite_self_device(
            "SAME-DEVICE",
            same_generation,
            self_device.clone(),
        ));
        assert!(reg.set_group_invite_peer_device(
            "SAME-DEVICE",
            same_generation,
            preaccepted.clone(),
        ));
        assert!(reg.select_group_invite_peer_without_capability(
            "SAME-DEVICE",
            same_generation,
            &preaccepted.jid,
        ));
        assert_eq!(
            reg.group_invite_fallback_roster("SAME-DEVICE", same_generation)
                .expect("same-device preaccept remains usable")[1]
                .devices,
            vec![preaccepted.clone()]
        );

        let sibling_generation = reg.insert(session("SIBLING-DEVICE"));
        assert!(reg.set_group_invite_self_device(
            "SIBLING-DEVICE",
            sibling_generation,
            self_device,
        ));
        assert!(reg.set_group_invite_peer_device(
            "SIBLING-DEVICE",
            sibling_generation,
            preaccepted,
        ));
        assert!(reg.select_group_invite_peer_without_capability(
            "SIBLING-DEVICE",
            sibling_generation,
            &Jid::new("222222222222222", Server::Lid).with_device(3),
        ));
        assert!(
            reg.group_invite_fallback_roster("SIBLING-DEVICE", sibling_generation)
                .is_none(),
            "a sibling accept cannot borrow another device's capability"
        );
    }

    #[test]
    fn direct_calls_reject_group_state_mutations() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("DIRECT-CALL"));
        let participant = Jid::new("111111111111111", Server::Lid);
        assert!(!reg.set_raised_hand("DIRECT-CALL", &participant, true));
        assert!(!reg.set_raised_hand_if_current("DIRECT-CALL", generation, &participant, true,));
        assert!(!reg.set_screen_share(
            "DIRECT-CALL",
            &participant,
            ScreenShare::new(ScreenShareState::Started, Some(7)),
        ));
        assert!(!reg.set_screen_share_if_current(
            "DIRECT-CALL",
            generation,
            &participant,
            ScreenShare::new(ScreenShareState::Started, Some(7)),
        ));
        assert!(reg.group_state("DIRECT-CALL").is_none());
    }

    #[test]
    fn direct_calls_reject_waiting_room_promotion() {
        let reg = CallRegistry::new();
        reg.insert(session("GROUP-CALL"));
        assert_eq!(
            reg.apply_waiting_room(
                WaitingRoom::builder()
                    .call_id("GROUP-CALL".to_string())
                    .call_creator(Jid::new("111111111111111", Server::Lid))
                    .link_token("TEST-CALL-LINK".to_string())
                    .media(CallLinkMedia::Audio)
                    .enabled(true)
                    .is_admin(false)
                    .transaction_id(1)
                    .users(Vec::new())
                    .build(),
            ),
            GroupStateApply::InvalidSnapshot
        );
        assert!(!reg.is_group_call("GROUP-CALL"));
        assert!(reg.group_state("GROUP-CALL").is_none());
    }

    #[test]
    fn local_group_commits_reject_stale_generations() {
        let reg = CallRegistry::new();
        let stale = reg
            .insert_call_link_checked(session("GROUP-CALL"))
            .expect("valid stale call link");
        let current = reg
            .insert_call_link_checked(session("GROUP-CALL"))
            .expect("valid current call link");
        assert_eq!(
            reg.apply_group_update(group_update(1)),
            GroupStateApply::Applied
        );
        assert_eq!(
            reg.apply_waiting_room(
                WaitingRoom::builder()
                    .call_id("GROUP-CALL".to_string())
                    .call_creator(Jid::new("111111111111111", Server::Lid))
                    .link_token("TEST-CALL-LINK".to_string())
                    .media(CallLinkMedia::Audio)
                    .enabled(false)
                    .is_admin(true)
                    .transaction_id(1)
                    .users(Vec::new())
                    .build(),
            ),
            GroupStateApply::Applied
        );
        assert!(!reg.set_waiting_room_enabled_if_current("GROUP-CALL", stale, true));
        assert!(reg.set_waiting_room_enabled_if_current("GROUP-CALL", current, true));

        let (tx, rx) = async_channel::bounded(4);
        reg.set_group_control_sender("GROUP-CALL", current, Some(4), tx);
        let _ = rx.try_recv(); // initial authoritative snapshot
        assert!(!reg.send_group_update_if_current("GROUP-CALL", stale, group_update(2),));
        assert!(!reg.send_group_epoch_if_current("GROUP-CALL", stale, 2, vec![2; 32],));
        assert!(rx.try_recv().is_err());
        assert_eq!(
            reg.apply_group_update_if_current(group_update(2), current),
            GroupStateApply::Applied
        );
        assert!(reg.send_group_update_if_current("GROUP-CALL", current, group_update(2),));
        assert!(reg.send_group_epoch_if_current("GROUP-CALL", current, 2, vec![2; 32],));
        assert!(matches!(
            rx.try_recv(),
            Ok(GroupControl::Update(update)) if update.transaction_id == 2
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(GroupControl::Transition { update, epoch })
                if update.transaction_id == 2 && epoch.transaction_id == 2
        ));
    }

    #[test]
    fn reaction_enqueue_rejects_direct_calls_and_oversized_payloads() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("GROUP-CALL"));
        let (tx, rx) = async_channel::bounded(2);
        reg.set_group_control_sender("GROUP-CALL", generation, Some(4), tx);
        assert!(!reg.send_group_reaction_if_current("GROUP-CALL", generation, "👍".to_string(),));

        assert_eq!(
            reg.apply_group_update(group_update(1)),
            GroupStateApply::Applied
        );
        assert!(reg.send_group_reaction_if_current("GROUP-CALL", generation, "👍".to_string(),));
        assert!(matches!(
            rx.try_recv(),
            Ok(GroupControl::Reaction(emoji)) if emoji == "👍"
        ));
        assert!(!reg.send_group_reaction_if_current("GROUP-CALL", generation, "x".repeat(257),));
    }

    #[test]
    fn direct_reaction_enqueue_allows_direct_calls_and_rejects_oversized_or_stale() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("DIRECT-CALL"));
        let (tx, rx) = async_channel::bounded(2);
        reg.set_group_control_sender("DIRECT-CALL", generation, Some(4), tx);

        assert!(!reg.send_reaction_if_current("DIRECT-CALL", generation + 1, "👍".to_string()));
        assert!(!reg.send_reaction_if_current("DIRECT-CALL", generation, "x".repeat(257)));
        assert!(reg.send_reaction_if_current("DIRECT-CALL", generation, "❤️".to_string()));
        assert!(matches!(
            rx.try_recv(),
            Ok(GroupControl::Reaction(emoji)) if emoji == "❤️"
        ));
    }

    #[test]
    fn newest_group_state_survives_control_queue_backpressure() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("GROUP-CALL"));
        assert_eq!(
            reg.apply_group_update(group_update(1)),
            GroupStateApply::Applied
        );
        let (tx, rx) = async_channel::bounded(2);
        reg.set_group_control_sender("GROUP-CALL", generation, Some(4), tx);
        assert!(matches!(
            rx.try_recv(),
            Ok(GroupControl::Update(update)) if update.transaction_id == 1
        ));

        assert_eq!(
            reg.apply_group_update(group_update(2)),
            GroupStateApply::Applied
        );
        assert!(reg.send_group_update_if_current("GROUP-CALL", generation, group_update(2)));
        assert!(matches!(
            rx.try_recv(),
            Ok(GroupControl::Update(update)) if update.transaction_id == 2
        ));

        assert_eq!(
            reg.apply_group_update(group_update(3)),
            GroupStateApply::Applied
        );
        assert!(reg.send_group_update_if_current("GROUP-CALL", generation, group_update(3)));
        assert!(reg.send_group_epoch_if_current("GROUP-CALL", generation, 3, vec![3; 32]));
        assert!(matches!(
            rx.try_recv(),
            Ok(GroupControl::Update(update)) if update.transaction_id == 3
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(GroupControl::Transition { update, epoch })
                if update.transaction_id == 3 && epoch.transaction_id == 3
        ));
    }

    #[test]
    fn roster_only_update_preserves_committed_relay_under_backpressure() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("GROUP-CALL"));
        let mut initial = group_update(1);
        initial.relay = Some(group_relay(1));
        assert_eq!(reg.apply_group_update(initial), GroupStateApply::Applied);
        let (tx, rx) = async_channel::bounded(1);
        reg.set_group_control_sender("GROUP-CALL", generation, Some(4), tx);
        let _ = rx.try_recv().expect("initial authoritative snapshot");

        let mut relay_refresh = group_update(2);
        relay_refresh.relay = Some(group_relay(2));
        assert_eq!(
            reg.apply_group_update(relay_refresh.clone()),
            GroupStateApply::Applied
        );
        assert!(reg.send_group_update_if_current("GROUP-CALL", generation, relay_refresh));

        let roster_only = group_update(3);
        assert_eq!(
            reg.apply_group_update(roster_only.clone()),
            GroupStateApply::Applied
        );
        assert!(reg.send_group_update_if_current("GROUP-CALL", generation, roster_only));

        assert!(matches!(
            rx.try_recv(),
            Ok(GroupControl::Update(update))
                if update.transaction_id == 3
                    && update.relay.as_ref().and_then(|relay| relay.transaction_id) == Some(2)
        ));
        assert!(
            rx.try_recv().is_err(),
            "the later committed snapshot must coalesce the relay refresh into one update"
        );
    }

    #[test]
    fn answering_device_is_set_once_and_generation_guarded() {
        let reg = CallRegistry::new();
        assert_eq!(reg.answering_device_if_current("CID", 0), None, "unknown");
        let g = reg.insert(session("CID"));
        assert_eq!(
            reg.answering_device_if_current("CID", g),
            None,
            "none until an accept"
        );
        let dev = Jid::new("222222222222222", Server::Lid).with_device(2);
        reg.set_answering_device("CID", dev.clone());
        assert_eq!(reg.answering_device_if_current("CID", g), Some(dev.clone()));
        // First answerer wins: a later accept from another device is ignored.
        let other = Jid::new("222222222222222", Server::Lid).with_device(5);
        reg.set_answering_device("CID", other);
        assert_eq!(reg.answering_device_if_current("CID", g), Some(dev.clone()));
        // A replacement under a new generation isolates the device: the stale generation reads None.
        let g2 = reg.insert(session("CID"));
        assert_ne!(g, g2);
        assert_eq!(
            reg.answering_device_if_current("CID", g),
            None,
            "a stale generation must not read the replacement's device"
        );
        assert_eq!(reg.answering_device_if_current("CID", g2), None);
    }

    #[test]
    fn media_loss_terminate_targets_the_current_signaling_destination() {
        let reg = CallRegistry::new();
        let peer = Jid::new("222222222222222", Server::Lid);
        let creator = Jid::new("111111111111111", Server::Lid);
        let g = reg.insert(session("CID"));
        assert_eq!(
            reg.terminate_targets_if_current("CID", g),
            Some((vec![peer.clone()], creator.clone())),
            "with nothing rung yet the offer's peer is the target"
        );
        let rung = vec![peer.clone().with_device(1), peer.clone().with_device(2)];
        reg.active_calls()
            .get_mut("CID")
            .unwrap()
            .session
            .ring_devices = rung.clone();
        assert_eq!(
            reg.terminate_targets_if_current("CID", g),
            Some((rung, creator.clone())),
            "before an answer every rung device is told"
        );
        let dev = peer.clone().with_device(2);
        reg.set_answering_device("CID", dev.clone());
        assert_eq!(
            reg.terminate_targets_if_current("CID", g),
            Some((vec![dev], creator.clone())),
            "an answered call terminates the device that answered"
        );
        reg.active_calls().get_mut("CID").unwrap().is_group_call = true;
        assert_eq!(
            reg.terminate_targets_if_current("CID", g),
            Some((vec![Jid::new("CID", Server::Call)], creator)),
            "a group call terminates through its call address"
        );
        assert_eq!(reg.terminate_targets_if_current("CID", g + 1), None);
    }

    #[test]
    fn media_readiness_hook_is_weak_and_generation_scoped() {
        let registry = Arc::new(CallRegistry::new());
        let stale = registry.insert(session("READY"));
        let hook = registry.direct_media_connected_hook(MediaSessionKey {
            call_id: "READY".into(),
            generation: stale,
        });
        let current = registry.insert(session("READY"));
        hook();
        assert!(!registry.media_connected_if_current("READY", current));
        assert_eq!(Arc::strong_count(&registry), 1);
        let hook = registry.direct_media_connected_hook(MediaSessionKey {
            call_id: "READY".into(),
            generation: current,
        });
        registry.remove_if_current("READY", current);
        hook();
        assert!(!registry.media_connected_if_current("READY", current));
    }

    #[test]
    fn promotion_rejects_a_delayed_direct_readiness_hook() {
        let registry = Arc::new(CallRegistry::new());
        let generation = registry.insert(session("PROMOTED"));
        let hook = registry.direct_media_connected_hook(MediaSessionKey {
            call_id: "PROMOTED".into(),
            generation,
        });
        registry
            .active_calls()
            .get_mut("PROMOTED")
            .unwrap()
            .is_group_call = true;
        assert!(!hook());
        assert!(!registry.media_connected_if_current("PROMOTED", generation));
    }

    #[test]
    fn group_call_cannot_borrow_direct_media_readiness() {
        let registry = CallRegistry::new();
        let generation = registry.insert_group(session("READY-GROUP"));
        assert!(!registry.direct_media_connected_if_current("READY-GROUP", generation));
        assert!(!registry.media_connected_if_current("READY-GROUP", generation));
    }

    #[test]
    fn refused_direct_rekey_does_not_latch_an_answering_device() {
        let reg = CallRegistry::new();
        let peer = Jid::new("222222222222222", Server::Lid);
        let creator = Jid::new("111111111111111", Server::Lid);
        let generation = reg.insert(CallSession::new_outgoing(
            "REFUSED",
            peer.clone(),
            creator.clone(),
        ));
        reg.media_session("REFUSED", generation)
            .unwrap()
            .close(crate::voip_control::MediaCloseReason::Local);
        assert!(
            !reg.accept_direct_if_current(
                "REFUSED",
                generation,
                &creator,
                peer.clone(),
                crate::voip_control::control::PeerAnswer::builder()
                    .answering_lid(peer.to_string())
                    .build(),
            )
            .now_or_never()
            .expect("uncontended answer")
        );
        assert_eq!(reg.answering_device_if_current("REFUSED", generation), None);
    }

    #[test]
    fn direct_accept_rejects_forged_identities_and_stale_generations() {
        let reg = CallRegistry::new();
        let peer = Jid::new("222222222222222", Server::Lid);
        let creator = Jid::new("111111111111111", Server::Lid);
        let session = || {
            let mut session =
                CallSession::new_outgoing("DIRECT-ANSWER", peer.clone(), creator.clone());
            assert!(session.transition_to(CallPhase::Calling));
            session
        };
        let stale = reg.insert(session());
        let current = reg.insert(session());
        let rx = reg
            .resident_session("DIRECT-ANSWER", current)
            .unwrap()
            .take_rekey_receiver()
            .unwrap();
        let answer = || {
            crate::voip_control::control::PeerAnswer::builder()
                .answering_lid(peer.with_device(2).to_string())
                .build()
        };
        assert!(
            !reg.accept_direct_if_current(
                "DIRECT-ANSWER",
                stale,
                &creator,
                peer.with_device(2),
                answer()
            )
            .now_or_never()
            .expect("uncontended answer")
        );
        assert!(
            !reg.accept_direct_if_current(
                "DIRECT-ANSWER",
                current,
                &peer,
                peer.with_device(2),
                answer()
            )
            .now_or_never()
            .expect("uncontended answer")
        );
        let forged_device = creator.with_device(2);
        let forged_answer = crate::voip_control::control::PeerAnswer::builder()
            .answering_lid(forged_device.to_string())
            .build();
        assert!(
            !reg.accept_direct_if_current(
                "DIRECT-ANSWER",
                current,
                &creator,
                forged_device,
                forged_answer
            )
            .now_or_never()
            .expect("uncontended answer")
        );
        assert!(
            rx.try_recv().is_err(),
            "rejected answers never reach the current media"
        );
        assert_eq!(reg.phase("DIRECT-ANSWER"), Some(CallPhase::Calling));
        assert!(
            reg.accept_direct_if_current(
                "DIRECT-ANSWER",
                current,
                &creator,
                peer.with_device(2),
                answer()
            )
            .now_or_never()
            .expect("uncontended answer")
        );
        assert_eq!(
            rx.try_recv().unwrap().answering_lid,
            peer.with_device(2).to_string()
        );
        assert_eq!(reg.phase("DIRECT-ANSWER"), Some(CallPhase::Connecting));
        let sibling = peer.with_device(3);
        let sibling_answer = crate::voip_control::control::PeerAnswer::builder()
            .answering_lid(sibling.to_string())
            .build();
        assert!(
            !reg.accept_direct_if_current(
                "DIRECT-ANSWER",
                current,
                &creator,
                sibling,
                sibling_answer
            )
            .now_or_never()
            .expect("uncontended answer")
        );
        assert!(rx.try_recv().is_err(), "first answering device wins");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn concurrent_direct_answers_wait_for_backend_acceptance_and_keep_their_generation() {
        use crate::voip_control::fake_backend::FakeMediaSession;
        use crate::voip_control::{MediaCloseReason, MediaEvent, MediaStats};
        use futures::executor::block_on;
        use std::sync::mpsc;

        struct GatedAnswerMedia {
            inner: Arc<FakeMediaSession>,
            first: Mutex<Option<Box<dyn FnOnce() -> bool + Send>>>,
        }
        impl VoipMediaSession for GatedAnswerMedia {
            fn submit(&self, command: MediaCommand) -> bool {
                let first = self.first.lock().unwrap().take();
                if first.is_some_and(|first| !first()) {
                    return false;
                }
                self.inner.submit(command)
            }
            fn group_update_fits(&self, update: &GroupCallUpdate, is_call_link: bool) -> bool {
                self.inner.group_update_fits(update, is_call_link)
            }
            fn stats(&self) -> MediaStats {
                self.inner.stats()
            }
            fn subscribe(&self) -> async_channel::Receiver<MediaEvent> {
                self.inner.subscribe()
            }
            fn close(&self, reason: MediaCloseReason) {
                self.inner.close(reason);
            }
        }

        for first_accepted in [false, true] {
            for replaced_while_pending in [false, true] {
                let reg = CallRegistry::new();
                let peer = Jid::new("222222222222222", Server::Lid);
                let creator = Jid::new("111111111111111", Server::Lid);
                let generation = reg.insert(session("PENDING-ANSWER"));
                let (media, _) = FakeMediaSession::new_with_key(MediaSessionKey {
                    call_id: "PENDING-ANSWER".into(),
                    generation,
                });
                let (entered, entered_rx) = mpsc::channel();
                let (release, release_rx) = mpsc::channel();
                reg.active_calls().get_mut("PENDING-ANSWER").unwrap().media =
                    Some(Arc::new(GatedAnswerMedia {
                        inner: media.clone(),
                        first: Mutex::new(Some(Box::new(move || {
                            entered.send(()).unwrap();
                            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                            first_accepted
                        }))),
                    }));
                let answer = |device: &Jid| {
                    crate::voip_control::control::PeerAnswer::builder()
                        .answering_lid(device.to_string())
                        .build()
                };
                let first_device = peer.with_device(2);
                let second_device = peer.with_device(3);
                std::thread::scope(|scope| {
                    let first = scope.spawn(|| {
                        block_on(reg.accept_direct_if_current(
                            "PENDING-ANSWER",
                            generation,
                            &creator,
                            first_device.clone(),
                            answer(&first_device),
                        ))
                    });
                    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    assert_eq!(
                        reg.answering_device_if_current("PENDING-ANSWER", generation),
                        None,
                        "the registry stays readable and exposes no provisional winner"
                    );
                    let mut second = std::pin::pin!(reg.accept_direct_if_current(
                        "PENDING-ANSWER",
                        generation,
                        &creator,
                        second_device.clone(),
                        answer(&second_device),
                    ));
                    assert!(
                        second.as_mut().now_or_never().is_none(),
                        "a contender must wait instead of being discarded"
                    );
                    let replacement = replaced_while_pending.then(|| {
                        let current = reg.insert(session("PENDING-ANSWER"));
                        assert!(
                            reg.accept_direct_if_current(
                                "PENDING-ANSWER",
                                current,
                                &creator,
                                peer.with_device(4),
                                answer(&peer.with_device(4)),
                            )
                            .now_or_never()
                            .expect("a replacement has its own transition lock")
                        );
                        current
                    });
                    release.send(()).unwrap();
                    assert_eq!(
                        first.join().unwrap(),
                        first_accepted && replacement.is_none()
                    );
                    assert_eq!(block_on(second), !first_accepted && replacement.is_none());
                    let (current, expected) = if let Some(current) = replacement {
                        (current, peer.with_device(4))
                    } else {
                        (
                            generation,
                            if first_accepted {
                                first_device.clone()
                            } else {
                                second_device.clone()
                            },
                        )
                    };
                    assert_eq!(
                        reg.answering_device_if_current("PENDING-ANSWER", current),
                        Some(expected)
                    );
                    assert_eq!(
                        media.record().commands.len(),
                        usize::from(first_accepted || replacement.is_none()),
                        "only an accepted answer reaches its captured media"
                    );
                });
            }
        }
    }

    #[test]
    fn signaling_event_commit_survives_queue_backpressure() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("CID"));
        let (event_tx, event_rx) = async_channel::bounded(1);
        let (ctl_tx, _ctl_rx) = video_control_channel();
        reg.set_video_channels("CID", generation, event_tx.clone(), ctl_tx, Box::new(|| {}));

        let event = || CallEvent::PeerVideoStateChanged {
            source: Jid::new("222222222222222", Server::Lid),
            call_creator: Jid::new("111111111111111", Server::Lid),
            state: VideoState::Enabled,
            orientation: None,
            upgrade_token: None,
        };
        let permit = reg.reserve_call_event("CID").expect("first reservation");
        assert!(
            reg.reserve_call_event("CID").is_none(),
            "only one typed ack may own the signaling slot"
        );
        assert!(
            event_rx.is_empty(),
            "reservation must not publish the event"
        );
        event_tx
            .try_send(CallEvent::RelayAllocated)
            .expect("fill the queue while the typed ack is in flight");
        assert!(permit.send(event()));
        assert!(matches!(
            event_rx.try_recv(),
            Ok(CallEvent::PeerVideoStateChanged { .. })
        ));
        assert!(
            reg.reserve_call_event("CID").is_none(),
            "publishing must not release the transition before its effects finish"
        );
        drop(permit);
        assert!(reg.reserve_call_event("CID").is_some());
        assert!(reg.reserve_call_event("UNKNOWN").is_none());
    }

    #[test]
    fn peer_video_event_accounts_for_both_jids_and_survives_capacity_one() {
        use crate::stats::HeapSize;

        for capacity in [1, 2] {
            let reg = CallRegistry::new();
            let generation = reg.insert(session("CID"));
            let (event_tx, event_rx) = async_channel::bounded(capacity);
            let (ctl_tx, _ctl_rx) = video_control_channel();
            reg.set_video_channels("CID", generation, event_tx, ctl_tx, Box::new(|| {}));
            let source = Jid::new("3".repeat(64), Server::Lid);
            let call_creator = Jid::new("4".repeat(64), Server::Lid);
            let expected_heap = source.heap_bytes() + call_creator.heap_bytes();
            let sourced = CallEvent::PeerVideoStateChanged {
                source,
                call_creator,
                state: VideoState::Stopped,
                orientation: Some(2),
                upgrade_token: None,
            };
            assert_eq!(sourced.heap_bytes(), expected_heap);
            assert!(expected_heap > 0);
            let permit = reg.reserve_call_event("CID").unwrap();
            assert!(permit.send(sourced.clone()));
            assert_eq!(event_rx.try_recv(), Ok(sourced));
            assert!(event_rx.is_empty());
        }
    }

    #[test]
    fn peer_upgrade_tokens_reject_cancel_request_aba() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("CID"));
        let first =
            match reg.apply_peer_video_state("CID", generation, VideoState::UpgradeRequestV2) {
                PeerVideoTransition::UpgradeRequested(token) => token,
                transition => panic!("unexpected transition: {transition:?}"),
            };
        assert!(reg.peer_video_request_is_current("CID", first));
        assert!(matches!(
            reg.apply_peer_video_state("CID", generation, VideoState::UpgradeCancel),
            PeerVideoTransition::Applied {
                teardown_local: true,
                ..
            }
        ));

        let second =
            match reg.apply_peer_video_state("CID", generation, VideoState::UpgradeRequestV2) {
                PeerVideoTransition::UpgradeRequested(token) => token,
                transition => panic!("unexpected transition: {transition:?}"),
            };
        assert_ne!(first, second);
        assert!(!reg.peer_video_request_is_current("CID", first));
        assert!(reg.peer_video_request_is_current("CID", second));
        assert!(!reg.complete_peer_video_request("CID", first));
        assert!(reg.peer_video_request_is_current("CID", second));
        assert!(reg.complete_peer_video_request("CID", second));
        assert_eq!(
            reg.video_states("CID", generation),
            Some((VideoState::Enabled, VideoState::Enabled))
        );
    }

    #[test]
    fn duplicate_peer_request_keeps_the_same_token() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("CID"));
        let request = |state| match reg.apply_peer_video_state("CID", generation, state) {
            PeerVideoTransition::UpgradeRequested(token) => token,
            transition => panic!("unexpected transition: {transition:?}"),
        };
        assert_eq!(
            request(VideoState::UpgradeRequest),
            request(VideoState::UpgradeRequestV2)
        );
    }

    #[test]
    fn stopped_is_directional_but_disabled_is_a_full_downgrade() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("CID"));
        let token =
            match reg.apply_peer_video_state("CID", generation, VideoState::UpgradeRequestV2) {
                PeerVideoTransition::UpgradeRequested(token) => token,
                transition => panic!("unexpected transition: {transition:?}"),
            };
        assert!(reg.complete_peer_video_request("CID", token));

        assert!(matches!(
            reg.apply_peer_video_state("CID", generation, VideoState::Stopped),
            PeerVideoTransition::Applied {
                teardown_local: false,
                ..
            }
        ));
        assert_eq!(
            reg.video_states("CID", generation),
            Some((VideoState::Enabled, VideoState::Stopped))
        );
        assert!(reg.snapshot("CID").expect("session").is_video);

        assert!(matches!(
            reg.apply_peer_video_state("CID", generation, VideoState::Disabled),
            PeerVideoTransition::Applied {
                teardown_local: true,
                ..
            }
        ));
        assert_eq!(
            reg.video_states("CID", generation),
            Some((VideoState::Disabled, VideoState::Disabled))
        );
        assert!(!reg.snapshot("CID").expect("session").is_video);
    }

    // An upgrade asked of a peer that is already video is unanswerable: the
    // receiver ignores it against its active direction, so beginning must
    // refuse rather than arm a timeout that kills both directions.
    #[test]
    fn begin_refuses_an_upgrade_the_peer_cannot_answer() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("CID"));
        assert!(matches!(
            reg.apply_peer_video_state("CID", generation, VideoState::Paused),
            PeerVideoTransition::Applied { .. }
        ));
        assert_eq!(
            reg.video_states("CID", generation),
            Some((VideoState::Disabled, VideoState::Paused))
        );
        assert!(
            reg.begin_local_video_request("CID", generation).is_none(),
            "a paused peer is still video: the 11 would be ignored and the timeout would kill both directions"
        );
    }

    // Same hole one step later: the peer went video mid-handshake, so
    // re-asking is as unanswerable as asking, and the refusal must leave the
    // outstanding request to the timeout's direction-local path.
    #[test]
    fn re_request_refuses_when_the_peer_went_video_mid_handshake() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("CID"));
        let first = reg
            .begin_local_video_request("CID", generation)
            .expect("begin on an audio call");
        assert!(matches!(
            reg.apply_peer_video_state("CID", generation, VideoState::Paused),
            PeerVideoTransition::Applied { .. }
        ));
        assert!(
            reg.re_request_local_video("CID", generation).is_none(),
            "re-asking an active peer is as unanswerable as asking"
        );
        assert!(
            reg.end_local_video_request("CID", generation, first),
            "the refusal must not disturb the outstanding request"
        );
    }

    // The timeout's direction-local half: our request went unanswered against
    // a peer that stayed video, so only our direction stands down. The peer
    // keeps its direction, the call stays video, and the genuine kill finds
    // nothing left to cancel.
    #[test]
    fn abort_stands_down_only_our_direction_against_an_active_peer() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("CID"));
        let epoch = reg
            .begin_local_video_request("CID", generation)
            .expect("begin on an audio call");
        assert!(!reg.abort_local_video_request("CID", generation, epoch.wrapping_add(1)));
        assert!(!reg.abort_local_video_request("CID", generation, epoch));
        assert!(matches!(
            reg.apply_peer_video_state("CID", generation, VideoState::Paused),
            PeerVideoTransition::Applied { .. }
        ));
        assert!(reg.abort_local_video_request("CID", generation, epoch));
        assert_eq!(
            reg.video_states("CID", generation),
            Some((VideoState::Stopped, VideoState::Paused))
        );
        assert!(
            reg.snapshot("CID").expect("session").is_video,
            "the peer's direction keeps the call video"
        );
        assert!(
            !reg.end_local_video_request("CID", generation, epoch),
            "the genuine kill must find no outstanding request"
        );
    }

    // The mute-path re-add: a stopped direction inside an already-video call
    // returns to enabled with no handshake epoch and no pending on either
    // side. The caller announces bare `Enabled`, which the peer applies
    // unconditionally.
    #[test]
    fn resume_re_adds_a_stopped_direction_without_a_handshake() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("CID"));
        assert!(reg.stop_local_video("CID", generation));
        assert!(matches!(
            reg.apply_peer_video_state("CID", generation, VideoState::Enabled),
            PeerVideoTransition::Applied { .. }
        ));
        assert_eq!(
            reg.video_states("CID", generation),
            Some((VideoState::Stopped, VideoState::Enabled))
        );
        assert_eq!(
            reg.resume_local_video("CID", generation),
            Some(VideoState::Stopped)
        );
        assert_eq!(
            reg.video_states("CID", generation),
            Some((VideoState::Enabled, VideoState::Enabled))
        );
        assert!(reg.snapshot("CID").expect("session").is_video);
    }

    // The re-add shares the upgrade rule: any inactive self direction with
    // an active peer is resumable, not just stopped-with-enabled. A paused
    // (or unknown) peer still holds the call video, and the begin path
    // refuses it for the same reason, so refusing resume too would leave no
    // path that enables local video at all.
    #[test]
    fn resume_re_adds_against_any_active_peer_direction() {
        for peer in [VideoState::Paused, VideoState::UnknownPeer] {
            let reg = CallRegistry::new();
            let generation = reg.insert(session("CID"));
            assert!(matches!(
                reg.apply_peer_video_state("CID", generation, peer),
                PeerVideoTransition::Applied { .. }
            ));
            assert_eq!(
                reg.resume_local_video("CID", generation),
                Some(VideoState::Disabled),
                "{peer:?}: an active peer keeps the call video whatever it sends"
            );
            assert_eq!(
                reg.video_states("CID", generation),
                Some((VideoState::Enabled, peer))
            );
        }
    }

    // No participant state feeds a group's negotiation, so its peer direction
    // reads disabled in a video group and cannot be what the re-add requires.
    #[test]
    fn group_promotion_retires_a_pending_direct_peer_request() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("GROUP-CALL"));
        let PeerVideoTransition::UpgradeRequested(token) =
            reg.apply_peer_video_state("GROUP-CALL", generation, VideoState::UpgradeRequestV2)
        else {
            panic!("expected a direct peer request");
        };
        let mut roster = group_update(1);
        roster.media = "video".to_string();
        assert_eq!(
            reg.apply_group_update_if_current(roster, generation),
            GroupStateApply::Applied
        );
        assert!(!reg.peer_video_request_is_current("GROUP-CALL", token));
        assert_eq!(
            reg.resume_local_video("GROUP-CALL", generation),
            Some(VideoState::Disabled)
        );
    }

    #[test]
    fn resume_enables_a_group_direction_without_an_active_peer() {
        let reg = CallRegistry::new();
        let generation = reg.insert_group(session("GROUP-CALL"));
        let mut video = group_update(1);
        video.media = "video".to_string();
        assert_eq!(
            reg.apply_group_update_if_current(video, generation),
            GroupStateApply::Applied
        );

        assert_eq!(
            reg.resume_local_video("GROUP-CALL", generation),
            Some(VideoState::Disabled)
        );
        assert_eq!(
            reg.video_states("GROUP-CALL", generation),
            Some((VideoState::Enabled, VideoState::Disabled))
        );
        assert_eq!(reg.resume_local_video("GROUP-CALL", generation), None);
    }

    // Resume is only the re-add: a fresh upgrade belongs on the begin path,
    // an in-flight upgrade stays on its timeout, and a pending peer request
    // belongs on the explicit accept.
    #[test]
    fn resume_refuses_without_a_resumable_direction() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("CID"));
        assert_eq!(reg.resume_local_video("CID", generation), None);

        let epoch = reg
            .begin_local_video_request("CID", generation)
            .expect("begin on an audio call");
        assert_eq!(reg.resume_local_video("CID", generation), None);
        assert!(reg.end_local_video_request("CID", generation, epoch));

        let token =
            match reg.apply_peer_video_state("CID", generation, VideoState::UpgradeRequestV2) {
                PeerVideoTransition::UpgradeRequested(token) => token,
                transition => panic!("unexpected transition: {transition:?}"),
            };
        assert_eq!(reg.resume_local_video("CID", generation), None);
        assert!(reg.complete_peer_video_request("CID", token));
        assert_eq!(reg.resume_local_video("CID", generation), None);
    }

    // A resume whose stanza never reaches the peer returns the negotiation
    // to what it held, so a retry stays a resume instead of wedging on an
    // enabled direction that is not sending.
    #[test]
    fn restore_returns_a_failed_resume_to_its_previous_direction() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("CID"));
        assert!(reg.stop_local_video("CID", generation));
        assert!(matches!(
            reg.apply_peer_video_state("CID", generation, VideoState::Enabled),
            PeerVideoTransition::Applied { .. }
        ));
        assert_eq!(
            reg.resume_local_video("CID", generation),
            Some(VideoState::Stopped)
        );
        assert!(reg.restore_self_video_state("CID", generation, VideoState::Stopped));
        assert_eq!(
            reg.video_states("CID", generation),
            Some((VideoState::Stopped, VideoState::Enabled))
        );
        assert!(reg.snapshot("CID").expect("session").is_video);
        assert!(!reg.restore_self_video_state("NOPE", generation, VideoState::Stopped));
    }

    // A re-request on an outstanding local upgrade mints a fresh epoch under
    // the reached state: the previous timeout goes inert on the epoch
    // mismatch instead of tearing down the newer request.
    #[test]
    fn re_request_mints_a_fresh_epoch_without_leaving_requested_state() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("CID"));
        assert!(
            reg.re_request_local_video("CID", generation).is_none(),
            "audio-only has nothing to re-request"
        );
        let first = reg
            .begin_local_video_request("CID", generation)
            .expect("begin");
        let (previous, second) = reg
            .re_request_local_video("CID", generation)
            .expect("re-request");
        assert_eq!(previous, Some(first));
        assert_ne!(first, second);
        assert!(!reg.end_local_video_request("CID", generation, first));
        assert_eq!(
            reg.video_states("CID", generation),
            Some((VideoState::UpgradeRequestV2, VideoState::Disabled))
        );
        assert!(reg.end_local_video_request("CID", generation, second));
    }

    #[test]
    fn rollback_re_request_restores_the_previous_epoch_only() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("CID"));
        let first = reg
            .begin_local_video_request("CID", generation)
            .expect("begin");
        let (previous, second) = reg
            .re_request_local_video("CID", generation)
            .expect("re-request");
        assert!(!reg.rollback_re_request("CID", generation, previous, first));
        assert!(reg.rollback_re_request("CID", generation, previous, second));
        assert!(reg.end_local_video_request("CID", generation, first));
    }

    #[test]
    fn local_request_timeout_epoch_cannot_end_a_newer_request() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("CID"));
        let first = reg
            .begin_local_video_request("CID", generation)
            .expect("first request");
        assert!(reg.end_local_video_request("CID", generation, first));
        let second = reg
            .begin_local_video_request("CID", generation)
            .expect("second request");
        assert_ne!(first, second);
        assert!(!reg.end_local_video_request("CID", generation, first));
        assert_eq!(
            reg.video_states("CID", generation),
            Some((VideoState::UpgradeRequestV2, VideoState::Disabled))
        );
        assert!(reg.end_local_video_request("CID", generation, second));
    }

    #[test]
    fn cancelling_a_local_request_is_a_full_native_downgrade() {
        let reg = CallRegistry::new();
        let mut video_session = session("CID");
        video_session.is_video = true;
        let generation = reg.insert(video_session);
        assert!(reg.stop_local_video("CID", generation));
        // The begin below needs an answerable peer: an upgrade asked of an
        // already-video direction is refused, so the peer stands down first.
        assert!(matches!(
            reg.apply_peer_video_state("CID", generation, VideoState::Stopped),
            PeerVideoTransition::Applied { .. }
        ));
        let epoch = reg
            .begin_local_video_request("CID", generation)
            .expect("local request");

        assert!(reg.end_local_video_request("CID", generation, epoch));
        assert_eq!(
            reg.video_states("CID", generation),
            Some((VideoState::Disabled, VideoState::Disabled))
        );
        assert!(!reg.snapshot("CID").expect("session").is_video);
    }

    #[test]
    fn video_teardown_runs_after_registry_unlock() {
        let reg = Arc::new(CallRegistry::new());
        let generation = reg.insert(session("CID"));
        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (ctl_tx, _ctl_rx) = video_control_channel();
        let lock_was_free = Arc::new(AtomicBool::new(false));
        reg.set_video_channels("CID", generation, event_tx, ctl_tx, {
            let reg = reg.clone();
            let lock_was_free = lock_was_free.clone();
            Box::new(move || {
                lock_was_free.store(reg.inner.try_lock().is_ok(), Ordering::SeqCst);
            })
        });

        assert!(reg.run_video_teardown("CID", generation));
        assert!(lock_was_free.load(Ordering::SeqCst));
        assert!(!reg.run_video_teardown("CID", generation));
    }

    #[test]
    fn authoritative_group_audio_downgrade_runs_video_teardown_after_unlock() {
        let reg = Arc::new(CallRegistry::new());
        let mut active = session("GROUP-CALL");
        active.is_video = true;
        let generation = reg.insert_group(active);
        let mut video = group_update(1);
        video.media = "video".to_string();
        assert_eq!(
            reg.apply_group_update_if_current(video, generation),
            GroupStateApply::Applied
        );

        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (ctl_tx, _ctl_rx) = video_control_channel();
        let teardown_calls = Arc::new(AtomicU64::new(0));
        reg.set_video_channels("GROUP-CALL", generation, event_tx, ctl_tx, {
            let reg = reg.clone();
            let teardown_calls = teardown_calls.clone();
            Box::new(move || {
                assert!(
                    reg.inner.try_lock().is_ok(),
                    "video teardown must run outside the registry lock"
                );
                teardown_calls.fetch_add(1, Ordering::SeqCst);
            })
        });

        let audio = group_update(2);
        assert_eq!(
            reg.apply_group_update_if_current(audio, generation),
            GroupStateApply::Applied
        );
        assert_eq!(
            reg.video_states("GROUP-CALL", generation),
            Some((VideoState::Disabled, VideoState::Disabled))
        );
        assert!(!reg.snapshot("GROUP-CALL").expect("active session").is_video);
        assert_eq!(teardown_calls.load(Ordering::SeqCst), 1);
        assert!(
            !reg.run_video_teardown("GROUP-CALL", generation),
            "the downgrade hook is one-shot until video endpoints are reattached"
        );
    }

    #[test]
    fn video_teardown_is_one_shot_until_rearmed() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("CID"));
        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (ctl_tx, _ctl_rx) = video_control_channel();
        let calls = Arc::new(AtomicU64::new(0));
        let hook = |calls: &Arc<AtomicU64>| {
            let calls = calls.clone();
            Box::new(move || {
                calls.fetch_add(1, Ordering::SeqCst);
            }) as VideoTeardownHook
        };
        reg.set_video_channels("CID", generation, event_tx, ctl_tx, hook(&calls));

        assert!(reg.run_video_teardown("CID", generation));
        assert!(!reg.run_video_teardown("CID", generation));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        assert!(reg.set_video_teardown("CID", generation, hook(&calls)));
        assert!(reg.run_video_teardown("CID", generation));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(reg.remove_if_current("CID", generation));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    /// Both directions of the same fact. An incoming call learns the peer's
    /// rotation from the `<offer>`, long before there is a plane to apply it
    /// to; an outgoing one learns it from the `<accept>`, by which time
    /// `set_video_channels` has already run and there is nothing left to drain
    /// the pending value. Storing it in the second case is silently losing it.
    #[test]
    fn peer_orientation_waits_for_a_plane_and_goes_straight_through_once_there_is_one() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("CID"));
        let peer = Jid::new("222222222222222", Server::Lid).with_device(3);
        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (ctl_tx, ctl_rx) = video_control_channel();

        assert!(reg.set_peer_video_orientation("CID", generation, &peer, 3));
        assert!(
            ctl_rx.try_recv().is_err(),
            "no plane yet, so nothing to send it to"
        );
        assert!(
            !reg.set_peer_video_orientation("CID", generation, &peer, 4),
            "out of range is not announced, never folded"
        );

        reg.set_video_channels("CID", generation, event_tx, ctl_tx, Box::new(|| {}));
        assert_eq!(ctl_rx.try_recv(), Ok(VideoControl::SetOrientation(3)));

        reg.set_answering_device("CID", peer.clone());
        assert!(reg.set_peer_video_orientation("CID", generation, &peer, 1));
        assert_eq!(
            ctl_rx.try_recv(),
            Ok(VideoControl::SetOrientation(1)),
            "the accept's rotation reaches the attached plane, not a pending slot"
        );

        let sibling = Jid::new("222222222222222", Server::Lid).with_device(9);
        assert!(!reg.set_peer_video_orientation("CID", generation, &sibling, 2));
        assert!(
            ctl_rx.try_recv().is_err(),
            "a device that lost the answer race must not rotate the winner's picture"
        );

        // A replacement plane starts upright unless it is told, and the peer
        // has no reason to announce a rotation it has not changed.
        let (replacement_tx, replacement_rx) = video_control_channel();
        let (event_tx, _event_rx) = async_channel::bounded(1);
        reg.set_video_channels("CID", generation, event_tx, replacement_tx, Box::new(|| {}));
        assert_eq!(
            replacement_rx.try_recv(),
            Ok(VideoControl::SetOrientation(1)),
            "the rotation already delivered once is still the peer's rotation"
        );

        let newer = reg.insert(session("CID"));
        assert!(!reg.set_peer_video_orientation("CID", generation, &peer, 2));
        assert!(reg.set_peer_video_orientation("CID", newer, &peer, 2));
    }

    /// A group call stamps each frame from a per-participant map, so the
    /// plane-wide control would land where the group path never looks.
    #[test]
    fn a_group_call_routes_the_peers_rotation_to_its_participant_slot() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let mut session =
            CallSession::new_incoming("GID", Jid::new("GID", Server::Call), creator.clone());
        let offering_device = creator.clone().with_device(4);
        session.peer_video_orientation = Some((offering_device.clone(), 2));
        session.group = Some(group_update(1));
        let generation = reg.insert(session);
        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (ctl_tx, ctl_rx) = video_control_channel();

        reg.set_video_channels("GID", generation, event_tx, ctl_tx, Box::new(|| {}));
        assert_eq!(
            ctl_rx.try_recv(),
            Ok(VideoControl::SetParticipantOrientation {
                participant: offering_device,
                orientation: 2,
            }),
            "the rotation belongs to the device that announced it, not its user"
        );

        // No answer race to lose in a group call: every participant announces
        // for itself.
        let joiner = Jid::new("333333333333333", Server::Lid).with_device(2);
        reg.set_answering_device("GID", Jid::new("444444444444444", Server::Lid));
        assert!(reg.set_peer_video_orientation("GID", generation, &joiner, 1));
        assert_eq!(
            ctl_rx.try_recv(),
            Ok(VideoControl::SetParticipantOrientation {
                participant: joiner.clone(),
                orientation: 1,
            })
        );
    }

    /// A rotation can arrive before the roster admitting its sender, and an
    /// unrelated snapshot lands in between. That snapshot is not evidence the
    /// sender left -- only that nobody has admitted them yet -- so the rotation
    /// waits for the roster that names them.
    #[test]
    fn a_rotation_waits_through_a_roster_that_does_not_name_its_sender_yet() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let other = Jid::new("444444444444444", Server::Lid);
        let latecomer = Jid::new("222222222222222", Server::Lid);
        let pn = Jid::new("5511999990000", Server::Pn);
        let participant = |jid: &Jid, pn: Option<Jid>, pid: u32| GroupCallParticipant {
            jid: jid.clone(),
            pn,
            state: Some("connected".to_string()),
            participant_type: None,
            error: None,
            devices: vec![GroupCallDevice {
                jid: jid.clone().with_device(1),
                platform: None,
                pid: Some(pid),
                capability_version: None,
                capability: Vec::new(),
            }],
        };

        let mut session =
            CallSession::new_outgoing("GID", Jid::new("GID", Server::Call), creator.clone());
        let mut alone = group_update(1);
        alone.call_id = "GID".to_string();
        session.group = Some(alone);
        let generation = reg.insert(session);
        assert!(reg.set_peer_video_orientation("GID", generation, &pn, 3));

        // Somebody else joins first.
        let mut interim = group_update(2);
        interim.call_id = "GID".to_string();
        interim.participants.push(participant(&other, None, 9));
        assert_eq!(reg.apply_group_update(interim), GroupStateApply::Applied);

        // Now the announcer is admitted.
        let mut admitted = group_update(3);
        admitted.call_id = "GID".to_string();
        admitted.participants.push(participant(&other, None, 9));
        admitted
            .participants
            .push(participant(&latecomer, Some(pn), 1));
        assert_eq!(reg.apply_group_update(admitted), GroupStateApply::Applied);

        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (ctl_tx, ctl_rx) = video_control_channel();
        reg.set_video_channels("GID", generation, event_tx, ctl_tx, Box::new(|| {}));
        assert_eq!(
            ctl_rx.try_recv(),
            Ok(VideoControl::SetParticipantOrientation {
                participant: latecomer,
                orientation: 3,
            }),
            "the announcement survived the snapshot that could not name it"
        );
    }

    /// With the plane already up, an alias announcement reaches the engine
    /// under the alias -- and the engine drops it on the next roster, which
    /// knows only roster identities. The roster that renames it here has to say
    /// it again, or those frames go upright until the peer rotates once more.
    #[test]
    fn a_roster_that_renames_a_rotation_says_it_again_to_the_plane() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let lid = Jid::new("222222222222222", Server::Lid);
        let pn = Jid::new("5511999990000", Server::Pn);

        let mut session =
            CallSession::new_outgoing("GID", Jid::new("GID", Server::Call), creator.clone());
        let mut alone = group_update(1);
        alone.call_id = "GID".to_string();
        session.group = Some(alone);
        let generation = reg.insert(session);

        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (ctl_tx, ctl_rx) = video_control_channel();
        reg.set_video_channels("GID", generation, event_tx, ctl_tx, Box::new(|| {}));

        // Announced while the roster still cannot name the sender: the engine
        // hears the alias.
        assert!(reg.set_peer_video_orientation("GID", generation, &pn, 3));
        assert_eq!(
            ctl_rx.try_recv(),
            Ok(VideoControl::SetParticipantOrientation {
                participant: pn.clone(),
                orientation: 3,
            })
        );

        let mut joined = group_update(2);
        joined.call_id = "GID".to_string();
        joined.participants.push(GroupCallParticipant {
            jid: lid.clone(),
            pn: Some(pn),
            state: Some("connected".to_string()),
            participant_type: None,
            error: None,
            devices: vec![GroupCallDevice {
                jid: lid.clone().with_device(1),
                platform: None,
                pid: Some(1),
                capability_version: None,
                capability: Vec::new(),
            }],
        });
        assert_eq!(reg.apply_group_update(joined), GroupStateApply::Applied);

        assert_eq!(
            ctl_rx.try_recv(),
            Ok(VideoControl::SetParticipantOrientation {
                participant: lid,
                orientation: 3,
            }),
            "the rotation is restated under the name the engine keeps"
        );
    }

    /// An `<accept>` can reach the registry before the roster naming its
    /// sender: the rotation is kept under the name it arrived with, and the
    /// roster that lands next is what gives it the name playout reads.
    #[test]
    fn a_rotation_announced_before_the_roster_takes_the_rosters_name() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let lid = Jid::new("222222222222222", Server::Lid);
        let pn = Jid::new("5511999990000", Server::Pn);

        let mut session =
            CallSession::new_outgoing("GID", Jid::new("GID", Server::Call), creator.clone());
        let mut alone = group_update(1);
        alone.call_id = "GID".to_string();
        session.group = Some(alone);
        let generation = reg.insert(session);

        // Announced under a phone number the roster has never mentioned.
        assert!(reg.set_peer_video_orientation("GID", generation, &pn, 3));

        let mut joined = group_update(2);
        joined.call_id = "GID".to_string();
        joined.participants.push(GroupCallParticipant {
            jid: lid.clone(),
            pn: Some(pn.clone()),
            state: Some("connected".to_string()),
            participant_type: None,
            error: None,
            devices: vec![GroupCallDevice {
                jid: lid.clone().with_device(1),
                platform: None,
                pid: Some(1),
                capability_version: None,
                capability: Vec::new(),
            }],
        });
        assert_eq!(reg.apply_group_update(joined), GroupStateApply::Applied);

        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (ctl_tx, ctl_rx) = video_control_channel();
        reg.set_video_channels("GID", generation, event_tx, ctl_tx, Box::new(|| {}));
        assert_eq!(
            ctl_rx.try_recv(),
            Ok(VideoControl::SetParticipantOrientation {
                participant: lid.clone(),
                orientation: 3,
            }),
            "the roster renamed it rather than leaving it under the alias"
        );

        // And the two spellings are one participant: announcing under the LID
        // now replaces that value instead of accumulating beside it.
        assert!(reg.set_peer_video_orientation("GID", generation, &lid, 1));
        let _ = ctl_rx.try_recv();
        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (replacement_tx, replacement_rx) = video_control_channel();
        reg.set_video_channels("GID", generation, event_tx, replacement_tx, Box::new(|| {}));
        let replayed = std::iter::from_fn(|| replacement_rx.try_recv().ok()).collect::<Vec<_>>();
        assert_eq!(
            replayed,
            vec![VideoControl::SetParticipantOrientation {
                participant: lid,
                orientation: 1,
            }]
        );
    }

    /// A call that runs long enough sees participants come and go, and a
    /// rotation kept for somebody who left is both unbounded growth and a
    /// rotation a replacement plane would be told about.
    #[test]
    fn a_departed_participants_rotation_retires_with_the_roster() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let stayer = Jid::new("222222222222222", Server::Lid);
        let leaver = Jid::new("333333333333333", Server::Lid);
        let roster = |present: Vec<&Jid>, transaction| {
            let mut update = group_update(transaction);
            update.call_id = "GID".to_string();
            update.participants = present
                .into_iter()
                .enumerate()
                .map(|(index, jid)| GroupCallParticipant {
                    jid: jid.clone(),
                    pn: None,
                    state: Some("connected".to_string()),
                    participant_type: None,
                    error: None,
                    devices: vec![GroupCallDevice {
                        jid: jid.clone().with_device(1),
                        platform: None,
                        pid: Some(index as u32 + 1),
                        capability_version: None,
                        capability: Vec::new(),
                    }],
                })
                .collect();
            update
        };

        let mut session =
            CallSession::new_outgoing("GID", Jid::new("GID", Server::Call), creator.clone());
        session.group = Some(roster(vec![&creator, &stayer, &leaver], 1));
        let generation = reg.insert(session);
        assert!(reg.set_peer_video_orientation(
            "GID",
            generation,
            &stayer.clone().with_device(1),
            1
        ));
        assert!(reg.set_peer_video_orientation(
            "GID",
            generation,
            &leaver.clone().with_device(1),
            2
        ));

        assert_eq!(
            reg.apply_group_update(roster(vec![&creator, &stayer], 2)),
            GroupStateApply::Applied
        );

        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (ctl_tx, ctl_rx) = video_control_channel();
        reg.set_video_channels("GID", generation, event_tx, ctl_tx, Box::new(|| {}));
        let replayed = std::iter::from_fn(|| ctl_rx.try_recv().ok()).collect::<Vec<_>>();
        assert_eq!(
            replayed,
            vec![VideoControl::SetParticipantOrientation {
                participant: stayer.with_device(1),
                orientation: 1,
            }],
            "only the participant still on the call is replayed"
        );
    }

    /// A group offer names its announcer in the roster it carries, so the
    /// rotation it seeds is a roster-known one. Filed as never-named, its
    /// owner's departure would read as a sender not admitted yet and the
    /// rotation would outlive the call it belongs to.
    #[test]
    fn a_rotation_seeded_by_the_offer_retires_with_its_participant() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let leaver = Jid::new("222222222222222", Server::Lid);
        let roster = |present: Vec<&Jid>, transaction| {
            let mut update = group_update(transaction);
            update.call_id = "GID".to_string();
            update.participants = present
                .into_iter()
                .map(|jid| GroupCallParticipant {
                    jid: jid.clone(),
                    pn: None,
                    state: Some("connected".to_string()),
                    participant_type: None,
                    error: None,
                    devices: Vec::new(),
                })
                .collect();
            update
        };

        let mut session =
            CallSession::new_outgoing("GID", Jid::new("GID", Server::Call), creator.clone());
        session.group = Some(roster(vec![&creator, &leaver], 1));
        session.peer_video_orientation = Some((leaver.clone(), 2));
        let generation = reg.insert(session);

        assert_eq!(
            reg.apply_group_update(roster(vec![&creator], 2)),
            GroupStateApply::Applied
        );

        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (ctl_tx, ctl_rx) = video_control_channel();
        reg.set_video_channels("GID", generation, event_tx, ctl_tx, Box::new(|| {}));
        assert!(
            ctl_rx.try_recv().is_err(),
            "a participant that left takes its rotation with it"
        );
    }

    /// One slot cannot hold both, and the caller is owed the truth about which
    /// of the two the consumer will see.
    #[test]
    fn a_single_slot_queue_keeps_the_request_and_says_the_event_was_lost() {
        let (tx, rx) = async_channel::bounded(1);
        assert!(force_send_call_event(&tx, CallEvent::VideoKeyframeNeeded));
        assert!(
            !force_send_call_event(&tx, CallEvent::RelayAllocated),
            "the lifecycle event did not survive the request going back"
        );
        assert_eq!(rx.try_recv(), Ok(CallEvent::VideoKeyframeNeeded));
        assert_eq!(rx.try_recv(), Err(async_channel::TryRecvError::Empty));

        // With room to shed something else, the request goes back at that
        // entry's cost and the forced event really did land.
        let (tx, rx) = async_channel::bounded(2);
        assert!(force_send_call_event(&tx, CallEvent::VideoKeyframeNeeded));
        assert!(force_send_call_event(
            &tx,
            CallEvent::GroupControlRejected {
                control: crate::voip_control::MediaGroupControlKind::Update,
            }
        ));
        assert!(force_send_call_event(&tx, CallEvent::RelayAllocated));
        let kept = std::iter::from_fn(|| rx.try_recv().ok()).collect::<Vec<_>>();
        assert_eq!(
            kept,
            vec![CallEvent::RelayAllocated, CallEvent::VideoKeyframeNeeded],
            "the diagnostic is what the lifecycle event cost, not the request"
        );
    }

    /// Both spellings of one participant can be held at once while the roster
    /// can name neither. The roster that names them merges the two, and the
    /// merge has to keep the rotation announced last -- which is not the one
    /// that sits later in the list, since an update lands in place.
    #[test]
    fn merging_two_pre_roster_aliases_keeps_the_newest_rotation() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let lid = Jid::new("222222222222222", Server::Lid);
        let pn = Jid::new("5511999990000", Server::Pn);
        let mut session =
            CallSession::new_outgoing("GID", Jid::new("GID", Server::Call), creator.clone());
        let mut empty = group_update(1);
        empty.call_id = "GID".to_string();
        empty.participants.clear();
        session.group = Some(empty);
        let generation = reg.insert(session);

        // Neither spelling is in the roster yet, so both are held as announced.
        assert!(reg.set_peer_video_orientation("GID", generation, &lid, 1));
        assert!(reg.set_peer_video_orientation("GID", generation, &pn, 2));
        assert!(reg.set_peer_video_orientation("GID", generation, &lid, 3));

        let mut admitted = group_update(2);
        admitted.call_id = "GID".to_string();
        admitted.participants = vec![GroupCallParticipant {
            jid: lid.clone(),
            pn: Some(pn),
            state: Some("connected".to_string()),
            participant_type: None,
            error: None,
            devices: Vec::new(),
        }];
        assert_eq!(reg.apply_group_update(admitted), GroupStateApply::Applied);

        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (ctl_tx, ctl_rx) = video_control_channel();
        reg.set_video_channels("GID", generation, event_tx, ctl_tx, Box::new(|| {}));
        let replayed = std::iter::from_fn(|| ctl_rx.try_recv().ok()).collect::<Vec<_>>();
        assert_eq!(
            replayed,
            vec![VideoControl::SetParticipantOrientation {
                participant: lid,
                orientation: 3,
            }],
            "one slot, holding what the participant announced last"
        );
    }

    /// A companion device can be routed by phone number -- `number:3@s.whatsapp.net`
    /// -- while the roster spells the same device in LID. The rotation has to
    /// reach the LID device slot, the only one playout reads.
    #[test]
    fn a_device_qualified_pn_alias_lands_on_the_rosters_device() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let lid = Jid::new("222222222222222", Server::Lid);
        let pn = Jid::new("5511999990000", Server::Pn);
        let mut update = group_update(1);
        update.call_id = "GID".to_string();
        update.participants.push(GroupCallParticipant {
            jid: lid.clone(),
            pn: Some(pn.clone()),
            state: Some("connected".to_string()),
            participant_type: None,
            error: None,
            devices: vec![GroupCallDevice {
                jid: lid.clone().with_device(3),
                platform: None,
                pid: Some(3),
                capability_version: None,
                capability: Vec::new(),
            }],
        });
        let mut session =
            CallSession::new_outgoing("GID", Jid::new("GID", Server::Call), creator.clone());
        session.group = Some(update);
        let generation = reg.insert(session);
        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (ctl_tx, ctl_rx) = video_control_channel();
        reg.set_video_channels("GID", generation, event_tx, ctl_tx, Box::new(|| {}));

        assert!(reg.set_peer_video_orientation("GID", generation, &pn.clone().with_device(3), 1));
        assert_eq!(
            ctl_rx.try_recv(),
            Ok(VideoControl::SetParticipantOrientation {
                participant: lid.clone().with_device(3),
                orientation: 1,
            })
        );

        // A device the roster does not carry yet keeps its own identity: the
        // bare participant is every sibling's fallback slot, so borrowing it
        // would rotate cameras nobody announced for.
        assert!(reg.set_peer_video_orientation("GID", generation, &pn.clone().with_device(9), 2));
        assert_eq!(
            ctl_rx.try_recv(),
            Ok(VideoControl::SetParticipantOrientation {
                participant: pn.clone().with_device(9),
                orientation: 2,
            })
        );

        // And it moves onto the roster's device once that device is admitted.
        let mut admitted = group_update(2);
        admitted.call_id = "GID".to_string();
        admitted.participants.push(GroupCallParticipant {
            jid: lid.clone(),
            pn: Some(pn),
            state: Some("connected".to_string()),
            participant_type: None,
            error: None,
            devices: [3u16, 9]
                .into_iter()
                .map(|device| GroupCallDevice {
                    jid: lid.clone().with_device(device),
                    platform: None,
                    pid: Some(u32::from(device)),
                    capability_version: None,
                    capability: Vec::new(),
                })
                .collect(),
        });
        assert_eq!(reg.apply_group_update(admitted), GroupStateApply::Applied);
        let replayed = std::iter::from_fn(|| ctl_rx.try_recv().ok()).collect::<Vec<_>>();
        assert!(
            replayed.contains(&VideoControl::SetParticipantOrientation {
                participant: lid.clone().with_device(9),
                orientation: 2,
            }),
            "the admitted device takes over the rotation its alias was holding: {replayed:?}"
        );
    }

    /// Two spellings of one participant must not occupy two retained slots: a
    /// later snapshot renames both to the same identity and merges them in the
    /// order they were pushed, so a stale alias would bury the newest rotation.
    #[test]
    fn an_alias_and_the_rosters_name_share_one_retained_rotation() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let lid = Jid::new("222222222222222", Server::Lid);
        let pn = Jid::new("5511999990000", Server::Pn);
        let roster = |transaction| {
            let mut update = group_update(transaction);
            update.call_id = "GID".to_string();
            update.participants = vec![GroupCallParticipant {
                jid: lid.clone(),
                pn: Some(pn.clone()),
                state: Some("connected".to_string()),
                participant_type: None,
                error: None,
                devices: Vec::new(),
            }];
            update
        };
        let mut session =
            CallSession::new_outgoing("GID", Jid::new("GID", Server::Call), creator.clone());
        session.group = Some(roster(1));
        let generation = reg.insert(session);

        // The roster's name, then the alias, then a newer word under the name.
        assert!(reg.set_peer_video_orientation("GID", generation, &lid, 2));
        assert!(reg.set_peer_video_orientation("GID", generation, &pn, 1));
        assert!(reg.set_peer_video_orientation("GID", generation, &lid, 3));

        // A fresh snapshot is what would merge two slots into one.
        assert_eq!(reg.apply_group_update(roster(2)), GroupStateApply::Applied);

        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (ctl_tx, ctl_rx) = video_control_channel();
        reg.set_video_channels("GID", generation, event_tx, ctl_tx, Box::new(|| {}));
        let replayed = std::iter::from_fn(|| ctl_rx.try_recv().ok()).collect::<Vec<_>>();
        assert_eq!(
            replayed,
            vec![VideoControl::SetParticipantOrientation {
                participant: lid,
                orientation: 3,
            }],
            "one slot, holding the rotation announced last"
        );
    }

    /// The engine files rotation under the roster's identities, so a rotation
    /// announced by any other spelling of the same participant -- a PN alias on
    /// the `<accept>`'s routing, say -- has to be translated on the way in or it
    /// lands in a slot playout never reads.
    #[test]
    fn a_group_rotation_is_filed_under_the_rosters_name_for_the_announcer() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let lid = Jid::new("222222222222222", Server::Lid);
        let pn = Jid::new("5511999990000", Server::Pn);
        let mut update = group_update(1);
        update.call_id = "GID".to_string();
        update.participants.push(GroupCallParticipant {
            jid: lid.clone(),
            pn: Some(pn.clone()),
            state: Some("connected".to_string()),
            participant_type: None,
            error: None,
            devices: vec![GroupCallDevice {
                jid: lid.clone().with_device(4),
                platform: None,
                pid: Some(4),
                capability_version: None,
                capability: Vec::new(),
            }],
        });
        let mut session =
            CallSession::new_outgoing("GID", Jid::new("GID", Server::Call), creator.clone());
        session.group = Some(update);
        let generation = reg.insert(session);
        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (ctl_tx, ctl_rx) = video_control_channel();
        reg.set_video_channels("GID", generation, event_tx, ctl_tx, Box::new(|| {}));

        // A device the roster carries: keyed by that device.
        assert!(reg.set_peer_video_orientation("GID", generation, &lid.clone().with_device(4), 1));
        assert_eq!(
            ctl_rx.try_recv(),
            Ok(VideoControl::SetParticipantOrientation {
                participant: lid.clone().with_device(4),
                orientation: 1,
            })
        );

        // The same participant under its phone number: keyed by the roster's LID.
        assert!(reg.set_peer_video_orientation("GID", generation, &pn, 2));
        assert_eq!(
            ctl_rx.try_recv(),
            Ok(VideoControl::SetParticipantOrientation {
                participant: lid,
                orientation: 2,
            })
        );
    }

    /// Several participants can answer in the window between registration and
    /// the media plane attaching, and one slot would keep only the last.
    #[test]
    fn every_group_participant_that_announced_early_is_replayed_to_the_plane() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let mut session =
            CallSession::new_outgoing("GID", Jid::new("GID", Server::Call), creator.clone());
        session.group = Some(group_update(1));
        let generation = reg.insert(session);

        let first = Jid::new("222222222222222", Server::Lid).with_device(1);
        let second = Jid::new("333333333333333", Server::Lid).with_device(5);
        assert!(reg.set_peer_video_orientation("GID", generation, &first, 1));
        assert!(reg.set_peer_video_orientation("GID", generation, &second, 3));
        // The later word from one participant replaces its own, nobody else's.
        assert!(reg.set_peer_video_orientation("GID", generation, &first, 2));

        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (ctl_tx, ctl_rx) = video_control_channel();
        reg.set_video_channels("GID", generation, event_tx, ctl_tx, Box::new(|| {}));

        let mut delivered = Vec::new();
        while let Ok(VideoControl::SetParticipantOrientation {
            participant,
            orientation,
        }) = ctl_rx.try_recv()
        {
            delivered.push((participant, orientation));
        }
        delivered.sort_by_key(|(announcer, _)| announcer.to_string());
        assert_eq!(delivered, vec![(first, 2), (second, 3)]);
    }

    #[test]
    fn video_mutations_are_generation_guarded_and_orientation_is_advisory() {
        let reg = CallRegistry::new();
        let stale = reg.insert(session("CID"));
        let current = reg.insert(session("CID"));
        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (ctl_tx, ctl_rx) = video_control_channel();
        let teardown_calls = Arc::new(AtomicU64::new(0));
        reg.set_video_channels("CID", current, event_tx, ctl_tx, {
            let teardown_calls = teardown_calls.clone();
            Box::new(move || {
                teardown_calls.fetch_add(1, Ordering::SeqCst);
            })
        });

        assert!(reg.set_is_video("CID", current, true));
        assert!(!reg.set_is_video("CID", stale, false));
        assert!(reg.snapshot("CID").expect("session").is_video);
        assert!(!reg.run_video_teardown("CID", stale));
        assert_eq!(teardown_calls.load(Ordering::SeqCst), 0);

        reg.send_video_ctl("CID", current, VideoControl::Disable);
        for orientation in 0..100u8 {
            reg.send_video_ctl(
                "CID",
                current,
                VideoControl::SetOrientation(orientation % 4),
            );
        }
        reg.send_video_ctl("CID", current, VideoControl::Enable);
        reg.send_video_ctl("CID", current, VideoControl::RequireKeyframe);
        assert_eq!(ctl_rx.try_recv(), Ok(VideoControl::Disable));
        assert_eq!(ctl_rx.try_recv(), Ok(VideoControl::Enable));
        assert_eq!(ctl_rx.try_recv(), Ok(VideoControl::RequireKeyframe));
        assert_eq!(ctl_rx.try_recv(), Ok(VideoControl::SetOrientation(3)));

        reg.send_video_ctl("CID", stale, VideoControl::Disable);
        assert!(ctl_rx.try_recv().is_err());
    }

    #[test]
    fn removal_releases_video_endpoints_after_registry_unlock() {
        let reg = Arc::new(CallRegistry::new());
        let generation = reg.insert(session("CID"));
        let (event_tx, _event_rx) = async_channel::bounded(1);
        let (ctl_tx, _ctl_rx) = video_control_channel();
        let calls = Arc::new(AtomicU64::new(0));
        reg.set_video_channels("CID", generation, event_tx, ctl_tx, {
            let reg = reg.clone();
            let calls = calls.clone();
            Box::new(move || {
                assert!(reg.inner.try_lock().is_ok());
                calls.fetch_add(1, Ordering::SeqCst);
            })
        });

        assert!(reg.remove_if_current("CID", generation));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn ended_notify_fires_on_removal_even_without_a_media_task() {
        let reg = CallRegistry::new();
        let fired = Arc::new(AtomicBool::new(false));
        let g = reg.insert(session("CID"));
        reg.set_ended_notify("CID", g, {
            let fired = fired.clone();
            move || fired.store(true, Ordering::SeqCst)
        });
        // No media task attached (the connect-window case).
        assert!(reg.remove_if_current("CID", g));
        assert!(
            fired.load(Ordering::SeqCst),
            "removing a task-less entry must wake its wait_ended() via the on_terminal hook"
        );
    }

    #[test]
    fn ended_notify_is_generation_guarded_and_fires_via_abort_all() {
        let reg = CallRegistry::new();
        // A stale generation must not attach the hook.
        let stale = Arc::new(AtomicBool::new(false));
        let g = reg.insert(session("CID"));
        reg.set_ended_notify("CID", g + 99, {
            let stale = stale.clone();
            move || stale.store(true, Ordering::SeqCst)
        });
        // The live generation attaches it; abort_all (disconnect) fires it.
        let fired = Arc::new(AtomicBool::new(false));
        reg.set_ended_notify("CID", g, {
            let fired = fired.clone();
            move || fired.store(true, Ordering::SeqCst)
        });
        reg.abort_all();
        assert!(
            fired.load(Ordering::SeqCst),
            "abort_all must fire on_terminal"
        );
        assert!(
            !stale.load(Ordering::SeqCst),
            "a stale-generation hook must never have been attached"
        );
    }

    /// An abort handle that flips a shared flag, so a test can assert the registry actually aborts
    /// the stored handle (the runtime-agnostic analog of asserting a tokio task was cancelled).
    fn flag_handle(flag: &Arc<AtomicBool>) -> AbortHandle {
        let flag = flag.clone();
        AbortHandle::new(move || flag.store(true, Ordering::SeqCst))
    }

    // The caller-side half of the #1105 fix: a peer that answers without announcing MLow selects
    // standard Opus, and the drive loop applies it before the first inbound packet.
    #[test]
    fn a_peer_that_clears_the_mlow_bit_selects_opus_for_a_live_call() {
        use crate::stanza::call::CapabilityBit;
        use crate::voip_control::MediaAudioCodec as AudioCodec;

        let reg = CallRegistry::new();
        let mut s = session("CID");
        s.audio_format = Some(crate::voip_control::MediaAudioFormat::MLOW_16KHZ_60MS);
        reg.insert(s);
        assert_eq!(
            reg.peer_selected_audio_codec("CID", CapabilityBit::Clear),
            Some(AudioCodec::Opus)
        );
        assert_eq!(
            reg.peer_selected_audio_codec("CID", CapabilityBit::Set),
            None,
            "both sides asked for MLow, so nothing changes"
        );
        assert_eq!(
            reg.peer_selected_audio_codec("CID", CapabilityBit::Unknown),
            None,
            "a peer that announced nothing resets nothing"
        );
    }

    // A consumer that deliberately configured native Opus must not be dragged back to MLow just
    // because the peer happens to support it. The gate is an AND, and we are one of its inputs.
    #[test]
    fn a_locally_chosen_opus_call_is_never_pulled_back_to_mlow() {
        use crate::stanza::call::CapabilityBit;

        let reg = CallRegistry::new();
        let mut s = session("CID");
        s.audio_format = Some(crate::voip_control::MediaAudioFormat::OPUS_16KHZ_60MS);
        reg.insert(s);
        for peer in [
            CapabilityBit::Set,
            CapabilityBit::Clear,
            CapabilityBit::Unknown,
        ] {
            assert_eq!(reg.peer_selected_audio_codec("CID", peer), None);
        }
    }

    // Every other asynchronous write here is generation-guarded, and this one holds the statement a
    // later capability-less `<accept>` is resolved against -- so an unguarded write lets a delayed
    // stanza from a superseded call choose the codec of the retry that replaced it.
    #[test]
    fn a_superseded_generation_cannot_state_a_capability_for_its_replacement() {
        use crate::stanza::call::CapabilityBit;

        let reg = CallRegistry::new();
        let stale = reg.insert(session("CID"));
        let device = Jid::new("222222222222222", Server::Lid).with_device(2);
        // A same-id retry replaces the entry; the delayed `<preaccept>` belongs to the old one.
        let current = reg.insert(session("CID"));
        assert_ne!(stale, current);

        reg.note_peer_capability("CID", stale, &device, CapabilityBit::Clear);
        assert_eq!(
            reg.resolve_peer_capability("CID", &device, CapabilityBit::Unknown),
            CapabilityBit::Unknown,
            "the replacement has heard nothing from this device"
        );
        // The live generation is recorded as usual.
        reg.note_peer_capability("CID", current, &device, CapabilityBit::Clear);
        assert_eq!(
            reg.resolve_peer_capability("CID", &device, CapabilityBit::Unknown),
            CapabilityBit::Clear
        );
    }

    // A video `<accept>` omits the `<capability>` child by construction, so the accept alone reads
    // as "the peer said nothing" and leaves MLow on -- against the same device that just said, in
    // its `<preaccept>`, that it does not speak it.
    #[test]
    fn an_accept_without_a_capability_reads_the_same_device_preaccept() {
        use crate::stanza::call::CapabilityBit;

        let reg = CallRegistry::new();
        let generation = reg.insert(session("CID"));
        let answering = Jid::new("222222222222222", Server::Lid).with_device(2);
        let sibling = Jid::new("222222222222222", Server::Lid).with_device(3);

        reg.note_peer_capability("CID", generation, &answering, CapabilityBit::Clear);
        reg.note_peer_capability("CID", generation, &sibling, CapabilityBit::Set);
        assert_eq!(
            reg.resolve_peer_capability("CID", &answering, CapabilityBit::Unknown),
            CapabilityBit::Clear,
            "the accept's own device is the one whose earlier statement applies"
        );
        assert_eq!(
            reg.resolve_peer_capability("CID", &sibling, CapabilityBit::Unknown),
            CapabilityBit::Set,
            "two devices of one account can sit on opposite sides of a rollout"
        );
        // A stanza that carries the child is the peer speaking now, and always wins.
        assert_eq!(
            reg.resolve_peer_capability("CID", &answering, CapabilityBit::Set),
            CapabilityBit::Set
        );
        // Unknown is an absence, not a statement: it never overwrites one.
        reg.note_peer_capability("CID", generation, &answering, CapabilityBit::Unknown);
        assert_eq!(
            reg.resolve_peer_capability("CID", &answering, CapabilityBit::Unknown),
            CapabilityBit::Clear
        );
        // A device nobody has heard from stays unknown, as does an unknown call.
        let stranger = Jid::new("333333333333333", Server::Lid).with_device(1);
        assert_eq!(
            reg.resolve_peer_capability("CID", &stranger, CapabilityBit::Unknown),
            CapabilityBit::Unknown
        );
        assert_eq!(
            reg.resolve_peer_capability("NOPE", &answering, CapabilityBit::Unknown),
            CapabilityBit::Unknown
        );
    }

    #[test]
    fn a_call_with_no_negotiated_format_selects_nothing() {
        use crate::stanza::call::CapabilityBit;

        let reg = CallRegistry::new();
        reg.insert(session("CID"));
        assert_eq!(
            reg.peer_selected_audio_codec("CID", CapabilityBit::Clear),
            None
        );
        assert_eq!(
            reg.peer_selected_audio_codec("UNKNOWN", CapabilityBit::Clear),
            None
        );
    }

    #[test]
    fn send_rekey_is_one_shot_on_the_session() {
        use crate::voip_control::resident_session::ResidentMediaSession;
        let session = ResidentMediaSession::new();
        let rx = session
            .take_rekey_receiver()
            .expect("the session owns a rekey receiver");
        // The first answer wins and lands on the receiver.
        assert!(session.submit(MediaCommand::RekeyRecv {
            answering_lid: "222222222222222:2@lid".into(),
            audio_codec: None,
        }));
        assert_eq!(
            rx.try_recv().ok().map(|answer| answer.answering_lid),
            Some("222222222222222:2@lid".to_string())
        );
        // A second rkey overflows the bounded(1) slot with the receiver already consumed; the
        // command is a no-op at the drive loop, matching first-answerer-wins.
        let _ = session.submit(MediaCommand::RekeyRecv {
            answering_lid: "333333333333333:3@lid".into(),
            audio_codec: None,
        });
    }

    #[test]
    fn ringing_is_one_shot_and_distinguishes_missed_from_ended() {
        let reg = CallRegistry::new();
        // An unanswered incoming offer: marked ringing, then a <terminate> consumes it as missed.
        reg.mark_incoming_ringing("RING");
        assert!(reg.take_ringing("RING"), "an unanswered offer is missed");
        assert!(
            !reg.take_ringing("RING"),
            "one-shot: a duplicate <terminate> is ended, not a second missed"
        );
        // A call we never rang (outgoing, or a terminate with no preceding offer) is never missed.
        assert!(!reg.take_ringing("NEVER"));
    }

    #[test]
    fn ringing_admission_bounds_count_preserves_duplicates_and_releases_slots() {
        let reg = CallRegistry::new();
        for index in 0..MAX_RINGING_CALLS {
            assert!(reg.try_mark_incoming_ringing(&format!("RING-{index}")));
        }
        assert!(reg.try_mark_incoming_ringing("RING-0"));
        assert!(!reg.try_mark_incoming_ringing("OVERFLOW"));
        assert!(!reg.is_ringing("OVERFLOW"));
        assert!(reg.take_ringing("RING-0"));
        assert!(reg.try_mark_incoming_ringing("REPLACEMENT"));
        assert_eq!(reg.memory_stats().entries, MAX_RINGING_CALLS as u64);
        reg.abort_all();
        assert_eq!(reg.memory_stats().entries, 0);
        assert!(reg.try_mark_incoming_ringing("AFTER-DISCONNECT"));
    }

    #[test]
    fn ringing_offer_tokens_fence_supersession_and_cleanup() {
        let reg = CallRegistry::new();
        let first = reg.admit_incoming_offer("SAME-ID").expect("first");
        reg.mark_incoming_ringing("SAME-ID");
        assert!(reg.is_current_ringing_offer("SAME-ID", first));
        let second = reg.admit_incoming_offer("SAME-ID").expect("second");
        assert_ne!(first, second);
        assert!(!reg.is_current_ringing_offer("SAME-ID", first));
        assert!(!reg.take_current_ringing_offer("SAME-ID", first));
        assert!(reg.is_current_ringing_offer("SAME-ID", second));
        assert!(reg.take_current_ringing_offer("SAME-ID", second));
        assert!(!reg.is_ringing("SAME-ID"));
    }

    #[test]
    fn inactive_admission_refuses_only_while_a_call_is_active() {
        let reg = CallRegistry::new();
        let first = reg
            .admit_incoming_offer_if_inactive("CID")
            .expect("first attempt while inactive");
        let second = reg
            .admit_incoming_offer_if_inactive("CID")
            .expect("superseding attempt while still inactive");
        assert_ne!(first, second);
        assert!(!reg.is_current_ringing_offer("CID", first));
        assert!(reg.is_current_ringing_offer("CID", second));
        assert!(reg.take_current_ringing_offer("CID", second));

        reg.insert(session("CID"));
        assert!(reg.admit_incoming_offer_if_inactive("CID").is_none());
        assert!(!reg.is_ringing("CID"));
        assert!(reg.remove("CID"));
        let admitted = reg
            .admit_incoming_offer_if_inactive("CID")
            .expect("admitted after the active call ended");
        assert!(reg.is_current_ringing_offer("CID", admitted));
    }

    #[test]
    fn terminal_pending_blocks_admission_until_settled() {
        let reg = CallRegistry::new();
        let token = reg
            .admit_incoming_offer_if_inactive("CID")
            .expect("admitted while inactive");
        assert!(reg.take_current_ringing_offer_for_terminal("CID", token));
        assert!(!reg.is_ringing("CID"));
        assert_eq!(reg.memory_stats().entries, 1);
        assert!(!reg.is_current_ringing_offer("CID", token));
        assert_eq!(reg.ringing_token("CID"), None);
        assert!(reg.admit_incoming_offer_if_inactive("CID").is_none());
        assert!(reg.admit_incoming_offer("CID").is_none());
        assert!(!reg.try_mark_incoming_ringing("CID"));

        assert!(reg.settle_terminal_ringing_offer("CID", token));
        assert!(!reg.is_ringing("CID"));
        assert!(!reg.is_current_ringing_offer("CID", token));
        assert!(!reg.settle_terminal_ringing_offer("CID", token));

        let next = reg
            .admit_incoming_offer_if_inactive("CID")
            .expect("admitted after the terminal send settled");
        assert_ne!(next, token);
        assert!(reg.is_current_ringing_offer("CID", next));
        assert!(!reg.settle_terminal_ringing_offer("CID", token));
        assert!(reg.is_current_ringing_offer("CID", next));

        assert!(reg.take_current_ringing_offer_for_terminal("CID", next));
        reg.abort_all();
        assert!(!reg.is_ringing("CID"));
        assert!(!reg.settle_terminal_ringing_offer("CID", next));
        assert!(reg.admit_incoming_offer_if_inactive("CID").is_some());
    }

    #[test]
    fn dismiss_targets_are_taken_only_for_the_current_generation() {
        let reg = CallRegistry::new();
        let creator = Jid::new("111111111111111", Server::Lid);
        let first_device = Jid::new("222222222222222", Server::Lid).with_device(2);
        let mut first = session("CID");
        first.ring_devices = vec![first_device.clone()];
        let stale = reg.insert(first);
        let second_device = Jid::new("222222222222222", Server::Lid).with_device(3);
        let mut second = session("CID");
        second.ring_devices = vec![second_device.clone()];
        let current = reg.insert(second);

        assert!(reg.take_dismiss_targets_if_current("CID", stale).is_none());
        assert_eq!(
            reg.take_dismiss_targets_if_current("CID", current),
            Some((creator, vec![second_device]))
        );
        assert!(
            reg.take_dismiss_targets_if_current("CID", current)
                .is_none()
        );
    }

    #[test]
    fn direct_offer_acceptance_atomically_consumes_only_the_retained_token() {
        let reg = CallRegistry::new();
        let stale = reg.admit_incoming_offer("CID").expect("old offer");
        let current = reg.admit_incoming_offer("CID").expect("new offer");
        assert!(reg.insert_direct_for_offer(session("CID"), stale).is_none());
        assert!(reg.is_current_ringing_offer("CID", current));
        assert_eq!(reg.active_count(), 0);
        let active = reg
            .insert_direct_for_offer(session("CID"), current)
            .expect("new answer");
        assert!(!reg.is_ringing("CID"));
        assert_eq!(reg.generation_of("CID"), Some(active));
        assert!(
            reg.insert_direct_for_offer(session("CID"), current)
                .is_none()
        );
        assert_eq!(reg.generation_of("CID"), Some(active));
    }

    #[test]
    fn ringing_admission_bounds_total_call_id_bytes() {
        let reg = CallRegistry::new();
        let large = "X".repeat(MAX_RINGING_CALL_ID_BYTES);
        assert!(reg.try_mark_incoming_ringing(&large));
        assert!(reg.try_mark_incoming_ringing(&large));
        assert!(!reg.try_mark_incoming_ringing("Y"));
        assert!(reg.take_ringing(&large));
        assert!(!reg.try_mark_incoming_ringing(&format!("{large}Y")));
        assert!(reg.try_mark_incoming_ringing("Y"));
    }

    #[test]
    fn memory_stats_include_ringing_entries() {
        let reg = CallRegistry::new();
        reg.mark_incoming_ringing("FIRST-RING");
        reg.mark_incoming_ringing("SECOND-RING");
        let stats = reg.memory_stats();
        assert_eq!(stats.entries, 2);
        assert!(stats.bytes > 0);

        assert!(reg.take_ringing("FIRST-RING"));
        assert_eq!(reg.memory_stats().entries, 1);
        reg.abort_all();
        assert_eq!(reg.memory_stats().entries, 0);
    }

    #[test]
    fn answering_an_incoming_offer_clears_its_ringing_flag() {
        let reg = CallRegistry::new();
        reg.mark_incoming_ringing("CID");
        // Accepting the call registers it as active (insert), which clears the ringing flag so a
        // later <terminate> reads as ended, not missed.
        let _g = reg.insert(session("CID"));
        assert!(
            !reg.take_ringing("CID"),
            "an answered call must not surface a missed call on terminate"
        );
    }

    #[test]
    fn abort_all_clears_ringing() {
        let reg = CallRegistry::new();
        reg.mark_incoming_ringing("CID");
        reg.abort_all();
        assert!(
            !reg.take_ringing("CID"),
            "a disconnect must drop stale ringing state so it can't surface after reconnect"
        );
    }

    #[test]
    fn insert_transition_remove() {
        let reg = CallRegistry::new();
        let _g = reg.insert(session("CID"));
        assert_eq!(reg.phase("CID"), Some(CallPhase::Idle));
        assert!(reg.transition("CID", CallPhase::Calling));
        assert_eq!(reg.phase("CID"), Some(CallPhase::Calling));
        assert!(!reg.transition("UNKNOWN", CallPhase::Calling));
        assert!(reg.remove("CID"));
        assert!(!reg.remove("CID"));
        assert_eq!(reg.active_count(), 0);
    }

    #[test]
    fn take_dismiss_targets_one_shot_and_dropped_on_remove() {
        let reg = CallRegistry::new();
        let peer = Jid::new("222222222222222", Server::Lid);
        let devs = vec![peer.with_device(1), peer.with_device(2)];

        let mut s = session("CID");
        s.ring_devices = devs.clone();
        let _g = reg.insert(s);

        // First take returns the targets; a second is None (one-shot, so a duplicate accept/reject
        // can't re-dismiss).
        let (got_creator, taken) = reg.take_dismiss_targets("CID").expect("first take");
        assert_eq!(got_creator, Jid::new("111111111111111", Server::Lid));
        assert_eq!(taken, devs);
        assert!(reg.take_dismiss_targets("CID").is_none(), "one-shot");

        // The device list dies with the entry: insert, remove, then take finds nothing.
        let mut s2 = session("CID2");
        s2.ring_devices = devs.clone();
        let _g2 = reg.insert(s2);
        assert!(reg.remove("CID2"));
        assert!(
            reg.take_dismiss_targets("CID2").is_none(),
            "removed entry leaves no tracking to leak"
        );

        assert!(reg.take_dismiss_targets("UNKNOWN").is_none());
    }

    #[test]
    fn remove_aborts_media_task() {
        let reg = CallRegistry::new();
        let g = reg.insert(session("A"));
        let flag = Arc::new(AtomicBool::new(false));
        reg.set_media_task("A", g, flag_handle(&flag));
        assert!(reg.remove("A"));
        assert!(
            flag.load(Ordering::SeqCst),
            "removing a call must abort its media task"
        );
    }

    #[test]
    fn abort_all_aborts_media_tasks() {
        let reg = CallRegistry::new();
        let flags: Vec<Arc<AtomicBool>> = ["A", "B"]
            .iter()
            .map(|id| {
                let g = reg.insert(session(id));
                let flag = Arc::new(AtomicBool::new(false));
                reg.set_media_task(id, g, flag_handle(&flag));
                flag
            })
            .collect();
        assert_eq!(reg.active_count(), 2);
        assert_eq!(reg.abort_all(), 2);
        assert_eq!(reg.active_count(), 0);
        assert!(
            flags.iter().all(|f| f.load(Ordering::SeqCst)),
            "abort_all must abort every media task"
        );
    }

    #[test]
    fn replace_aborts_the_old_media_task() {
        let reg = CallRegistry::new();
        let g = reg.insert(session("A"));
        let old = Arc::new(AtomicBool::new(false));
        let new = Arc::new(AtomicBool::new(false));
        reg.set_media_task("A", g, flag_handle(&old));
        // Replacing the handle for a live call (same generation) aborts the old one, not the new.
        reg.set_media_task("A", g, flag_handle(&new));
        assert!(old.load(Ordering::SeqCst), "replaced task must be aborted");
        assert!(!new.load(Ordering::SeqCst), "the replacement stays live");
        // Cleanup: removing the call aborts the replacement too.
        reg.remove("A");
        assert!(new.load(Ordering::SeqCst), "replacement aborted on remove");
    }

    /// A handle whose abort reads the registry back, modelling a `Runtime` that drops the task
    /// synchronously so the task's own cleanup re-enters. `std::sync::Mutex` is not reentrant, so
    /// any abort still holding the registry guard deadlocks instead of returning.
    fn reentrant_handle(reg: &Arc<CallRegistry>) -> AbortHandle {
        let reg = Arc::downgrade(reg);
        AbortHandle::new(move || {
            if let Some(reg) = reg.upgrade() {
                let _ = reg.active_count();
            }
        })
    }

    /// Runs `body` on a worker thread and fails instead of hanging the suite if it deadlocks.
    ///
    /// Only a timeout means deadlock. A dropped sender means `body` panicked, so the worker is
    /// joined and its payload re-raised rather than reported as a hang.
    fn within_five_seconds(name: &str, body: impl FnOnce() + Send + 'static) {
        use std::sync::mpsc::RecvTimeoutError;

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            body();
            let _ = done_tx.send(());
        });
        if done_rx.recv_timeout(Duration::from_secs(5)) == Err(RecvTimeoutError::Timeout) {
            panic!("{name} deadlocked: the abort ran while the registry lock was held");
        }
        // Either the body signalled or it unwound and dropped the sender; joining covers both and
        // re-raises the payload so a failed assertion inside the body is what the suite reports.
        if let Err(payload) = worker.join() {
            std::panic::resume_unwind(payload);
        }
    }

    #[test]
    fn replacing_a_media_task_does_not_abort_under_the_registry_lock() {
        within_five_seconds("replacing a media task", || {
            let reg = Arc::new(CallRegistry::new());
            let generation = reg.insert(session("CID"));
            reg.set_media_task("CID", generation, reentrant_handle(&reg));
            let installed = Arc::new(AtomicBool::new(false));
            reg.set_media_task("CID", generation, flag_handle(&installed));
            assert!(
                !installed.load(Ordering::SeqCst),
                "the replacement must stay live"
            );
            assert!(reg.remove_if_current("CID", generation));
            assert!(installed.load(Ordering::SeqCst));
        });
    }

    #[test]
    fn rejecting_a_stale_media_task_does_not_abort_under_the_registry_lock() {
        within_five_seconds("rejecting a stale media task", || {
            let reg = Arc::new(CallRegistry::new());
            let stale = reg.insert(session("CID"));
            let current = reg.insert(session("CID"));
            assert_ne!(stale, current);
            // The generation-mismatch exit aborts the handle it was given; so does the unknown-call
            // exit. Both must run the abort after the guard is gone.
            reg.set_media_task("CID", stale, reentrant_handle(&reg));
            reg.set_media_task("GONE", 0, reentrant_handle(&reg));
            assert_eq!(reg.active_count(), 1);
        });
    }

    /// The registry recovers a poisoned guard, so one panic under the lock cannot disable VoIP for
    /// the rest of the process -- including `abort_all`, the teardown a caller needs after a panic.
    #[test]
    fn a_panic_under_the_registry_lock_leaves_the_registry_usable() {
        let reg = CallRegistry::new();
        let generation = reg.insert(session("CID"));
        reg.mark_incoming_ringing("RINGING");

        // The panic hook is left alone: silencing it is a process-wide mutation that would swallow
        // a genuine panic from any test running in parallel, so this one announces itself instead.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _active = reg.active_calls();
            let _ringing = reg.ringing_calls();
            panic!(
                "intentional panic under both registry guards; this test asserts on the recovery"
            );
        }));

        assert!(outcome.is_err());
        assert!(reg.inner.is_poisoned() && reg.ringing.is_poisoned());
        assert_eq!(reg.active_count(), 1);
        assert!(reg.is_current("CID", generation));
        assert!(reg.take_ringing("RINGING"));
        assert_eq!(reg.abort_all(), 1);
    }

    /// Attaching a media task to an already-removed call must abort the handle immediately so the
    /// task can't outlive the call.
    #[test]
    fn set_media_task_on_unknown_call_aborts_immediately() {
        let reg = CallRegistry::new();
        let flag = Arc::new(AtomicBool::new(false));
        reg.set_media_task("GONE", 0, flag_handle(&flag));
        assert!(
            flag.load(Ordering::SeqCst),
            "an orphan media task must be aborted immediately"
        );
    }

    /// A same-call-id re-offer (retry/glare) replaces the prior call: the old media task is aborted,
    /// and the old generation can no longer reap the replacement. Guards the ABA hazard the example
    /// hit -- a finishing task removing a newer call's handle.
    #[test]
    fn replacement_supersedes_and_old_generation_cannot_reap_it() {
        let reg = CallRegistry::new();
        let g1 = reg.insert(session("CID"));
        let a = Arc::new(AtomicBool::new(false));
        reg.set_media_task("CID", g1, flag_handle(&a));

        // Re-offer with the same id supersedes: aborts task A, fresh generation.
        let g2 = reg.insert(session("CID"));
        assert_ne!(g1, g2);
        assert!(
            a.load(Ordering::SeqCst),
            "the superseded call's task must be aborted on replacement"
        );
        let b = Arc::new(AtomicBool::new(false));
        reg.set_media_task("CID", g2, flag_handle(&b));

        // Task A's stale self-cleanup (old generation) must NOT reap the live replacement.
        assert!(
            !reg.remove_if_current("CID", g1),
            "the old generation must not reap the replacement"
        );
        assert!(!b.load(Ordering::SeqCst), "the replacement task stays live");
        assert_eq!(reg.active_count(), 1);

        // Attaching under the stale generation aborts it immediately (it is for a dead call).
        let stale = Arc::new(AtomicBool::new(false));
        reg.set_media_task("CID", g1, flag_handle(&stale));
        assert!(
            stale.load(Ordering::SeqCst),
            "a stale-generation media task must be aborted"
        );
        assert!(
            !b.load(Ordering::SeqCst),
            "the live replacement is untouched"
        );

        // The current generation reaps correctly.
        assert!(reg.remove_if_current("CID", g2));
        assert!(
            b.load(Ordering::SeqCst),
            "the current generation reap aborts the live task"
        );
        assert_eq!(reg.active_count(), 0);
    }
}
