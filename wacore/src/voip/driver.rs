//! The portable async driver: one loop that drives a [`CallEngine`] over an injected
//! [`Runtime`] and [`RelayTransport`].
//! It owns no concrete socket, clock, or executor; native injects the Tokio runtime + the webrtc-rs
//! DataChannel, the WASM bridge injects its single-threaded runtime + a `node:dgram` transport. The
//! esp32 control plane does not use this (it has no relay/media).
//!
//! The loop is the str0m drive contract: wait for one input (a relay packet, a mic frame, or the
//! timer), apply it with `handle_input(now, ..)`, then drain `poll_output()` running each intent,
//! and arm the next timer from `poll_timeout()`. The monotonic clock is `crate::time::Instant`
//! (native `std::time::Instant`; wasm `performance.now`), so no wall clock leaks into the engine.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::FutureExt;
use futures::future::{Fuse, FusedFuture};

use crate::runtime::{BoxFuture, Runtime};
#[cfg(not(feature = "instance-clock"))]
use crate::time::Instant;
use crate::voip::audio::EncodedAudioFrame;
use crate::voip::demux::{RelayPacketKind, classify_relay_packet};
use crate::voip::engine::{self, CallEngine, CallEvent, Input, KeyframeUrgency, Output};
use crate::voip::fec::RTP_PAYLOAD_TYPE_VIDEO_FEC;
use crate::voip::group_media::GroupMediaError;
use crate::voip::h264::VideoFrame;
use crate::voip::registry::force_send_call_event;
use crate::voip::rtp::{RTP_PAYLOAD_TYPE_H264, VIDEO_MEDIA_FRAME_INFO_IDR, parse_rtp_header};
use crate::voip::transport::{RelayTransport, RelayTransportEvent};
use crate::voip_control::MediaCloseReason;

/// The control vocabulary (group controls, video controls, the rekey answer, and their mailboxes)
/// moved to the neutral contract so the control plane names them without the engine. Re-exported so
/// every historical `crate::voip::driver::*` path resolves.
pub use crate::voip_control::control::{
    GroupControl, GroupRawEpoch, NormalizedGroupControl, PeerAnswer, VideoControl,
    VideoControlReceiver, VideoControlSender, video_control_channel,
};

/// The audio + video + event channels the driver bridges to the platform. PCM and encoded audio
/// channels are both present; the call's [`super::audio::AudioIo`] selects which pair is active.
/// Media outputs shed frames on sink overflow, while lifecycle events use their own bounded queue.
pub struct CallChannels {
    pub mic: async_channel::Receiver<Vec<i16>>,
    pub speaker: async_channel::Sender<Vec<i16>>,
    pub encoded_audio_in: async_channel::Receiver<Bytes>,
    pub encoded_audio_out: async_channel::Sender<EncodedAudioFrame>,
    pub events: async_channel::Sender<CallEvent>,
    /// Caller-only: what the callee's `<accept>` taught us, delivered once so the drive loop can
    /// apply it before media flows. `None` on the callee side and esp32.
    pub rekey: Option<async_channel::Receiver<PeerAnswer>>,
    /// Outbound video: one pre-encoded H.264 Annex-B access unit per item.
    pub video_in: async_channel::Receiver<Vec<u8>>,
    /// Optional capture-timestamped video input. The legacy `video_in` channel remains available
    /// for sources whose only contract is a fixed cadence.
    pub timed_video_in: Option<async_channel::Receiver<VideoInput>>,
    /// Inbound video: reassembled peer access units (dropped on sink overflow, like the speaker).
    pub video_out: async_channel::Sender<VideoFrame>,
    /// Mid-call video-plane control (lossless state, coalesced orientation).
    pub video_ctl: VideoControlReceiver,
    /// Group roster and decrypted epoch transitions. `None` for a 1:1 call.
    pub group_ctl: Option<async_channel::Receiver<GroupControl>>,
    /// Where the drive loop publishes media counters for `CallHandle::media_stats`.
    pub media_stats: Arc<crate::voip::media_stats::MediaStatsCell>,
}

/// A pre-encoded video access unit with an RTP-clock capture timestamp. The neutral
/// [`VideoInput`] is the one definition.
pub use crate::voip_control::VideoInput;

/// Bound slow relay writes without truncating a complete video access unit.
const SEND_QUEUE_BATCH_CAP: usize = 64;
const SEND_QUEUE_BYTE_CAP: usize = 2 * 1024 * 1024;
const RELAY_RECONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SendBatchKind {
    Control,
    Media,
    Video,
    VideoRetransmission,
}

impl SendBatchKind {
    fn is_video(self) -> bool {
        matches!(self, Self::Video | Self::VideoRetransmission)
    }
}

struct SendBatch {
    packets: VecDeque<Bytes>,
    bytes: usize,
    kind: SendBatchKind,
    started: bool,
    video_keyframe: bool,
    /// The newest access unit queued, which FEC packets that follow it join: see
    /// [`queue_transmit`].
    repairable: bool,
}

impl SendBatch {
    fn packet(data: Bytes) -> Self {
        let kind = if classify_relay_packet(&data) == RelayPacketKind::Stun {
            SendBatchKind::Control
        } else {
            SendBatchKind::Media
        };
        Self {
            bytes: data.len(),
            packets: VecDeque::from([data]),
            kind,
            started: false,
            video_keyframe: false,
            repairable: false,
        }
    }

    fn video(packets: Vec<Bytes>) -> Self {
        let video_keyframe = packets
            .first()
            .and_then(|packet| parse_rtp_header(packet))
            .and_then(|header| header.video_extension)
            .is_some_and(|extension| extension.media_frame_info & VIDEO_MEDIA_FRAME_INFO_IDR != 0);
        Self {
            bytes: packets.iter().map(Bytes::len).sum(),
            packets: packets.into(),
            kind: SendBatchKind::Video,
            started: false,
            video_keyframe,
            repairable: true,
        }
    }

    fn retransmit_video(data: Bytes) -> Self {
        Self {
            bytes: data.len(),
            packets: VecDeque::from([data]),
            kind: SendBatchKind::VideoRetransmission,
            started: false,
            video_keyframe: false,
            repairable: false,
        }
    }
}

#[derive(Default)]
struct DroppedMedia {
    video_access_units: u32,
    packets: u32,
}

type RelaySendFuture = Fuse<BoxFuture<'static, crate::voip::transport::RelayResult<()>>>;

/// The drive loop's engine-deadline timer. `Runtime::sleep` hands back an owned `'static` future, so
/// the armed sleep outlives the iteration that armed it.
type DeadlineTimer = Fuse<BoxFuture<'static, ()>>;

struct InFlightSend {
    future: RelaySendFuture,
    kind: Option<SendBatchKind>,
    fec_bytes: usize,
}

impl Default for InFlightSend {
    fn default() -> Self {
        Self {
            future: Fuse::terminated(),
            kind: None,
            fec_bytes: 0,
        }
    }
}

fn cancel_in_flight_group_media(
    sending: &mut InFlightSend,
    epoch_advanced: bool,
    audio_only: bool,
) -> DroppedMedia {
    let Some(kind) = sending.kind else {
        return DroppedMedia::default();
    };
    let cancel =
        (epoch_advanced && kind != SendBatchKind::Control) || (audio_only && kind.is_video());
    if !cancel {
        return DroppedMedia::default();
    }
    // Dropping the owned send future cancels a relay write that is still pending. Its packet was
    // already removed from `send_queue`, so queue purging alone cannot retire this old-key media.
    *sending = InFlightSend::default();
    DroppedMedia {
        video_access_units: u32::from(kind == SendBatchKind::Video),
        packets: 1,
    }
}

fn record_drop(dropped: &mut DroppedMedia, batch: &SendBatch) {
    dropped.packets = dropped
        .packets
        .saturating_add(batch.packets.len().try_into().unwrap_or(u32::MAX));
    if batch.kind == SendBatchKind::Video {
        dropped.video_access_units = dropped.video_access_units.saturating_add(1);
    }
}

fn discard_queued_fec(queue: &mut VecDeque<SendBatch>, pending: &mut Vec<Bytes>) -> u32 {
    let mut dropped = 0u32;
    let mut retain = |packet: &Bytes| {
        let fec = parse_rtp_header(packet)
            .is_some_and(|header| header.payload_type == RTP_PAYLOAD_TYPE_VIDEO_FEC);
        dropped = dropped.saturating_add(u32::from(fec));
        !fec
    };
    for batch in queue.iter_mut() {
        batch.packets.retain(&mut retain);
        batch.bytes = batch.packets.iter().map(Bytes::len).sum();
    }
    // A started batch may contain only its trailing repair.
    queue.retain(|batch| !batch.packets.is_empty());
    pending.retain(retain);
    dropped
}

fn purge_unstarted_video(
    queue: &mut VecDeque<SendBatch>,
    awaiting_video_keyframe: &mut SendKeyframeGate,
) -> DroppedMedia {
    let mut dropped = DroppedMedia::default();
    queue.retain(|batch| {
        let discard = !batch.started && batch.kind.is_video();
        if discard {
            record_drop(&mut dropped, batch);
        }
        !discard
    });
    if dropped.video_access_units != 0 {
        awaiting_video_keyframe.raise();
    }
    dropped
}

fn purge_queued(
    queue: &mut VecDeque<SendBatch>,
    pending_video: &mut Vec<Bytes>,
    awaiting_video_keyframe: &mut SendKeyframeGate,
    discard: impl Fn(&SendBatch) -> bool,
) -> DroppedMedia {
    let mut dropped = DroppedMedia::default();
    queue.retain(|batch| {
        let drop_batch = discard(batch);
        if drop_batch {
            record_drop(&mut dropped, batch);
        }
        !drop_batch
    });
    if !pending_video.is_empty() {
        dropped.video_access_units = dropped.video_access_units.saturating_add(1);
        dropped.packets = dropped
            .packets
            .saturating_add(pending_video.len().try_into().unwrap_or(u32::MAX));
        pending_video.clear();
    }
    if dropped.video_access_units != 0 {
        awaiting_video_keyframe.raise();
    }
    dropped
}

fn purge_group_transition_media(
    queue: &mut VecDeque<SendBatch>,
    pending_video: &mut Vec<Bytes>,
    awaiting_video_keyframe: &mut SendKeyframeGate,
    epoch_advanced: bool,
    audio_only: bool,
) -> DroppedMedia {
    if !epoch_advanced && !audio_only {
        return DroppedMedia::default();
    }
    purge_queued(queue, pending_video, awaiting_video_keyframe, |batch| {
        (epoch_advanced && batch.kind != SendBatchKind::Control)
            || (audio_only && batch.kind.is_video())
    })
}

fn apply_group_epoch_control(
    engine: &mut CallEngine,
    epoch: GroupRawEpoch,
    send_queue: &mut VecDeque<SendBatch>,
    pending_video: &mut Vec<Bytes>,
    awaiting_video_keyframe: &mut SendKeyframeGate,
    sending: &mut InFlightSend,
    events: &async_channel::Sender<CallEvent>,
) {
    match engine.apply_group_raw_epoch(epoch.transaction_id, epoch.as_bytes()) {
        Ok(crate::voip::GroupEpochApply::Installed) => {
            let mut dropped = purge_queued(
                send_queue,
                pending_video,
                awaiting_video_keyframe,
                |batch| batch.kind != SendBatchKind::Control,
            );
            let in_flight = cancel_in_flight_group_media(sending, true, false);
            dropped.video_access_units = dropped
                .video_access_units
                .saturating_add(in_flight.video_access_units);
            dropped.packets = dropped.packets.saturating_add(in_flight.packets);
            if dropped.packets != 0 {
                let _ = events.try_send(CallEvent::OutboundMediaDropped {
                    video_access_units: dropped.video_access_units,
                    packets: dropped.packets,
                });
            }
        }
        Ok(_) => {}
        Err(_) => {
            // A decrypted epoch may overtake initial roster configuration. Rejecting the control
            // keeps the driver alive; registry-originated epochs are paired with their roster and
            // therefore retry through the transition path instead of relying on this fallback.
            let _ = events.try_send(CallEvent::GroupControlRejected {
                control: engine::GroupControlKind::Epoch,
            });
        }
    }
}

/// `false` when a saturated queue swallowed the event.
///
/// Force-sent: an event that is emitted ONCE and that the consumer has to act on. Both halves are
/// required, and they are what keeps this list from growing to everything.
///
/// Said once matters because a `try_send` that loses the race with a slow consumer loses the fact
/// itself rather than a copy of it -- unlike a re-alarming `AudioSilent` or a per-frame drop
/// report, which will be said again. Actionable matters because displacing a queued event is a
/// real cost, worth paying only when the consumer must do something: a call stays deaf, or keeps
/// sending audio its peer cannot decode, until it does.
///
/// `AudioCodecSwitched` deliberately stays on the ordinary path even though it is also said once:
/// the engine has already re-pointed its own decoder, so nothing is asked of the consumer. Where a
/// switch DOES demand action -- an encoded source that cannot follow it -- the demand rides on
/// `AudioCodecSourceIsFixed`, which carries both codecs and is force-sent.
///
/// Forcing goes through [`force_send_call_event`], which never sheds a keyframe request to make
/// room, here or from the registry's own publishers. Everything else, the request included, is
/// offered without evicting anything; see [`retry_keyframe_request`] for how the one event that
/// cannot be lost survives being refused outright.
fn publish_engine_event(events: &async_channel::Sender<CallEvent>, event: CallEvent) -> bool {
    if matches!(
        &event,
        CallEvent::RelayAllocated
            | CallEvent::RelayAllocateFailed(_)
            | CallEvent::RelayAllocateTimedOut
            | CallEvent::RelayReconnectTimedOut
            | CallEvent::AudioReceptionStalled { .. }
            | CallEvent::AudioCodecSourceIsFixed { .. }
    ) {
        force_send_call_event(events, event)
    } else {
        events.try_send(event).is_ok()
    }
}

/// Keep the one-shot readiness notification pending when the public queue is full. In particular,
/// it must not evict RelayAllocated from a single-slot queue. The snapshot is already committed;
/// this bounded retry does not block media or allocate another queue.
fn retry_media_connected_event(events: &async_channel::Sender<CallEvent>, pending: &mut bool) {
    if *pending {
        *pending = matches!(
            events.try_send(CallEvent::MediaConnected),
            Err(async_channel::TrySendError::Full(_))
        );
    }
}

fn queue_media_connected_event(
    events: &async_channel::Sender<CallEvent>,
    stats: &crate::voip::media_stats::MediaStatsCell,
    pending: &mut bool,
) {
    *pending = stats.notify_media_connected();
    retry_media_connected_event(events, pending);
}

/// Re-offer a keyframe request the consumer has not taken yet, clearing
/// `outstanding` once it lands.
///
/// The request is one-shot and actionable: the engine sets `keyframe_required`
/// before publishing, so a request that never arrives is never reissued while
/// every delta the application sends keeps being dropped. Evicting an older
/// event to force room would only move the loss, and the next forced event
/// would evict this one in turn -- so the drive loop keeps offering it instead,
/// which costs nothing on the overwhelmingly common path where it fit the
/// first time.
/// Ask for the IDR the SEND QUEUE is waiting on, once per requirement.
///
/// The queue comes to require one on its own account: a relay reconnect reopens
/// the replacement path on an IDR, and a shed that discarded a protected access
/// unit leaves a hole no delta can be decoded across. `enqueue_batch` then drops
/// every delta until one arrives, and the engine's own `keyframe_required` says
/// nothing about any of it -- so this is the only place the application can be
/// told.
///
/// `requirement` is the gate's raise count while one stands, which is what
/// separates one requirement from the next: the IDR the application produced
/// can be accepted and then shed within a single iteration, and asking again
/// for that replacement is the whole point. A refused request joins
/// `outstanding` and is retried below.
fn announce_send_queue_keyframe(
    events: &async_channel::Sender<CallEvent>,
    requirement: Option<u64>,
    announced: &mut Option<u64>,
    outstanding: &mut bool,
) {
    let Some(requirement) = requirement else {
        *announced = None;
        return;
    };
    if *announced == Some(requirement) {
        return;
    }
    *announced = Some(requirement);
    if !publish_engine_event(events, CallEvent::VideoKeyframeNeeded) {
        *outstanding = true;
    }
}

fn retry_keyframe_request(
    events: &async_channel::Sender<CallEvent>,
    outstanding: &mut bool,
    still_required: bool,
) {
    if !*outstanding {
        return;
    }
    if !still_required {
        // The encoder's own periodic IDR reached the wire while the request was
        // waiting for room. Asking now would buy a keyframe nobody needs.
        *outstanding = false;
        return;
    }
    if events.try_send(CallEvent::VideoKeyframeNeeded).is_ok() {
        *outstanding = false;
    }
}

async fn disconnect_relay_bounded(rt: &dyn Runtime, transport: &dyn RelayTransport) {
    let disconnect = transport.disconnect().fuse();
    let timeout = rt.sleep(RELAY_RECONNECT_TIMEOUT).fuse();
    futures::pin_mut!(disconnect, timeout);
    futures::select_biased! {
        () = disconnect => {},
        () = timeout => {},
    }
}

fn is_fatal_group_update_error(error: &engine::EngineError) -> bool {
    matches!(
        error,
        engine::EngineError::GroupMedia(GroupMediaError::LocalParticipantRemoved)
    ) || !matches!(error, engine::EngineError::GroupMedia(_))
}

/// Whether the send queue is holding outbound video until an IDR arrives, and
/// how many times that requirement has been raised.
///
/// The count is what makes one requirement distinguishable from the next. A
/// requirement can be satisfied and raised again inside a single drive-loop
/// iteration -- `enqueue_batch` accepts the IDR the application just produced,
/// and the shed that follows discards that very access unit -- so the loop can
/// never see the `false` in between. Comparing counts rather than levels means
/// the replacement request is still made.
#[derive(Default)]
struct SendKeyframeGate {
    awaiting: bool,
    raised: u64,
}

impl SendKeyframeGate {
    fn awaiting(&self) -> bool {
        self.awaiting
    }

    fn set(&mut self, awaiting: bool) {
        if awaiting {
            self.raise();
        } else {
            self.awaiting = false;
        }
    }

    /// Hold outbound video until an IDR arrives. Raising a requirement that is
    /// already standing is not a new one.
    fn raise(&mut self) {
        if !self.awaiting {
            self.awaiting = true;
            self.raised = self.raised.saturating_add(1);
        }
    }

    fn satisfied(&mut self) {
        self.awaiting = false;
    }
}

fn prepare_relay_reconnect(
    queue: &mut VecDeque<SendBatch>,
    pending_video: &mut Vec<Bytes>,
    awaiting_video_keyframe: &mut SendKeyframeGate,
) {
    queue.clear();
    pending_video.clear();
    // Discarding access units leaves remote decoders with a hole. Reopen the replacement path on
    // an IDR rather than forwarding a delta that references frames lost with the retired relay.
    awaiting_video_keyframe.raise();
}

fn discard_video_until_keyframe(
    queue: &mut VecDeque<SendBatch>,
    dropped: &mut DroppedMedia,
) -> bool {
    loop {
        let Some(index) = queue
            .iter()
            .position(|batch| !batch.started && batch.kind == SendBatchKind::Video)
        else {
            return true;
        };
        if queue[index].video_keyframe {
            return false;
        }
        if let Some(batch) = queue.remove(index) {
            record_drop(dropped, &batch);
        }
    }
}

fn shed_to_cap(
    queue: &mut VecDeque<SendBatch>,
    awaiting_video_keyframe: &mut SendKeyframeGate,
) -> DroppedMedia {
    let mut dropped = DroppedMedia::default();
    loop {
        let bytes: usize = queue.iter().map(|batch| batch.bytes).sum();
        if queue.len() <= SEND_QUEUE_BATCH_CAP && bytes <= SEND_QUEUE_BYTE_CAP {
            break;
        }
        // Never cut an AU after one of its fragments has entered the transport.
        let victim = queue
            .iter()
            .position(|batch| !batch.started && batch.kind == SendBatchKind::VideoRetransmission)
            .or_else(|| {
                queue
                    .iter()
                    .position(|batch| !batch.started && batch.kind == SendBatchKind::Video)
            })
            .or_else(|| {
                queue
                    .iter()
                    .position(|batch| !batch.started && batch.kind == SendBatchKind::Media)
            })
            .or_else(|| queue.iter().position(|batch| !batch.started));
        let Some(victim) = victim else {
            break;
        };
        let Some(batch) = queue.remove(victim) else {
            break;
        };
        let dropped_video = batch.kind == SendBatchKind::Video;
        record_drop(&mut dropped, &batch);
        if dropped_video {
            awaiting_video_keyframe.set(discard_video_until_keyframe(queue, &mut dropped));
        }
    }
    dropped
}

/// Transport backlog past which queued video waits for the next keyframe instead of joining it:
/// WhatsApp's own `vid_rc.sctp_buffer_high_threshold_bytes`. A channel that neither retransmits
/// nor pushes back only grows this backlog when the send rate is above the link's, and every
/// packet queued behind it, audio included, arrives that much later.
const TRANSPORT_VIDEO_CONGESTION_BYTES: usize = 15_000;

/// Drops every queued video access unit not yet started, whole, while the transport is congested,
/// and holds video until the next IDR: a delta decoded across a dropped unit is garbage, while an
/// access unit already partly sent finishes, since cutting it would break it for the receiver.
fn shed_video_for_congestion(
    queue: &mut VecDeque<SendBatch>,
    awaiting_video_keyframe: &mut SendKeyframeGate,
) -> DroppedMedia {
    let mut dropped = DroppedMedia::default();
    let mut dropped_video = false;
    queue.retain(|batch| {
        let shed = !batch.started && batch.kind.is_video();
        if shed {
            dropped_video |= batch.kind == SendBatchKind::Video;
            record_drop(&mut dropped, batch);
        }
        !shed
    });
    if dropped_video {
        awaiting_video_keyframe.raise();
    }
    dropped
}

fn enqueue_batch(
    queue: &mut VecDeque<SendBatch>,
    awaiting_video_keyframe: &mut SendKeyframeGate,
    batch: SendBatch,
) -> DroppedMedia {
    if batch.kind == SendBatchKind::Video && awaiting_video_keyframe.awaiting() {
        if !batch.video_keyframe {
            let mut dropped = DroppedMedia::default();
            record_drop(&mut dropped, &batch);
            return dropped;
        }
        awaiting_video_keyframe.satisfied();
    }
    queue.push_back(batch);
    shed_to_cap(queue, awaiting_video_keyframe)
}

/// Coalesce every PT-97 packet through the marker into one queue unit, so backpressure keeps or
/// drops a complete H.264 access unit instead of silently truncating an IDR.
///
/// A video FEC packet joins the access unit it follows, in place: it leaves at the pacer's rate
/// right behind the packets it repairs, and is dropped with them, since it repairs nothing alone.
fn queue_transmit(
    queue: &mut VecDeque<SendBatch>,
    pending_video: &mut Vec<Bytes>,
    awaiting_video_keyframe: &mut SendKeyframeGate,
    data: Bytes,
) -> DroppedMedia {
    if let Some(header) = parse_rtp_header(&data)
        && header.payload_type == RTP_PAYLOAD_TYPE_VIDEO_FEC
    {
        if !pending_video.is_empty() {
            pending_video.push(data);
            return DroppedMedia::default();
        }
        if let Some(batch) = queue.back_mut().filter(|batch| batch.repairable) {
            batch.bytes = batch.bytes.saturating_add(data.len());
            batch.packets.push_back(data);
            return DroppedMedia::default();
        }
        return DroppedMedia {
            video_access_units: 0,
            packets: 1,
        };
    }
    if let Some(header) = parse_rtp_header(&data)
        && header.payload_type == RTP_PAYLOAD_TYPE_H264
    {
        pending_video.push(data);
        if header.marker {
            // Only the access unit about to be queued may take the FEC that follows it. If the
            // queue refuses it, an older one left at the back must not.
            for batch in queue.iter_mut() {
                batch.repairable = false;
            }
            return enqueue_batch(
                queue,
                awaiting_video_keyframe,
                SendBatch::video(std::mem::take(pending_video)),
            );
        }
        return DroppedMedia::default();
    }
    let mut dropped = DroppedMedia::default();
    if !pending_video.is_empty() {
        dropped = enqueue_batch(
            queue,
            awaiting_video_keyframe,
            SendBatch::video(std::mem::take(pending_video)),
        );
    }
    let more = enqueue_batch(queue, awaiting_video_keyframe, SendBatch::packet(data));
    dropped.video_access_units = dropped
        .video_access_units
        .saturating_add(more.video_access_units);
    dropped.packets = dropped.packets.saturating_add(more.packets);
    dropped
}

/// The next packet to hand the transport, if one may go now.
///
/// Control first, then the rest of the call's media, then video, and video only while
/// `video_ready`. The pacer holds video back so an access unit leaves at the pacing rate rather
/// than all at once, and nothing else may wait behind it: an audio frame is due every 20 to 60 ms,
/// and behind a paced keyframe it would be held for a few hundred. Audio and video travel on
/// their own SSRCs, so letting one pass the other reorders nothing either receiver tracks.
fn pop_next_packet(
    queue: &mut VecDeque<SendBatch>,
    video_ready: bool,
) -> Option<(Bytes, SendBatchKind)> {
    let first = |kind| queue.iter().position(|batch| batch.kind == kind);
    let index = first(SendBatchKind::Control)
        .or_else(|| first(SendBatchKind::Media))
        .or_else(|| {
            video_ready
                .then(|| queue.iter().position(|batch| batch.kind.is_video()))
                .flatten()
        })?;
    let batch = queue.get_mut(index)?;
    batch.started = true;
    let kind = batch.kind;
    let packet = batch.packets.pop_front()?;
    batch.bytes = batch.bytes.saturating_sub(packet.len());
    if batch.packets.is_empty() {
        queue.remove(index);
    }
    Some((packet, kind))
}

/// How far above the measured video rate the pacer runs. A margin, not a limit on the encoder: the
/// pacer only spreads what it is given, and 2.5 is the factor WebRTC's paced sender uses, which
/// drains a keyframe several times its frame interval long in a few frame intervals.
const VIDEO_PACE_FACTOR: (u64, u64) = (5, 2);
/// The pace before the call has a rate to go by, and the least it ever runs at. It sets how fast a
/// keyframe's excess over the burst drains: at 4 Mbit/s a 40 KB 720p keyframe is out in about
/// 40 ms, inside one frame interval, where 1 Mbit/s held it, and every frame queued behind it, for a
/// few hundred. WhatsApp's own senders put a whole access unit on the wire within a fraction of a
/// millisecond, far faster than this, so the floor asks no more of the relay path than they do.
const VIDEO_PACE_FLOOR_BPS: u64 = 4_000_000;
/// The window the video rate is measured over.
const VIDEO_PACE_WINDOW_MS: engine::Millis = 1_000;
/// How much of the pacing rate may leave at once: the burst interval of WebRTC's paced sender,
/// whose pacing factor this pacer already uses. At 2.5 times the video rate, 40 ms of the pace is
/// 100 ms of video, two average frames at 20 fps, so an ordinary access unit leaves as one burst,
/// as WhatsApp's peers send it; the floor keeps it at least 20 KB. A receiver decodes a frame only
/// once its last packet arrives, so spreading one frame's packets only delays its picture: with a
/// 5 ms burst, frames left over about 19 ms and keyframes over 50 to 70, and an iPhone peer asked
/// for a keyframe every 2.5 s on a clean path, against 9 a minute once frames left whole.
const VIDEO_PACE_BURST_US: u64 = 40_000;

/// Spreads outbound video over time once it exceeds a burst, so a keyframe larger than the burst,
/// or a backlog of access units after a stall, reaches the relay at the pacing rate rather than at
/// whatever rate the host can write it.
///
/// A keyframe is several times the size of the frames around it, and the engine packetizes it in
/// one call: sent back to back, its forty or more packets leave at whatever rate the host can
/// write them, which the relay's flow (or the path behind it) can take only as loss. WhatsApp's
/// own engine paces its video the same way (its paced sender, with a pacing rate and a pacing
/// factor, sits between the encoder and the transport). Losing part of a keyframe costs the peer
/// its picture until the next one arrives, which is the freeze a peer sees. The burst budget is
/// what lets an ordinary frame through whole: the pacer bounds a run of frames, not the packets of
/// one.
///
/// The pace follows the rate the call's video has actually been sent at, so it needs nothing from
/// the application: a smaller picture paces slower, a larger one faster, and the burst, a span of
/// that pace, grows with the frames.
#[derive(Default)]
struct VideoPacer {
    /// Video packets sent within the last window, as (when, bytes).
    sent: VecDeque<(engine::Millis, usize)>,
    sent_bytes: usize,
    /// When the next video packet may leave, in microseconds of the drive clock.
    next_us: u64,
}

impl VideoPacer {
    /// Whether a video packet may leave at `now`.
    fn ready(&self, now: engine::Millis) -> bool {
        now.saturating_mul(1000).saturating_add(VIDEO_PACE_BURST_US) >= self.next_us
    }

    /// The first millisecond at which [`Self::ready`] holds.
    fn ready_at(&self) -> engine::Millis {
        self.next_us
            .saturating_sub(VIDEO_PACE_BURST_US)
            .div_ceil(1000)
    }

    fn rate_bps(&self) -> u64 {
        let measured = (self.sent_bytes as u64).saturating_mul(8 * 1000) / VIDEO_PACE_WINDOW_MS;
        (measured.saturating_mul(VIDEO_PACE_FACTOR.0) / VIDEO_PACE_FACTOR.1)
            .max(VIDEO_PACE_FLOOR_BPS)
    }

    /// A video packet of `bytes` left at `now`: the next may follow once it has, at the pace.
    fn sent(&mut self, now: engine::Millis, bytes: usize) {
        while let Some(&(at, old)) = self.sent.front()
            && now.saturating_sub(at) >= VIDEO_PACE_WINDOW_MS
        {
            self.sent.pop_front();
            self.sent_bytes = self.sent_bytes.saturating_sub(old);
        }
        self.sent.push_back((now, bytes));
        self.sent_bytes = self.sent_bytes.saturating_add(bytes);
        // An idle pacer starts from now, not from where it last stopped: time with nothing to send
        // is not a credit to spend on a burst.
        let start = self.next_us.max(now.saturating_mul(1000));
        let spacing = (bytes as u64).saturating_mul(8 * 1_000_000) / self.rate_bps();
        self.next_us = start.saturating_add(spacing);
    }
}

/// Drive one call to completion: returns when the relay channel disconnects, a send fails, or the
/// relay-event stream closes. On exit it calls `transport.disconnect()` so the platform's relay read
/// pump is released rather than left parked in `recv()`. The caller spawns this on its runtime and
/// stores the [`AbortHandle`](crate::runtime::AbortHandle) (e.g. in a
/// [`CallRegistry`](super::registry::CallRegistry)) to tear the call down; aborting the task drops
/// this future, which drops the transport `Arc` and closes the channel as well.
pub async fn run_call(
    rt: Arc<dyn Runtime>,
    transport: Arc<dyn RelayTransport>,
    relay_events: async_channel::Receiver<RelayTransportEvent>,
    channels: CallChannels,
    eng: CallEngine,
) -> MediaCloseReason {
    #[cfg(feature = "instance-clock")]
    {
        let epoch = rt.monotonic_time();
        let wallclock_ms = rt.wall_time_millis().max(0) as u64;
        let clock = Arc::clone(&rt);
        run_call_with_clock_and_wallclock(
            rt,
            transport,
            relay_events,
            channels,
            eng,
            move || {
                clock
                    .monotonic_time()
                    .saturating_duration_since(epoch)
                    .as_millis() as u64
            },
            wallclock_ms,
        )
        .await
    }
    #[cfg(not(feature = "instance-clock"))]
    {
        let epoch = Instant::now();
        let wallclock_ms = crate::time::now_millis().max(0) as u64;
        run_call_with_clock_and_wallclock(
            rt,
            transport,
            relay_events,
            channels,
            eng,
            move || epoch.elapsed().as_millis() as u64,
            wallclock_ms,
        )
        .await
    }
}

/// [`run_call`] with an injectable monotonic clock, so tests can drive the keepalive/playout timers
/// deterministically without real-time sleeps. Native calls use [`crate::time::Instant`].
// Lifecycle span over the whole drive. The large channels/transport/clock args are skipped; only the
// non-PII call_id is recorded.
#[cfg_attr(
    feature = "tracing",
    tracing::instrument(
        name = "wa.voip.run_call",
        level = "debug",
        skip_all,
        fields(call_id = %eng.call_id())
    )
)]
#[cfg(all(test, feature = "voip-mlow"))]
async fn run_call_with_clock(
    rt: Arc<dyn Runtime>,
    transport: Arc<dyn RelayTransport>,
    relay_events: async_channel::Receiver<RelayTransportEvent>,
    channels: CallChannels,
    eng: CallEngine,
    now_ms: impl Fn() -> engine::Millis,
) -> MediaCloseReason {
    run_call_with_clock_and_wallclock(
        rt,
        transport,
        relay_events,
        channels,
        eng,
        now_ms,
        1_700_000_000_000,
    )
    .await
}

async fn run_call_with_clock_and_wallclock(
    rt: Arc<dyn Runtime>,
    mut transport: Arc<dyn RelayTransport>,
    mut relay_events: async_channel::Receiver<RelayTransportEvent>,
    channels: CallChannels,
    mut eng: CallEngine,
    now_ms: impl Fn() -> engine::Millis,
    wallclock_ms: u64,
) -> MediaCloseReason {
    eng.start(now_ms(), wallclock_ms);

    #[cfg(feature = "tracing")]
    let call_id = eng.call_id().to_string();

    // The mic feeds outgoing audio only; its liveness must not gate the call. Flipped false when the
    // mic channel closes so we stop polling it without tearing the call down (see the mic arm).
    let mut mic_open = true;
    let mut encoded_audio_open = true;

    // The recv-rekey is one-shot (the first callee `<accept>` picks the answering device). Flipped
    // false after the first event -- a rekey or the sender closing -- so the closed channel's
    // always-ready `Err` doesn't busy-spin the select (the mic arm has the same guard).
    let mut rekey_open = true;
    let mut group_ctl_open = true;

    // Same closed-channel guards for the video arms: a call that never wires a video source/control
    // sender must not busy-spin on their always-ready `Err`.
    let mut video_in_open = true;
    let mut timed_video_in_open = true;
    let mut video_generation = 0u64;
    let mut video_ctl_open = true;
    // Retire input after allocation or Disable, once the select futures release their borrows.
    let mut drain_video_in = false;
    let mut reset_video_fec = false;

    // Decouple sending from receive/playout. Outbound packets are queued and the in-flight send is
    // polled as one arm of the select, CONCURRENTLY with the relay/mic/timer arms -- so a slow or
    // stalled relay write (SCTP cwnd, a congested link, a loaded host) is simply pending here and never
    // freezes the inbound jitter buffer or the playout tick. Awaiting `transport.send()` inline coupled
    // the two: a slow send parked the loop, inbound packets queued then arrived in a burst, and the
    // playout tick fired late -- so the jitter buffer overflowed then underran (audible glitching,
    // worst whatsapp-rust<->whatsapp-rust where both ends stalled; the official client decouples them).
    // Video is queued per access unit so overload never leaves half an IDR on the wire.
    let mut send_queue: VecDeque<SendBatch> = VecDeque::new();
    let mut awaiting_video_keyframe = SendKeyframeGate::default();
    // Which of the send queue's own requirements the application has been told
    // about; see `announce_send_queue_keyframe`.
    let mut send_keyframe_announced: Option<u64> = None;
    // A keyframe request a saturated consumer queue refused, retried below.
    let mut undelivered_keyframe_request = false;
    let mut undelivered_media_connected = false;
    // Idle sentinel: a terminated `Fuse` is safe to re-select every iteration and never fires until a
    // real send replaces it; on completion it terminates itself, so no manual reset / re-poll hazard.
    // `BoxFuture` is `Send` natively but `?Send` on wasm (the transport is single-threaded there).
    let mut sending = InFlightSend::default();

    let mut timer: DeadlineTimer = Fuse::terminated();
    let mut armed_deadline: Option<engine::Millis> = None;
    // Outbound video leaves at the pacer's rate; its timer wakes the loop when video is all that
    // waits and the pacer is not ready for it yet.
    let mut pacer = VideoPacer::default();
    let mut pace_timer: DeadlineTimer = Fuse::terminated();
    let mut armed_pace: Option<engine::Millis> = None;

    // Why the drive ends, handed back to the shell so `VoipMediaSession::close` receives the real
    // reason instead of the `Local` default. A plain hangup leaves it `Local`; every break below
    // that is a failure records its own.
    let mut close_reason = MediaCloseReason::Local;

    // Only republished when a counter actually moved: comparing fifteen `u32`s is cheaper than
    // taking the lock, and on a healthy call only `rtp_received` and one decode counter ever move.
    let mut published_stats = crate::voip::media_stats::CallMediaStats::default();

    'drive: loop {
        let stats = eng.media_stats();
        if stats != published_stats {
            channels.media_stats.publish(stats);
            published_stats = stats;
        }
        // Drain every intent the last mutation produced; stop at the terminal Timeout.
        let mut pending_video = Vec::new();
        let mut reconnect_to = None;
        let mut sink_dropped = 0u32;
        let mut video_sink_dropped = 0u32;
        loop {
            match eng.poll_output() {
                // Queue for the in-flight send arm; never await the write in this loop.
                output @ (Output::Transmit(_) | Output::RetransmitVideo(_)) => {
                    let dropped = match output {
                        Output::RetransmitVideo(data) => enqueue_batch(
                            &mut send_queue,
                            &mut awaiting_video_keyframe,
                            SendBatch::retransmit_video(data),
                        ),
                        Output::Transmit(data) => queue_transmit(
                            &mut send_queue,
                            &mut pending_video,
                            &mut awaiting_video_keyframe,
                            data,
                        ),
                        _ => unreachable!(),
                    };
                    reset_video_fec |= dropped.video_access_units != 0;
                    if dropped.packets != 0 {
                        let _ = channels.events.try_send(CallEvent::OutboundMediaDropped {
                            video_access_units: dropped.video_access_units,
                            packets: dropped.packets,
                        });
                    }
                }
                // Loss tolerant: drop the frame if the speaker can't keep up. Counted, because the
                // engine has already recorded the frame as produced and this is the only place that
                // can tell "the application did not take it" from "the call carried nothing".
                Output::Playout(pcm) => {
                    if channels.speaker.try_send(pcm).is_err() {
                        sink_dropped = sink_dropped.saturating_add(1);
                    }
                }
                Output::EncodedAudio(frame) => {
                    if channels.encoded_audio_out.try_send(frame).is_err() {
                        sink_dropped = sink_dropped.saturating_add(1);
                    }
                }
                // Same policy for video: a stalled sink sheds frames, never the drive loop.
                // A shed access unit leaves every later one referencing a picture
                // the consumer never got, so it is worth a request -- but only
                // `Full` is a shed. `Closed` means nobody is decoding at all, and
                // asking once an interval for the rest of the call would buy the
                // peer nothing but its largest frame.
                Output::VideoPlayout(frame) => {
                    if let Err(async_channel::TrySendError::Full(_)) =
                        channels.video_out.try_send(frame)
                    {
                        video_sink_dropped = video_sink_dropped.saturating_add(1);
                    }
                }
                Output::Event(ev) => {
                    if matches!(ev, CallEvent::MediaConnected) {
                        // Commit lifecycle independently of a full public event queue. This is
                        // not another subscriber: Receiver clones compete for the same stream.
                        queue_media_connected_event(
                            &channels.events,
                            &channels.media_stats,
                            &mut undelivered_media_connected,
                        );
                        continue;
                    }
                    let keyframe_request = matches!(ev, CallEvent::VideoKeyframeNeeded);
                    let delivered = publish_engine_event(&channels.events, ev);
                    if keyframe_request {
                        // Assigned, not just set: a request that lands retires
                        // whatever an earlier refusal left outstanding, which by
                        // then is a requirement the consumer has heard about or
                        // one the encoder already satisfied on its own.
                        undelivered_keyframe_request = !delivered;
                    }
                }
                Output::ReconnectRelay(endpoint) => {
                    // Anything queued before this intent targets the retired relay. Later outputs in
                    // the same drain include the fresh Allocate and are retained for the new channel.
                    prepare_relay_reconnect(
                        &mut send_queue,
                        &mut pending_video,
                        &mut awaiting_video_keyframe,
                    );
                    reset_video_fec = true;
                    reconnect_to = Some(endpoint);
                }
                Output::Timeout(_) => {
                    if !pending_video.is_empty() {
                        let dropped = enqueue_batch(
                            &mut send_queue,
                            &mut awaiting_video_keyframe,
                            SendBatch::video(std::mem::take(&mut pending_video)),
                        );
                        reset_video_fec |= dropped.video_access_units != 0;
                        if dropped.packets != 0 {
                            let _ = channels.events.try_send(CallEvent::OutboundMediaDropped {
                                video_access_units: dropped.video_access_units,
                                packets: dropped.packets,
                            });
                        }
                    }
                    break;
                }
            }
        }
        if transport.send_backlog() > TRANSPORT_VIDEO_CONGESTION_BYTES {
            let dropped = shed_video_for_congestion(&mut send_queue, &mut awaiting_video_keyframe);
            if dropped.packets != 0 {
                reset_video_fec |= dropped.video_access_units != 0;
                let _ = channels.events.try_send(CallEvent::OutboundMediaDropped {
                    video_access_units: dropped.video_access_units,
                    packets: dropped.packets,
                });
            }
        }

        if reset_video_fec {
            reset_video_fec = false;
            eng.reset_video_fec();
            // A queued repair may already include the discarded AU, even when its own AU survives.
            let packets = discard_queued_fec(&mut send_queue, &mut pending_video);
            if packets != 0 {
                let _ = channels.events.try_send(CallEvent::OutboundMediaDropped {
                    video_access_units: 0,
                    packets,
                });
            }
        }
        // Reported after the drain rather than per frame: the engine only reads its counters
        // between mutations, and one fold per iteration keeps a stalled sink from costing a call
        // that is already behind anything per packet.
        if sink_dropped != 0 {
            eng.note_audio_sink_dropped(sink_dropped);
        }
        // After the drain, so the request joins an outbox this loop is no longer
        // walking. Coalesced: a stalled sink sheds a run of units describing one
        // stall, and the engine's throttle turns that run into one request.
        if video_sink_dropped != 0 {
            eng.note_video_sink_dropped(video_sink_dropped);
            eng.request_peer_keyframe(now_ms(), KeyframeUrgency::Coalesced);
        }

        // Only where there is a picture to unblock: a relay reconnect raises the
        // requirement whether or not video was ever enabled, and an audio-only
        // application has no IDR to give.
        let send_queue_needs_keyframe = (awaiting_video_keyframe.awaiting()
            && eng.video_send_active())
        .then_some(awaiting_video_keyframe.raised);
        announce_send_queue_keyframe(
            &channels.events,
            send_queue_needs_keyframe,
            &mut send_keyframe_announced,
            &mut undelivered_keyframe_request,
        );
        retry_keyframe_request(
            &channels.events,
            &mut undelivered_keyframe_request,
            // Either requirement keeps the request owed: an IDR the engine no
            // longer needs can still be the one the send queue is holding the
            // picture for, and cancelling on the engine's flag alone would
            // leave every delta dropped with nobody asked for a keyframe. A peer's
            // PLI owes an IDR too, though it gates nothing.
            eng.video_keyframe_required()
                || eng.video_keyframe_requested_by_peer()
                || send_queue_needs_keyframe.is_some(),
        );

        // The terminal event above must reach the consumer before transport teardown.
        if eng.is_terminated() {
            break 'drive;
        }
        retry_media_connected_event(&channels.events, &mut undelivered_media_connected);

        if let Some(endpoint) = reconnect_to {
            // An in-flight write belongs to the retired channel and is delivery-ambiguous. Drop it;
            // the fresh Allocate emitted after ReconnectRelay establishes the replacement path.
            sending = InFlightSend::default();
            let current_transport = transport.clone();
            let reconnect = current_transport.reconnect(endpoint).fuse();
            let timeout = rt.sleep(RELAY_RECONNECT_TIMEOUT).fuse();
            futures::pin_mut!(reconnect, timeout);
            let reconnect_result = futures::select_biased! {
                result = reconnect => result,
                () = timeout => {
                    let _ = publish_engine_event(&channels.events, CallEvent::RelayReconnectTimedOut);
                    close_reason = MediaCloseReason::RelayDisconnected;
                    break 'drive;
                },
            };
            let Ok((replacement, replacement_events)) = reconnect_result else {
                close_reason = MediaCloseReason::RelayDisconnected;
                break 'drive;
            };
            let retired = std::mem::replace(&mut transport, replacement);
            relay_events = replacement_events;
            disconnect_relay_bounded(&*rt, &*retired).await;
            eng.relay_reconnected(now_ms());
            // The reconnect restarts every deadline from `now`, so an armed sleep still points at the
            // retired relay's schedule. Drop it and let the arming step below build the new one.
            timer = Fuse::terminated();
            armed_deadline = None;
        }

        // Start the next queued send when none is in flight. The future owns an Arc clone, so it is
        // `'static` (no borrow of the loop's `transport`).
        let now = now_ms();
        if sending.future.is_terminated()
            && let Some((data, kind)) = pop_next_packet(&mut send_queue, pacer.ready(now))
        {
            if kind.is_video() {
                pacer.sent(now, data.len());
            }
            sending.fec_bytes = if parse_rtp_header(&data)
                .is_some_and(|header| header.payload_type == RTP_PAYLOAD_TYPE_VIDEO_FEC)
            {
                data.len()
            } else {
                0
            };
            // A retransmission keeps the offset it was first sent with: it answers for a packet
            // the peer has already timed, and its picture is long past capture.
            let data = if kind == SendBatchKind::Video {
                eng.prepare_video_departure(now, data)
            } else {
                data
            };
            let t = transport.clone();
            let fut: BoxFuture<'static, crate::voip::transport::RelayResult<()>> =
                Box::pin(async move { t.send(data).await });
            sending.future = fut.fuse();
            sending.kind = Some(kind);
        }

        // Nothing went out although video is queued: the pacer is holding it. Wake when it may go.
        // A send in flight needs no timer, since its completion wakes the loop anyway.
        let pace_due = (sending.future.is_terminated()
            && send_queue.iter().any(|batch| batch.kind.is_video()))
        .then(|| pacer.ready_at());
        if pace_due != armed_pace || (pace_due.is_some() && pace_timer.is_terminated()) {
            pace_timer = match pace_due {
                Some(at) => rt
                    .sleep(Duration::from_millis(at.saturating_sub(now_ms())))
                    .fuse(),
                None => Fuse::terminated(),
            };
            armed_pace = pace_due;
        }

        // Deadlines are absolute, so a sleep already armed for this one still expires at the right
        // instant and is reused rather than rebuilt (a rebuild is a boxed future plus a
        // register/deregister in the runtime's timer wheel). Rearm when the engine moved the deadline,
        // and after a fire: a spent `Fuse` never resolves again, which would leave the call with no
        // keepalive and no playout.
        let deadline = eng.poll_timeout().filter(|at| *at != engine::NEVER);
        if deadline != armed_deadline || (deadline.is_some() && timer.is_terminated()) {
            timer = match deadline {
                Some(at) => rt
                    .sleep(Duration::from_millis(at.saturating_sub(now_ms())))
                    .fuse(),
                None => Fuse::terminated(),
            };
            armed_deadline = deadline;
        }

        // Poll the mic only while its channel is open. A closed mic must NOT end the call: OS mute can
        // make the mic source (e.g. `pw-record`) EOF, closing this channel, and the keepalive + playout
        // have to keep running or the relay drops us after ~4s of no traffic and the peer reconnects.
        // On close we disable the arm (a closed async_channel is always-ready `Err`, which would
        // otherwise busy-spin the select and starve the timer) and keep driving with a pending mic.
        let mic = &channels.mic;
        let mic_fut = async move {
            if mic_open {
                mic.recv().await
            } else {
                std::future::pending().await
            }
        }
        .fuse();
        futures::pin_mut!(mic_fut);

        let encoded_audio = &channels.encoded_audio_in;
        let encoded_audio_fut = async move {
            if encoded_audio_open {
                encoded_audio.recv().await
            } else {
                std::future::pending().await
            }
        }
        .fuse();
        futures::pin_mut!(encoded_audio_fut);

        // Caller-only recv-rekey: the answering device's LID. Parked (pending) when there is no rekey
        // channel (callee/esp32) or once consumed, mirroring the mic arm so a closed channel can't spin.
        let rekey_live = rekey_open && channels.rekey.is_some();
        let rekey_ch = channels.rekey.as_ref();
        let rekey_fut = async move {
            if rekey_live {
                rekey_ch.expect("rekey_live implies Some").recv().await.ok()
            } else {
                std::future::pending().await
            }
        }
        .fuse();
        futures::pin_mut!(rekey_fut);

        let group_ctl_live = group_ctl_open && channels.group_ctl.is_some();
        let group_ctl_ch = channels.group_ctl.as_ref();
        let group_ctl_fut = async move {
            if group_ctl_live {
                group_ctl_ch
                    .expect("group_ctl_live implies Some")
                    .recv()
                    .await
                    .ok()
            } else {
                std::future::pending().await
            }
        }
        .fuse();
        futures::pin_mut!(group_ctl_fut);

        // Video source and control arms, guarded like the mic: a closed channel disables the arm
        // (a video source EOF must not end the call — audio keeps running after a downgrade).
        let video_in = &channels.video_in;
        let video_in_fut = async move {
            if video_in_open {
                video_in.recv().await
            } else {
                std::future::pending().await
            }
        }
        .fuse();
        futures::pin_mut!(video_in_fut);

        let timed_video_in = channels.timed_video_in.as_ref();
        let timed_video_in_live = timed_video_in_open && timed_video_in.is_some();
        let timed_video_in_fut = async move {
            if timed_video_in_live {
                timed_video_in
                    .expect("timed_video_in_open implies Some")
                    .recv()
                    .await
            } else {
                std::future::pending().await
            }
        }
        .fuse();
        futures::pin_mut!(timed_video_in_fut);

        let video_ctl = &channels.video_ctl;
        let video_ctl_fut = async move {
            if video_ctl_open {
                video_ctl.recv().await
            } else {
                std::future::pending().await
            }
        }
        .fuse();
        futures::pin_mut!(video_ctl_fut);

        // Wait for exactly one input, then apply it. A dropped (unready) recv future loses nothing:
        // async_channel only dequeues on a ready poll.
        // Biased: the in-flight send first so it always makes progress (drain the queue, surface a send
        // failure) -- a slow send is pending here and yields to the arms below, so it can't stall them.
        // Then the recv-rekey BEFORE relay: if the answering device's LID and its first media packet are
        // both ready, apply the rekey first so that packet decrypts under the right keys (no startup
        // garbage frame). Then relay before the timer: drain a ready inbound packet into the jitter buffer
        // BEFORE the playout tick (no phase-slip underrun), firing an overdue timer in-line so a relay/mic
        // flood can't starve the keepalive/playout.
        futures::select_biased! {
            // The in-flight send completed. A failure tears the call down (the old inline behavior).
            res = &mut sending.future => {
                sending.kind = None;
                if let Err(error) = res {
                    close_reason = MediaCloseReason::SendFailed(error.to_string());
                    break 'drive;
                }
                if sending.fec_bytes != 0 {
                    eng.note_video_fec_sent(sending.fec_bytes);
                }
                sending.fec_bytes = 0;
            },
            // Rekey recv to the device that answered, before its media reaches the relay arm below.
            answer = rekey_fut => {
                rekey_open = false; // one-shot: an answer or the sender closing both disable the arm
                if let Some(answer) = answer {
                    // Codec first: rekeying decides which keys decrypt the next packet, and this
                    // decides what the plaintext under them means. Getting either wrong is silence,
                    // and both have to be right before the first inbound packet either way.
                    if let Some(codec) = answer.audio_codec {
                        // Compared as FORMATS: a peer clearing the capability moves an escape-profile
                        // call from MLOW's container to native Opus without changing the codec name,
                        // and codec equality reads that real change as no change -- leaving queued
                        // packets with rewritten TOCs to reach a peer that cannot parse them.
                        let before = eng.active_audio_format();
                        if let Err(e) = eng.switch_audio_codec(codec, engine::CodecDecisionSource::Negotiated) {
                            log::debug!("voip: peer capability selected {codec:?}, not switching: {e}");
                        } else if eng.active_audio_format() != before {
                            // Whatever is queued was protected under the grammar the peer has just
                            // told us it does not speak, so sending it delays the audio it CAN
                            // decode behind bytes that will only feed its decoder garbage. Retire
                            // the unstarted audio; video is unaffected by an audio codec change, and
                            // control must survive. A batch already begun is left alone: the write
                            // is mid-flight and cancelling it is delivery-ambiguous, so at most one
                            // packet of the old grammar reaches the peer.
                            let dropped = purge_queued(
                                &mut send_queue,
                                &mut pending_video,
                                &mut awaiting_video_keyframe,
                                |batch| !batch.started && batch.kind == SendBatchKind::Media,
                            );
                            if dropped.packets != 0 {
                                let _ = channels.events.try_send(CallEvent::OutboundMediaDropped {
                                    video_access_units: dropped.video_access_units,
                                    packets: dropped.packets,
                                });
                            }
                        }
                    }
                    // The `<accept>` is also the caller's proof that the callee picked up, which
                    // is what arms the health watchdog: the relay was allocated back when the
                    // server acked the offer, long before anyone answered.
                    if !eng.accept_peer_answer(now_ms(), &answer.answering_lid) {
                        break 'drive; // malformed stored call_key (a setup invariant violated)
                    }
                }
            },
            group = group_ctl_fut => {
                match group.map(NormalizedGroupControl::from) {
                    Some(NormalizedGroupControl::Update {
                        update,
                        paired_epoch,
                    }) => {
                        let previous_epoch = eng.group_epoch_transaction();
                        let update_accepted = match eng.apply_group_update(now_ms(), &update) {
                            Ok(crate::voip::GroupRosterApply::Applied) => {
                                let epoch_advanced = update.rekey_requested
                                    || eng.group_epoch_transaction() != previous_epoch;
                                let mut dropped = purge_group_transition_media(
                                    &mut send_queue,
                                    &mut pending_video,
                                    &mut awaiting_video_keyframe,
                                    epoch_advanced,
                                    update.media == "audio",
                                );
                                let in_flight = cancel_in_flight_group_media(
                                    &mut sending,
                                    epoch_advanced,
                                    update.media == "audio",
                                );
                                dropped.video_access_units = dropped
                                    .video_access_units
                                    .saturating_add(in_flight.video_access_units);
                                dropped.packets =
                                    dropped.packets.saturating_add(in_flight.packets);
                                reset_video_fec |= dropped.video_access_units != 0;
                                if dropped.packets != 0 {
                                    let _ = channels.events.try_send(
                                        CallEvent::OutboundMediaDropped {
                                            video_access_units: dropped.video_access_units,
                                            packets: dropped.packets,
                                        },
                                    );
                                }
                                true
                            }
                            Ok(_) => true,
                            Err(error) => {
                                if is_fatal_group_update_error(&error) {
                                    log::warn!(
                                        "voip: ending group media on transaction {}: {error}",
                                        update.transaction_id
                                    );
                                    break 'drive;
                                }
                                let _ = channels.events.try_send(
                                    CallEvent::GroupControlRejected {
                                        control: engine::GroupControlKind::Update,
                                    },
                                );
                                false
                            }
                        };
                        if update_accepted
                            && let Some(epoch) = paired_epoch
                        {
                            apply_group_epoch_control(
                                &mut eng,
                                epoch,
                                &mut send_queue,
                                &mut pending_video,
                                &mut awaiting_video_keyframe,
                                &mut sending,
                                &channels.events,
                            );
                        } else if paired_epoch.is_some() {
                            // A transition is indivisible: rejecting its roster also discards the
                            // paired key, so surface both halves instead of hiding the lost epoch.
                            let _ = channels.events.try_send(CallEvent::GroupControlRejected {
                                control: engine::GroupControlKind::Epoch,
                            });
                        }
                    }
                    Some(NormalizedGroupControl::RawEpoch(epoch)) => {
                        apply_group_epoch_control(
                            &mut eng,
                            epoch,
                            &mut send_queue,
                            &mut pending_video,
                            &mut awaiting_video_keyframe,
                            &mut sending,
                            &channels.events,
                        );
                    }
                    Some(NormalizedGroupControl::Reaction(emoji)) => {
                        if eng.send_group_reaction(now_ms(), &emoji).is_err() {
                            let _ = channels.events.try_send(CallEvent::GroupControlRejected {
                                control: engine::GroupControlKind::Reaction,
                            });
                        }
                    }
                    None => group_ctl_open = false,
                }
                let now = now_ms();
                if let Some(at) = eng.poll_timeout()
                    && at != engine::NEVER
                    && now >= at
                {
                    eng.handle_input(now, Input::Timeout);
                }
            },
            // State control before orientation and media, so a Disable always purges before a later
            // Enable can admit frames from the replacement source.
            ctl = video_ctl_fut => {
                match ctl {
                    Ok(VideoControl::SetInputGeneration(generation)) => {
                        video_generation = generation;
                    }
                    Ok(VideoControl::SetTimestampStride(ts_stride)) => {
                        let _ = eng.set_video_timestamp_stride(ts_stride);
                    }
                    Ok(VideoControl::SetFec(config)) => eng.set_video_fec(config),
                    Ok(VideoControl::Enable) => {
                        // False only for a control-only engine or a malformed stored callKey; the
                        // audio plane already validated the key, so treat it as a no-op not fatal.
                        let _ = eng.enable_video();
                    }
                    Ok(VideoControl::EnableAwaitingAccept) => {
                        let _ = eng.enable_video_gated();
                    }
                    Ok(VideoControl::Disable) => {
                        eng.disable_video();
                        reset_video_fec = true;
                        let dropped = purge_unstarted_video(
                            &mut send_queue,
                            &mut awaiting_video_keyframe,
                        );
                        if dropped.packets != 0 {
                            let _ = channels.events.try_send(CallEvent::OutboundMediaDropped {
                                video_access_units: dropped.video_access_units,
                                packets: dropped.packets,
                            });
                        }
                        drain_video_in = true;
                    }
                    Ok(VideoControl::DisableOutbound) => {
                        eng.gate_video_outbound();
                        reset_video_fec = true;
                        let dropped = purge_unstarted_video(
                            &mut send_queue,
                            &mut awaiting_video_keyframe,
                        );
                        if dropped.packets != 0 {
                            let _ = channels.events.try_send(CallEvent::OutboundMediaDropped {
                                video_access_units: dropped.video_access_units,
                                packets: dropped.packets,
                            });
                        }
                        drain_video_in = true;
                    }
                    Ok(VideoControl::DisableKeepLegacy) => {
                        eng.disable_video();
                        reset_video_fec = true;
                        let dropped = purge_unstarted_video(
                            &mut send_queue,
                            &mut awaiting_video_keyframe,
                        );
                        if dropped.packets != 0 {
                            let _ = channels.events.try_send(CallEvent::OutboundMediaDropped {
                                video_access_units: dropped.video_access_units,
                                packets: dropped.packets,
                            });
                        }
                        // Keep queued legacy AUs: this control is used only while replacing one
                        // legacy source with another, and the replacement shares this queue. The
                        // legacy API never carried source generations, so an old tail may precede
                        // the replacement's first AU exactly as it did before timestamped input.
                        drain_video_in = false;
                    }
                    Ok(VideoControl::RequireKeyframe) => eng.require_video_keyframe(),
                    Ok(VideoControl::RequestPeerKeyframe(urgency)) => {
                        eng.request_peer_keyframe(now_ms(), urgency);
                    }
                    Ok(VideoControl::SetOrientation(o)) => eng.set_peer_video_orientation(o),
                    Ok(VideoControl::SetParticipantOrientation {
                        participant,
                        orientation,
                    }) => eng.set_participant_video_orientation(participant, orientation),
                    Err(_) => video_ctl_open = false,
                }
                // Fire an overdue timer like the other ready arms so a stream of control messages
                // cannot keep this arm hot and defer the keepalive.
                let now = now_ms();
                if let Some(at) = eng.poll_timeout()
                    && at != engine::NEVER
                    && now >= at
                {
                    eng.handle_input(now, Input::Timeout);
                }
            },
            ev = relay_events.recv().fuse() => match ev {
                Ok(RelayTransportEvent::PacketReceived(data)) => {
                    let was_allocated = eng.is_allocated();
                    eng.handle_input(now_ms(), Input::RelayPacket(&data));
                    if !was_allocated && eng.is_allocated() && !eng.is_group() {
                        drain_video_in = true;
                    }
                    let now = now_ms();
                    if let Some(at) = eng.poll_timeout()
                        && at != engine::NEVER
                        && now >= at
                    {
                        eng.handle_input(now, Input::Timeout);
                    }
                }
                Ok(RelayTransportEvent::InboundDropped(packets)) => {
                    eng.note_inbound_dropped(packets);
                    // Same overdue-timer check the packet arm does. This arm has priority over the
                    // timer arm, so a sustained run of drop reports -- exactly what a call under
                    // backpressure produces -- would otherwise starve playout and the keepalive
                    // while reporting that it is starving.
                    let now = now_ms();
                    if let Some(at) = eng.poll_timeout()
                        && at != engine::NEVER
                        && now >= at
                    {
                        eng.handle_input(now, Input::Timeout);
                    }
                }
                // The channel is already open by the time we run; Connected is a redundant confirm.
                Ok(RelayTransportEvent::Connected) => {}
                Ok(RelayTransportEvent::Disconnected(reason)) => {
                    log::warn!("voip: relay channel closed: {reason:?}");
                    close_reason = MediaCloseReason::RelayDisconnected;
                    break 'drive;
                }
                Err(_) => {
                    close_reason = MediaCloseReason::RelayDisconnected;
                    break 'drive;
                }
            },
            frame = mic_fut => match frame {
                Ok(pcm) => {
                    eng.handle_input(now_ms(), Input::MicFrame(&pcm));
                    let now = now_ms();
                    if let Some(at) = eng.poll_timeout()
                        && at != engine::NEVER
                        && now >= at
                    {
                        eng.handle_input(now, Input::Timeout);
                    }
                }
                // Mic source gone (e.g. muted -> pw-record EOF). Stop polling it but keep the call
                // alive: muting the mic must not hang up the call (see the comment above).
                Err(_) => mic_open = false,
            },
            frame = encoded_audio_fut => match frame {
                Ok(encoded) => {
                    eng.handle_input(now_ms(), Input::EncodedAudio(&encoded));
                    let now = now_ms();
                    if let Some(at) = eng.poll_timeout()
                        && at != engine::NEVER
                        && now >= at
                    {
                        eng.handle_input(now, Input::Timeout);
                    }
                }
                Err(_) => encoded_audio_open = false,
            },
            au = video_in_fut => match au {
                Ok(au) => {
                    eng.handle_input(now_ms(), Input::VideoFrame(&au));
                    let now = now_ms();
                    if let Some(at) = eng.poll_timeout()
                        && at != engine::NEVER
                        && now >= at
                    {
                        eng.handle_input(now, Input::Timeout);
                    }
                }
                // Video source gone (encoder EOF / downgrade released it): disable the arm but keep
                // the call alive, exactly like the mic.
                Err(_) => video_in_open = false,
            },
            timed = timed_video_in_fut => match timed {
                Ok(frame) => {
                    if frame.generation == video_generation {
                        let now = now_ms();
                        // Onto the drive clock by age: the source's instant and `now_ms` share no
                        // origin, and in tests the drive clock is not the monotonic one at all.
                        let captured = frame.captured_at.map(|at| {
                            now.saturating_sub(
                                u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX),
                            )
                        });
                        eng.handle_oriented_video_frame_at(
                            now,
                            &frame.data,
                            frame.timestamp,
                            captured,
                            frame.orientation,
                        );
                    }
                    let now = now_ms();
                    if let Some(at) = eng.poll_timeout()
                        && at != engine::NEVER
                        && now >= at
                    {
                        eng.handle_input(now, Input::Timeout);
                    }
                }
                Err(_) => timed_video_in_open = false,
            },
            _ = &mut timer => eng.handle_input(now_ms(), Input::Timeout),
            // The pacer let the next video packet go; the top of the loop sends it.
            () = &mut pace_timer => {},
        }

        // Post-select: the arm futures have released their channel borrows.
        if drain_video_in {
            drain_video_in = false;
            // Drain the backlog before the allocation's keyframe request reaches the producer.
            // Bound each drain so a concurrent encoder cannot keep this loop busy indefinitely.
            for _ in 0..channels.video_in.len() {
                let _ = channels.video_in.try_recv();
            }
            if let Some(input) = channels.timed_video_in.as_ref() {
                for _ in 0..input.len() {
                    let _ = input.try_recv();
                }
            }
        }
    }

    // The loop publishes at the TOP of each iteration, so whatever the last one counted -- and the
    // last iteration is where a failing call does most of its counting -- would never be published.
    // Publish once more on the way out, so the final snapshot is the final state.
    channels.media_stats.publish(eng.media_stats());

    // Any local exit (relay disconnect or send failure -- not a closed mic, which only disables its
    // arm) tears down the transport so the platform's relay read pump -- which may be parked in recv()
    // with no packet coming -- sees the channel close, returns, and releases its task and socket.
    #[cfg(feature = "tracing")]
    tracing::debug!(call_id = %call_id, "voip call drive ended");
    transport.disconnect().await;
    close_reason
}

#[cfg(all(test, feature = "voip-mlow"))]
mod tests {
    use super::*;
    use crate::runtime::AbortHandle;
    use crate::time::Instant;
    use crate::types::group_call::{
        GroupCallDevice, GroupCallParticipant, GroupCallRelay, GroupCallRelayEndpoint,
        GroupCallUpdate,
    };
    use crate::voip::AudioCodec;
    use crate::voip::demux::{RelayPacketKind, classify_relay_packet};
    use crate::voip::engine::{CallConfig, GroupEngineConfig, SequentialTxIds};
    use crate::voip::mlow::MlowEncoder;
    use crate::voip::session::{CallDirection, MediaPipeline, MediaPipelineParams};
    use crate::voip::{RelayDisconnectReason, stun};
    use async_trait::async_trait;
    use bytes::Bytes;
    use portable_atomic::{AtomicBool, AtomicU64};
    use std::collections::HashMap;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wacore_binary::{Jid, Server};

    #[test]
    fn local_roster_removal_is_the_only_fatal_group_media_update_error() {
        assert!(is_fatal_group_update_error(
            &engine::EngineError::GroupMedia(GroupMediaError::LocalParticipantRemoved)
        ));
        assert!(!is_fatal_group_update_error(
            &engine::EngineError::GroupMedia(GroupMediaError::Pipeline)
        ));
    }

    /// Runtime whose `sleep` never resolves, so the driver is exercised purely by the relay-event
    /// stream (the timer arm stays pending). `spawn` is unused: the shell spawns `run_call`, not the
    /// loop itself.
    struct PendingSleepRuntime;
    #[async_trait]
    impl Runtime for PendingSleepRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: crate::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(&self, _f: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) -> AbortHandle {
            AbortHandle::noop()
        }
        fn sleep(&self, _d: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(futures::future::pending())
        }
        fn spawn_blocking(
            &self,
            _f: Box<dyn FnOnce() + Send + 'static>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async {})
        }
        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            None
        }
    }

    #[derive(Default)]
    struct RecordingTransport {
        sent: Mutex<Vec<Bytes>>,
        /// Where to answer an Allocate as a relay does, for a test whose video must go out.
        allocate_answers: Option<async_channel::Sender<RelayTransportEvent>>,
    }
    #[async_trait]
    impl RelayTransport for RecordingTransport {
        async fn send(&self, data: Bytes) -> crate::voip::transport::RelayResult<()> {
            if let Some(answers) = &self.allocate_answers
                && stun::stun_message_type(&data) == Some(stun::MSG_ALLOCATE_REQUEST)
                && let Some(transaction_id) = stun::stun_transaction_id(&data)
                && let Ok(transaction_id) = <[u8; 12]>::try_from(transaction_id)
            {
                let ok = stun::encode_stun_request(
                    stun::MSG_ALLOCATE_SUCCESS,
                    &transaction_id,
                    &[],
                    None,
                    false,
                );
                let _ = answers.try_send(RelayTransportEvent::PacketReceived(Bytes::from(ok)));
            }
            self.sent.lock().unwrap().push(data);
            Ok(())
        }
        async fn disconnect(&self) {}
    }

    type ReplacementRelay = (
        Arc<dyn RelayTransport>,
        async_channel::Receiver<RelayTransportEvent>,
    );

    struct ReconnectTransport {
        sent: Mutex<Vec<Bytes>>,
        reconnects: Mutex<Vec<std::net::SocketAddr>>,
        replacement: Mutex<Option<ReplacementRelay>>,
    }

    #[derive(Default)]
    struct HangingReconnectTransport {
        reconnects: AtomicUsize,
        disconnects: AtomicUsize,
    }

    #[async_trait]
    impl RelayTransport for HangingReconnectTransport {
        async fn send(&self, _data: Bytes) -> crate::voip::transport::RelayResult<()> {
            Ok(())
        }

        async fn disconnect(&self) {
            self.disconnects.fetch_add(1, Ordering::Relaxed);
        }

        async fn reconnect(
            &self,
            _endpoint: std::net::SocketAddr,
        ) -> crate::voip::transport::RelayResult<(
            Arc<dyn RelayTransport>,
            async_channel::Receiver<RelayTransportEvent>,
        )> {
            self.reconnects.fetch_add(1, Ordering::Relaxed);
            futures::future::pending().await
        }
    }

    struct ReconnectTimeoutRuntime;

    #[async_trait]
    impl Runtime for ReconnectTimeoutRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: crate::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(&self, _f: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) -> AbortHandle {
            AbortHandle::noop()
        }

        fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            if duration == RELAY_RECONNECT_TIMEOUT {
                Box::pin(async {})
            } else {
                Box::pin(futures::future::pending())
            }
        }

        fn spawn_blocking(
            &self,
            _f: Box<dyn FnOnce() + Send + 'static>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async {})
        }

        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            None
        }
    }

    #[derive(Default)]
    struct HangingDisconnectTransport {
        disconnects: AtomicUsize,
    }

    #[async_trait]
    impl RelayTransport for HangingDisconnectTransport {
        async fn send(&self, _data: Bytes) -> crate::voip::transport::RelayResult<()> {
            Ok(())
        }

        async fn disconnect(&self) {
            self.disconnects.fetch_add(1, Ordering::Relaxed);
            futures::future::pending().await
        }
    }

    #[async_trait]
    impl RelayTransport for ReconnectTransport {
        async fn send(&self, data: Bytes) -> crate::voip::transport::RelayResult<()> {
            self.sent.lock().unwrap().push(data);
            Ok(())
        }

        async fn disconnect(&self) {}

        async fn reconnect(
            &self,
            endpoint: std::net::SocketAddr,
        ) -> crate::voip::transport::RelayResult<(
            Arc<dyn RelayTransport>,
            async_channel::Receiver<RelayTransportEvent>,
        )> {
            self.reconnects.lock().unwrap().push(endpoint);
            self.replacement.lock().unwrap().take().ok_or_else(|| {
                crate::voip::transport::RelayTransportError::adapter(std::io::Error::other(
                    "replacement already consumed",
                ))
            })
        }
    }

    /// What the engine's throttle cannot do: it runs after the dequeue, so a burst queued while
    /// the drive loop is busy would sit in the mailbox whole before the first one reached it.
    #[test]
    fn video_control_channel_coalesces_peer_keyframe_requests() {
        let (tx, rx) = video_control_channel();

        for _ in 0..64 {
            assert!(tx.send(VideoControl::RequestPeerKeyframe(
                KeyframeUrgency::Coalesced
            )));
        }

        assert!(matches!(
            rx.try_recv(),
            Ok(VideoControl::RequestPeerKeyframe(
                KeyframeUrgency::Coalesced
            ))
        ));
        assert_eq!(rx.try_recv(), Err(async_channel::TryRecvError::Empty));
    }

    /// Coalescing must not answer the decoder that failed with the routine request it joined --
    /// nor the reverse, where a later routine ask would spend an already-queued bypass.
    #[test]
    fn a_pending_peer_keyframe_request_takes_the_higher_urgency() {
        let (tx, rx) = video_control_channel();

        assert!(tx.send(VideoControl::RequestPeerKeyframe(
            KeyframeUrgency::Coalesced
        )));
        assert!(tx.send(VideoControl::RequestPeerKeyframe(
            KeyframeUrgency::Immediate
        )));
        assert!(matches!(
            rx.try_recv(),
            Ok(VideoControl::RequestPeerKeyframe(
                KeyframeUrgency::Immediate
            ))
        ));
        assert_eq!(rx.try_recv(), Err(async_channel::TryRecvError::Empty));

        assert!(tx.send(VideoControl::RequestPeerKeyframe(
            KeyframeUrgency::Immediate
        )));
        assert!(tx.send(VideoControl::RequestPeerKeyframe(
            KeyframeUrgency::Coalesced
        )));
        assert!(matches!(
            rx.try_recv(),
            Ok(VideoControl::RequestPeerKeyframe(
                KeyframeUrgency::Immediate
            ))
        ));
    }

    #[test]
    fn video_control_channel_preserves_state_and_coalesces_orientation() {
        let (tx, rx) = video_control_channel();
        assert!(tx.send(VideoControl::Disable));
        for orientation in 0..100u8 {
            assert!(tx.send(VideoControl::SetOrientation(orientation % 4)));
        }
        assert!(tx.send(VideoControl::Enable));
        assert!(tx.send(VideoControl::RequireKeyframe));

        assert_eq!(rx.try_recv(), Ok(VideoControl::Disable));
        assert_eq!(rx.try_recv(), Ok(VideoControl::Enable));
        assert_eq!(rx.try_recv(), Ok(VideoControl::RequireKeyframe));
        assert_eq!(rx.try_recv(), Ok(VideoControl::SetOrientation(3)));
        assert_eq!(rx.try_recv(), Err(async_channel::TryRecvError::Empty));
    }

    #[test]
    fn readiness_waits_for_capacity_without_evicting_relay_allocation() {
        let (tx, rx) = async_channel::bounded(1);
        let stats = crate::voip::media_stats::MediaStatsCell::default();
        assert!(publish_engine_event(&tx, CallEvent::RelayAllocated));
        let mut pending = false;
        queue_media_connected_event(&tx, &stats, &mut pending);
        assert!(pending);
        assert_eq!(rx.try_recv(), Ok(CallEvent::RelayAllocated));
        retry_media_connected_event(&tx, &mut pending);
        assert!(!pending);
        assert_eq!(rx.try_recv(), Ok(CallEvent::MediaConnected));
        retry_media_connected_event(&tx, &mut pending);
        assert!(rx.is_empty());
    }

    #[test]
    fn rejected_readiness_never_enters_the_public_event_queue() {
        let (tx, rx) = async_channel::bounded(1);
        let stats = crate::voip::media_stats::MediaStatsCell::default();
        stats.on_media_connected(Box::new(|| false));
        let mut pending = false;
        queue_media_connected_event(&tx, &stats, &mut pending);
        assert!(!pending);
        retry_media_connected_event(&tx, &mut pending);
        assert!(rx.is_empty());
    }

    /// A refused request survives without displacing what the queue holds.
    #[test]
    fn a_refused_keyframe_request_waits_rather_than_evicting_or_vanishing() {
        let (tx, rx) = async_channel::bounded(1);
        let diagnostic = CallEvent::GroupControlRejected {
            control: engine::GroupControlKind::Update,
        };
        tx.try_send(diagnostic.clone()).expect("fills the queue");

        assert!(
            !publish_engine_event(&tx, CallEvent::VideoKeyframeNeeded),
            "a full queue refuses it"
        );
        let mut outstanding = true;
        retry_keyframe_request(&tx, &mut outstanding, true);
        assert!(outstanding, "still no room, so still outstanding");
        assert_eq!(
            rx.try_recv(),
            Ok(diagnostic),
            "and the event it would have evicted is still there"
        );

        retry_keyframe_request(&tx, &mut outstanding, true);
        assert!(!outstanding);
        assert_eq!(rx.try_recv(), Ok(CallEvent::VideoKeyframeNeeded));

        // Nothing to retry once it has landed.
        retry_keyframe_request(&tx, &mut outstanding, true);
        assert_eq!(rx.try_recv(), Err(async_channel::TryRecvError::Empty));
    }

    /// The send queue can require an IDR the engine does not: a relay
    /// reconnect, or a shed that discarded the protected access unit. Nothing
    /// else tells the application, and the retry must not cancel on the
    /// engine's flag while the queue is still dropping every delta.
    #[test]
    fn the_send_queues_own_keyframe_requirement_is_asked_for_and_kept() {
        let (tx, rx) = async_channel::bounded(4);
        let mut gate = SendKeyframeGate::default();
        let mut announced = None;
        let mut outstanding = false;

        gate.raise();
        announce_send_queue_keyframe(&tx, Some(gate.raised), &mut announced, &mut outstanding);
        assert_eq!(rx.try_recv(), Ok(CallEvent::VideoKeyframeNeeded));
        assert!(!outstanding, "it landed");

        // One requirement, one request -- including a raise while it stands.
        gate.raise();
        announce_send_queue_keyframe(&tx, Some(gate.raised), &mut announced, &mut outstanding);
        assert_eq!(rx.try_recv(), Err(async_channel::TryRecvError::Empty));

        // The engine can stop needing an IDR while the queue still does, and a
        // refused request stays owed across that.
        outstanding = true;
        retry_keyframe_request(&tx, &mut outstanding, false || true);
        assert!(!outstanding);
        assert_eq!(rx.try_recv(), Ok(CallEvent::VideoKeyframeNeeded));

        // The IDR arrives and the queue stops waiting.
        gate.satisfied();
        announce_send_queue_keyframe(&tx, None, &mut announced, &mut outstanding);
        assert_eq!(announced, None);
        gate.raise();
        announce_send_queue_keyframe(&tx, Some(gate.raised), &mut announced, &mut outstanding);
        assert_eq!(rx.try_recv(), Ok(CallEvent::VideoKeyframeNeeded));
    }

    /// The IDR the application produced can be accepted and then shed inside a
    /// single drive-loop iteration, so the loop never sees the requirement end.
    /// The replacement must still be asked for, or the queue drops every delta
    /// until the encoder's next natural keyframe.
    #[test]
    fn an_idr_shed_as_soon_as_it_was_accepted_is_asked_for_again() {
        let (tx, rx) = async_channel::bounded(4);
        let mut gate = SendKeyframeGate::default();
        let mut announced = None;
        let mut outstanding = false;

        gate.raise();
        announce_send_queue_keyframe(&tx, Some(gate.raised), &mut announced, &mut outstanding);
        assert_eq!(rx.try_recv(), Ok(CallEvent::VideoKeyframeNeeded));

        // Within one iteration: `enqueue_batch` takes the IDR, the shed that
        // follows discards it.
        gate.satisfied();
        gate.raise();

        announce_send_queue_keyframe(&tx, Some(gate.raised), &mut announced, &mut outstanding);
        assert_eq!(
            rx.try_recv(),
            Ok(CallEvent::VideoKeyframeNeeded),
            "the requirement is a new one, so it is asked for again"
        );
    }

    /// A refused announcement is owed, not lost.
    #[test]
    fn a_refused_send_queue_request_becomes_outstanding() {
        let (tx, rx) = async_channel::bounded(1);
        tx.try_send(CallEvent::GroupControlRejected {
            control: engine::GroupControlKind::Update,
        })
        .expect("fills the queue");
        let mut announced = None;
        let mut outstanding = false;

        announce_send_queue_keyframe(&tx, Some(1), &mut announced, &mut outstanding);
        assert!(outstanding, "refused, so still owed");
        let _ = rx.try_recv();
        retry_keyframe_request(&tx, &mut outstanding, true);
        assert!(!outstanding);
        assert_eq!(rx.try_recv(), Ok(CallEvent::VideoKeyframeNeeded));
    }

    /// A lifecycle event makes room by displacing the queue's oldest entry,
    /// which can be the keyframe request -- the one event whose loss is
    /// permanent. It goes back, and the next entry is shed in its place.
    #[test]
    fn a_lifecycle_event_sheds_something_other_than_the_keyframe_request() {
        let (tx, rx) = async_channel::bounded(2);
        assert!(publish_engine_event(&tx, CallEvent::VideoKeyframeNeeded));
        let diagnostic = CallEvent::GroupControlRejected {
            control: engine::GroupControlKind::Update,
        };
        assert!(publish_engine_event(&tx, diagnostic.clone()));

        assert!(publish_engine_event(&tx, CallEvent::RelayAllocated));
        let kept = std::iter::from_fn(|| rx.try_recv().ok()).collect::<Vec<_>>();
        assert_eq!(
            kept,
            vec![CallEvent::RelayAllocated, CallEvent::VideoKeyframeNeeded],
            "the diagnostic is what the lifecycle event cost, not the request"
        );
    }

    /// The engine settles its own requirement when an IDR reaches the wire, and
    /// the driver's outstanding request is about that same requirement: retrying
    /// it afterwards would buy a keyframe nobody is waiting on.
    #[test]
    fn an_idr_that_settled_the_requirement_cancels_the_retry() {
        let (tx, rx) = async_channel::bounded(1);
        tx.try_send(CallEvent::GroupControlRejected {
            control: engine::GroupControlKind::Update,
        })
        .expect("fills the queue");
        let mut outstanding = !publish_engine_event(&tx, CallEvent::VideoKeyframeNeeded);
        assert!(outstanding);

        // Room returns, but so did the encoder's own IDR.
        let _ = rx.try_recv();
        retry_keyframe_request(&tx, &mut outstanding, false);
        assert!(!outstanding);
        assert_eq!(rx.try_recv(), Err(async_channel::TryRecvError::Empty));
    }

    /// The refusal is about one requirement. If the encoder satisfies that one
    /// on its own and a later request lands, retrying the first would ask for a
    /// keyframe nothing is waiting on.
    #[test]
    fn a_delivered_request_retires_an_earlier_refusal() {
        let (tx, rx) = async_channel::bounded(1);
        tx.try_send(CallEvent::GroupControlRejected {
            control: engine::GroupControlKind::Update,
        })
        .expect("fills the queue");
        let mut outstanding = !publish_engine_event(&tx, CallEvent::VideoKeyframeNeeded);
        assert!(outstanding);

        let _ = rx.try_recv();
        outstanding = !publish_engine_event(&tx, CallEvent::VideoKeyframeNeeded);
        assert!(!outstanding, "the later request landed, so nothing is owed");
        assert_eq!(rx.try_recv(), Ok(CallEvent::VideoKeyframeNeeded));

        retry_keyframe_request(&tx, &mut outstanding, true);
        assert_eq!(
            rx.try_recv(),
            Err(async_channel::TryRecvError::Empty),
            "and no second copy follows it"
        );
    }

    // A slow consumer fills the event queue exactly when a call goes wrong. An event that is said
    // ONCE and is lost there is lost for good: the two audio ones below mean a call is deaf, or is
    // sending audio its peer cannot decode, and neither repeats.
    #[test]
    fn events_that_are_said_once_replace_saturated_diagnostics() {
        for said_once in [
            CallEvent::RelayAllocated,
            CallEvent::RelayAllocateFailed(486),
            CallEvent::RelayAllocateTimedOut,
            CallEvent::RelayReconnectTimedOut,
            CallEvent::AudioReceptionStalled {
                silent_for_ms: 3_000,
            },
            CallEvent::AudioCodecSourceIsFixed {
                sending: AudioCodec::Mlow,
                peer_expects: AudioCodec::Opus,
                source: engine::CodecDecisionSource::Negotiated,
            },
        ] {
            let (tx, rx) = async_channel::bounded(1);
            tx.try_send(CallEvent::GroupControlRejected {
                control: engine::GroupControlKind::Update,
            })
            .expect("diagnostic fills the event queue");

            let _ = publish_engine_event(&tx, said_once.clone());

            assert_eq!(rx.try_recv(), Ok(said_once));
            assert_eq!(rx.try_recv(), Err(async_channel::TryRecvError::Empty));
        }
    }

    // The other half of the rule: an event that repeats yields to the queue, because it will be
    // said again and displacing something else to say it early buys nothing.
    #[test]
    fn a_repeating_diagnostic_yields_to_a_full_queue() {
        let (tx, rx) = async_channel::bounded(1);
        let queued = CallEvent::GroupControlRejected {
            control: engine::GroupControlKind::Update,
        };
        tx.try_send(queued.clone()).expect("fills the queue");

        publish_engine_event(
            &tx,
            CallEvent::AudioSilent {
                silent_for_ms: 2_000,
                rtp_received: 40,
                frames_produced: 0,
                dominant_reason: crate::voip::media_stats::AudioSilenceReason::Unknown,
            },
        );

        assert_eq!(rx.try_recv(), Ok(queued));
        assert_eq!(rx.try_recv(), Err(async_channel::TryRecvError::Empty));
    }

    #[test]
    fn video_control_channel_coalesces_group_orientation_per_participant() {
        let (tx, rx) = video_control_channel();
        let participant = Jid::new("200002", Server::Lid).with_device(3);
        for orientation in 0..100u8 {
            assert!(tx.send(VideoControl::SetParticipantOrientation {
                participant: participant.clone(),
                orientation: orientation % 4,
            }));
        }
        assert!(
            tx.retained_len() <= 2,
            "one participant must retain at most one value and one wake marker"
        );
        assert_eq!(
            rx.try_recv(),
            Ok(VideoControl::SetParticipantOrientation {
                participant,
                orientation: 3,
            })
        );
        assert_eq!(rx.try_recv(), Err(async_channel::TryRecvError::Empty));
    }

    #[test]
    fn group_transitions_purge_only_packets_protected_under_stale_state() {
        let batch = |kind, packets: usize, started| SendBatch {
            packets: (0..packets)
                .map(|_| Bytes::from_static(b"packet"))
                .collect(),
            bytes: packets * 6,
            kind,
            started,
            video_keyframe: false,
            repairable: false,
        };

        let mut downgrade_queue = VecDeque::from([
            batch(SendBatchKind::Control, 1, false),
            batch(SendBatchKind::Media, 1, false),
            batch(SendBatchKind::Video, 2, true),
        ]);
        let mut pending_video = vec![Bytes::from_static(b"fragment")];
        let mut awaiting_keyframe = SendKeyframeGate::default();
        let dropped = purge_group_transition_media(
            &mut downgrade_queue,
            &mut pending_video,
            &mut awaiting_keyframe,
            false,
            true,
        );
        assert_eq!(dropped.video_access_units, 2);
        assert_eq!(dropped.packets, 3);
        assert_eq!(downgrade_queue.len(), 2);
        assert!(
            downgrade_queue
                .iter()
                .all(|batch| batch.kind != SendBatchKind::Video)
        );
        assert!(awaiting_keyframe.awaiting());

        downgrade_queue.push_back(batch(SendBatchKind::Video, 2, false));
        pending_video.push(Bytes::from_static(b"fragment"));
        let dropped = purge_group_transition_media(
            &mut downgrade_queue,
            &mut pending_video,
            &mut awaiting_keyframe,
            true,
            false,
        );
        assert_eq!(dropped.video_access_units, 2);
        assert_eq!(dropped.packets, 4);
        assert_eq!(downgrade_queue.len(), 1);
        assert_eq!(downgrade_queue[0].kind, SendBatchKind::Control);
        assert!(
            pending_video.is_empty(),
            "a new epoch must not leave a partial old-key access unit"
        );
    }

    #[test]
    fn relay_reconnect_drops_deltas_until_a_fresh_keyframe() {
        let video = |keyframe| SendBatch {
            packets: VecDeque::from([Bytes::from_static(b"video")]),
            bytes: 5,
            kind: SendBatchKind::Video,
            started: false,
            video_keyframe: keyframe,
            repairable: false,
        };
        let mut queue = VecDeque::from([video(false)]);
        let mut pending_video = vec![Bytes::from_static(b"fragment")];
        let mut awaiting_keyframe = SendKeyframeGate::default();

        prepare_relay_reconnect(&mut queue, &mut pending_video, &mut awaiting_keyframe);
        assert!(queue.is_empty());
        assert!(pending_video.is_empty());
        assert!(awaiting_keyframe.awaiting());

        let dropped = enqueue_batch(&mut queue, &mut awaiting_keyframe, video(false));
        assert_eq!(dropped.video_access_units, 1);
        assert!(queue.is_empty(), "delta frame must not enter the new path");

        let dropped = enqueue_batch(&mut queue, &mut awaiting_keyframe, video(true));
        assert_eq!(dropped.video_access_units, 0);
        assert_eq!(queue.len(), 1);
        assert!(!awaiting_keyframe.awaiting());
    }

    #[test]
    fn congestion_sheds_queued_video_whole_and_waits_for_a_keyframe() {
        let batch = |kind, started, keyframe| SendBatch {
            packets: VecDeque::from([Bytes::from_static(b"one"), Bytes::from_static(b"two")]),
            bytes: 6,
            kind,
            started,
            video_keyframe: keyframe,
            repairable: false,
        };
        let mut queue = VecDeque::from([
            // Already partly on the wire: cutting it would break it for the receiver.
            batch(SendBatchKind::Video, true, false),
            batch(SendBatchKind::Media, false, false),
            batch(SendBatchKind::Video, false, false),
            batch(SendBatchKind::VideoRetransmission, false, false),
            batch(SendBatchKind::Video, false, true),
        ]);
        let mut awaiting_keyframe = SendKeyframeGate::default();

        let dropped = shed_video_for_congestion(&mut queue, &mut awaiting_keyframe);
        assert_eq!(
            dropped.video_access_units, 2,
            "both queued access units go, whole"
        );
        assert_eq!(dropped.packets, 6);
        assert_eq!(
            queue.iter().map(|batch| batch.kind).collect::<Vec<_>>(),
            [SendBatchKind::Video, SendBatchKind::Media],
            "audio and the started access unit stay"
        );
        assert!(awaiting_keyframe.awaiting());

        let dropped = enqueue_batch(
            &mut queue,
            &mut awaiting_keyframe,
            batch(SendBatchKind::Video, false, false),
        );
        assert_eq!(
            dropped.video_access_units, 1,
            "a delta after the cut cannot decode"
        );
        let dropped = enqueue_batch(
            &mut queue,
            &mut awaiting_keyframe,
            batch(SendBatchKind::Video, false, true),
        );
        assert_eq!(dropped.video_access_units, 0);
        assert!(!awaiting_keyframe.awaiting());
    }

    #[test]
    fn congestion_without_queued_video_holds_nothing() {
        let mut queue = VecDeque::from([SendBatch::packet(Bytes::from_static(b"audio"))]);
        let mut awaiting_keyframe = SendKeyframeGate::default();
        let dropped = shed_video_for_congestion(&mut queue, &mut awaiting_keyframe);
        assert_eq!(dropped.packets, 0);
        assert_eq!(queue.len(), 1);
        assert!(!awaiting_keyframe.awaiting());
    }

    /// CallChannels with idle video plumbing (senders/receivers dropped immediately), for the
    /// audio-only driver tests: the closed-channel guards must keep those arms inert.
    fn test_channels(
        mic: async_channel::Receiver<Vec<i16>>,
        speaker: async_channel::Sender<Vec<i16>>,
        events: async_channel::Sender<CallEvent>,
    ) -> CallChannels {
        let (_vin_tx, vin_rx) = async_channel::unbounded::<Vec<u8>>();
        let (vout_tx, _vout_rx) = async_channel::unbounded::<VideoFrame>();
        let (_vctl_tx, vctl_rx) = video_control_channel();
        let (_encoded_tx, encoded_rx) = async_channel::unbounded::<Bytes>();
        let (encoded_out_tx, _encoded_out_rx) = async_channel::unbounded::<EncodedAudioFrame>();
        CallChannels {
            mic,
            speaker,
            encoded_audio_in: encoded_rx,
            encoded_audio_out: encoded_out_tx,
            events,
            rekey: None,
            video_in: vin_rx,
            timed_video_in: None,
            video_out: vout_tx,
            video_ctl: vctl_rx,
            group_ctl: None,
            media_stats: Arc::new(crate::voip::media_stats::MediaStatsCell::default()),
        }
    }

    fn config() -> CallConfig {
        CallConfig {
            call_id: "CID".into(),
            direction: CallDirection::Incoming,
            self_lid: "111111111111111:0@lid".into(),
            peer_lid: "222222222222222:0@lid".into(),
            call_key: (0u8..32).collect(),
            ssrc: 0x5741_0001,
            audio: crate::voip::AudioConfig::MLOW_PCM,
            relay_token: vec![0xAB; 16],
            auth_token: vec![0xCD; 8],
            relay_ip: "203.0.113.7".into(),
            relay_port: 3478,
            integrity_key: b"relay-key".to_vec(),
            warp_mi_tag_len: 4,
            enable_media: true,
            enable_video: false,
            enable_sframe: false,
        }
    }

    fn group_relay(transaction_id: u32, ip: &str, port: u16) -> GroupCallRelay {
        GroupCallRelay::builder()
            .transaction_id(transaction_id)
            .self_pid(1)
            .uuid("relay".to_string())
            .participant_uuid("participant".to_string())
            .attribute_padding(false)
            .warp_mi_tag_len(4)
            .key(b"relay-key".to_vec())
            .tokens(vec![vec![0x47]])
            .auth_tokens(vec![vec![0x57]])
            .endpoints(vec![GroupCallRelayEndpoint {
                relay_id: 1,
                token_id: 0,
                auth_token_id: 0,
                relay_name: "relay-1".to_string(),
                domain_name: None,
                rtt_ms: None,
                is_fna: false,
                address: Vec::new(),
                ipv4: Some(ip.to_string()),
                port: Some(port),
            }])
            .build()
    }

    fn group_update(transaction_id: u32, ip: &str, port: u16) -> GroupCallUpdate {
        let self_jid = Jid::new("111111111111111", Server::Lid);
        let mut self_device = GroupCallDevice::new(self_jid.clone());
        self_device.pid = Some(1);
        let mut participant = GroupCallParticipant::new(self_jid.to_non_ad(), vec![self_device]);
        participant.state = Some("connected".to_string());
        GroupCallUpdate::builder()
            .call_id("00abcdef0123456789abcdef01234567".to_string())
            .call_creator(self_jid)
            .transaction_id(transaction_id)
            .media("audio".to_string())
            .connected_limit(32)
            .joinable(true)
            .av_upgradable(true)
            .rekey_requested(false)
            .participants(vec![participant])
            .relay(group_relay(transaction_id, ip, port))
            .build()
    }

    fn group_engine() -> CallEngine {
        let update = group_update(7, "203.0.113.7", 3478);
        let mut config = CallConfig::for_group(
            CallDirection::Outgoing,
            &update.call_id,
            "111111111111111@lid",
            "111111111111111@lid",
            update.relay.as_ref().expect("relay"),
        )
        .expect("group config");
        config.audio = crate::voip::AudioConfig::MLOW_PCM;
        let mut engine =
            CallEngine::new(config, Box::new(SequentialTxIds::new())).expect("group engine");
        engine
            .configure_group(GroupEngineConfig {
                call_creator: update.call_creator.clone(),
                self_jid: update.call_creator.clone(),
                initial_update: update,
                direct_peer: None,
            })
            .expect("configure group");
        engine
    }

    #[test]
    fn group_relay_migration_redials_transport_before_reallocation() {
        let rt: Arc<dyn Runtime> = Arc::new(PendingSleepRuntime);
        let replacement = Arc::new(RecordingTransport::default());
        let (replacement_tx, replacement_rx) = async_channel::unbounded();
        replacement_tx
            .try_send(RelayTransportEvent::Disconnected(
                RelayDisconnectReason::Closed,
            ))
            .unwrap();
        let transport = Arc::new(ReconnectTransport {
            sent: Mutex::new(Vec::new()),
            reconnects: Mutex::new(Vec::new()),
            replacement: Mutex::new(Some((
                replacement.clone() as Arc<dyn RelayTransport>,
                replacement_rx,
            ))),
        });
        let (_initial_tx, initial_rx) = async_channel::unbounded();
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded();
        let (ev_tx, _ev_rx) = async_channel::unbounded();
        let (group_tx, group_rx) = async_channel::bounded(1);
        group_tx
            .try_send(GroupControl::Update(Box::new(group_update(
                8,
                "203.0.113.8",
                3481,
            ))))
            .unwrap();
        let mut channels = test_channels(mic_rx, spk_tx, ev_tx);
        channels.group_ctl = Some(group_rx);

        futures::executor::block_on(run_call(
            rt,
            transport.clone() as Arc<dyn RelayTransport>,
            initial_rx,
            channels,
            group_engine(),
        ));

        assert_eq!(
            *transport.reconnects.lock().unwrap(),
            ["203.0.113.8:3481".parse().unwrap()]
        );
        assert!(
            replacement
                .sent
                .lock()
                .unwrap()
                .iter()
                .any(|packet| stun::stun_message_type(packet) == Some(stun::MSG_ALLOCATE_REQUEST)),
            "the replacement transport must carry the fresh allocate"
        );
    }

    #[test]
    fn group_relay_migration_bounds_a_hung_reconnect() {
        let transport = Arc::new(HangingReconnectTransport::default());
        let (_initial_tx, initial_rx) = async_channel::unbounded();
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded();
        let (ev_tx, ev_rx) = async_channel::unbounded();
        let (group_tx, group_rx) = async_channel::bounded(1);
        group_tx
            .try_send(GroupControl::Update(Box::new(group_update(
                8,
                "203.0.113.8",
                3481,
            ))))
            .unwrap();
        let mut channels = test_channels(mic_rx, spk_tx, ev_tx);
        channels.group_ctl = Some(group_rx);

        futures::executor::block_on(run_call(
            Arc::new(ReconnectTimeoutRuntime),
            transport.clone(),
            initial_rx,
            channels,
            group_engine(),
        ));

        assert_eq!(transport.reconnects.load(Ordering::Relaxed), 1);
        assert_eq!(
            ev_rx.try_recv(),
            Ok(CallEvent::RelayReconnectTimedOut),
            "the application must learn why relay migration ended the call"
        );
        assert_eq!(
            transport.disconnects.load(Ordering::Relaxed),
            1,
            "the timed-out driver must tear down the original transport"
        );
    }

    #[test]
    fn group_relay_migration_bounds_retired_transport_disconnect() {
        let transport = HangingDisconnectTransport::default();
        futures::executor::block_on(disconnect_relay_bounded(
            &ReconnectTimeoutRuntime,
            &transport,
        ));
        assert_eq!(
            transport.disconnects.load(Ordering::Relaxed),
            1,
            "the retired transport cleanup must be attempted without parking the driver"
        );
    }

    #[test]
    fn rejected_group_control_does_not_terminate_the_driver() {
        let rt: Arc<dyn Runtime> = Arc::new(PendingSleepRuntime);
        let transport = Arc::new(RecordingTransport::default());
        let (relay_tx, relay_rx) = async_channel::unbounded();
        let binding =
            stun::encode_stun_request(stun::MSG_BINDING_REQUEST, &[9u8; 12], &[], None, false);
        relay_tx
            .try_send(RelayTransportEvent::PacketReceived(Bytes::from(binding)))
            .unwrap();
        relay_tx
            .try_send(RelayTransportEvent::Disconnected(
                RelayDisconnectReason::Closed,
            ))
            .unwrap();
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded();
        let (ev_tx, ev_rx) = async_channel::unbounded();
        let (group_tx, group_rx) = async_channel::bounded(1);
        group_tx
            .try_send(GroupControl::Reaction("x".repeat(1024)))
            .unwrap();
        let mut channels = test_channels(mic_rx, spk_tx, ev_tx);
        channels.group_ctl = Some(group_rx);

        futures::executor::block_on(run_call(
            rt,
            transport.clone() as Arc<dyn RelayTransport>,
            relay_rx,
            channels,
            group_engine(),
        ));

        assert!(
            transport
                .sent
                .lock()
                .unwrap()
                .iter()
                .any(|packet| stun::stun_message_type(packet) == Some(stun::MSG_BINDING_SUCCESS)),
            "the driver must keep processing relay traffic after rejecting a control"
        );
        assert!(
            std::iter::from_fn(|| ev_rx.try_recv().ok()).any(|event| matches!(
                event,
                CallEvent::GroupControlRejected {
                    control: engine::GroupControlKind::Reaction
                }
            ))
        );
    }

    #[test]
    fn epoch_before_group_configuration_does_not_terminate_the_driver() {
        let rt: Arc<dyn Runtime> = Arc::new(PendingSleepRuntime);
        let transport = Arc::new(RecordingTransport::default());
        let (relay_tx, relay_rx) = async_channel::unbounded();
        let binding =
            stun::encode_stun_request(stun::MSG_BINDING_REQUEST, &[8u8; 12], &[], None, false);
        relay_tx
            .try_send(RelayTransportEvent::PacketReceived(Bytes::from(binding)))
            .unwrap();
        relay_tx
            .try_send(RelayTransportEvent::Disconnected(
                RelayDisconnectReason::Closed,
            ))
            .unwrap();
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded();
        let (ev_tx, ev_rx) = async_channel::unbounded();
        let (group_tx, group_rx) = async_channel::bounded(1);
        group_tx
            .try_send(GroupControl::RawEpoch(GroupRawEpoch::new(1, vec![1; 32])))
            .unwrap();
        let mut channels = test_channels(mic_rx, spk_tx, ev_tx);
        channels.group_ctl = Some(group_rx);
        let engine =
            CallEngine::new(config(), Box::new(SequentialTxIds::new())).expect("direct engine");

        futures::executor::block_on(run_call(
            rt,
            transport.clone() as Arc<dyn RelayTransport>,
            relay_rx,
            channels,
            engine,
        ));

        assert!(
            transport
                .sent
                .lock()
                .unwrap()
                .iter()
                .any(|packet| stun::stun_message_type(packet) == Some(stun::MSG_BINDING_SUCCESS)),
            "a racing epoch must not stop subsequent relay processing"
        );
        assert!(
            std::iter::from_fn(|| ev_rx.try_recv().ok()).any(|event| matches!(
                event,
                CallEvent::GroupControlRejected {
                    control: engine::GroupControlKind::Epoch
                }
            )),
            "the pre-roster epoch is rejected explicitly instead of terminating the call"
        );
    }

    #[test]
    fn group_update_pipeline_error_does_not_terminate_the_driver() {
        let rt: Arc<dyn Runtime> = Arc::new(PendingSleepRuntime);
        let transport = Arc::new(RecordingTransport::default());
        let (relay_tx, relay_rx) = async_channel::unbounded();
        let binding =
            stun::encode_stun_request(stun::MSG_BINDING_REQUEST, &[7u8; 12], &[], None, false);
        relay_tx
            .try_send(RelayTransportEvent::PacketReceived(Bytes::from(binding)))
            .unwrap();
        relay_tx
            .try_send(RelayTransportEvent::Disconnected(
                RelayDisconnectReason::Closed,
            ))
            .unwrap();
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded();
        let (ev_tx, ev_rx) = async_channel::unbounded();
        let (group_tx, group_rx) = async_channel::bounded(1);
        let update = group_update(1, "203.0.113.7", 3478);
        group_tx
            .try_send(GroupControl::Update(Box::new(update.clone())))
            .unwrap();
        let mut channels = test_channels(mic_rx, spk_tx, ev_tx);
        channels.group_ctl = Some(group_rx);
        let mut direct_config = config();
        direct_config.enable_media = false;
        let mut engine = CallEngine::new(direct_config, Box::new(SequentialTxIds::new()))
            .expect("control-only engine");
        assert!(matches!(
            engine.apply_group_update(0, &update),
            Err(engine::EngineError::GroupMedia(GroupMediaError::Pipeline))
        ));

        futures::executor::block_on(run_call(
            rt,
            transport.clone() as Arc<dyn RelayTransport>,
            relay_rx,
            channels,
            engine,
        ));

        assert!(
            transport
                .sent
                .lock()
                .unwrap()
                .iter()
                .any(|packet| stun::stun_message_type(packet) == Some(stun::MSG_BINDING_SUCCESS)),
            "a failed roster refresh must not stop subsequent relay processing"
        );
        assert!(
            std::iter::from_fn(|| ev_rx.try_recv().ok()).any(|event| matches!(
                event,
                CallEvent::GroupControlRejected {
                    control: engine::GroupControlKind::Update
                }
            )),
            "the non-fatal engine error must be surfaced as a rejected update"
        );
    }

    #[test]
    fn rejected_group_transition_surfaces_its_paired_epoch() {
        let rt: Arc<dyn Runtime> = Arc::new(PendingSleepRuntime);
        let transport = Arc::new(RecordingTransport::default());
        let (relay_tx, relay_rx) = async_channel::unbounded();
        relay_tx
            .try_send(RelayTransportEvent::Disconnected(
                RelayDisconnectReason::Closed,
            ))
            .unwrap();
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded();
        let (ev_tx, ev_rx) = async_channel::unbounded();
        let (group_tx, group_rx) = async_channel::bounded(1);
        let mut invalid = group_update(2, "203.0.113.7", 3478);
        invalid.call_id = "WRONG-CALL".to_string();
        group_tx
            .try_send(GroupControl::Transition {
                update: Box::new(invalid),
                epoch: GroupRawEpoch::new(2, vec![2; 32]),
            })
            .unwrap();
        let mut channels = test_channels(mic_rx, spk_tx, ev_tx);
        channels.group_ctl = Some(group_rx);

        futures::executor::block_on(run_call(
            rt,
            transport as Arc<dyn RelayTransport>,
            relay_rx,
            channels,
            group_engine(),
        ));

        let rejected = std::iter::from_fn(|| ev_rx.try_recv().ok())
            .filter_map(|event| match event {
                CallEvent::GroupControlRejected { control } => Some(control),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(rejected.contains(&engine::GroupControlKind::Update));
        assert!(rejected.contains(&engine::GroupControlKind::Epoch));
    }

    // The driver wiring: start sends the allocate, an inbound binding request gets a binding-success
    // reply, and a Disconnected event ends the loop. Timer-pending so this is deterministic.
    #[test]
    fn run_call_emits_allocate_and_answers_binding_request() {
        let rt: Arc<dyn Runtime> = Arc::new(PendingSleepRuntime);
        let transport = Arc::new(RecordingTransport::default());
        let (relay_tx, relay_rx) = async_channel::unbounded();
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded();
        let (ev_tx, _ev_rx) = async_channel::unbounded();

        let req =
            stun::encode_stun_request(stun::MSG_BINDING_REQUEST, &[9u8; 12], &[], None, false);
        relay_tx
            .try_send(RelayTransportEvent::PacketReceived(Bytes::from(req)))
            .unwrap();
        relay_tx
            .try_send(RelayTransportEvent::Disconnected(
                RelayDisconnectReason::Closed,
            ))
            .unwrap();

        let eng = CallEngine::new(config(), Box::new(SequentialTxIds::new())).unwrap();
        futures::executor::block_on(run_call(
            rt,
            transport.clone() as Arc<dyn RelayTransport>,
            relay_rx,
            test_channels(mic_rx, spk_tx, ev_tx),
            eng,
        ));

        let sent = transport.sent.lock().unwrap();
        assert!(
            sent.iter()
                .any(|b| stun::stun_message_type(b) == Some(stun::MSG_ALLOCATE_REQUEST)),
            "start must emit the STUN allocate"
        );
        assert!(
            sent.iter()
                .any(|b| stun::stun_message_type(b) == Some(stun::MSG_BINDING_SUCCESS)),
            "a binding request must be answered with a binding success"
        );
    }

    /// Runtime with an instant `sleep` that closes `relay_tx` once the `close_after`-th sleep has
    /// *elapsed*, so a driver loop that survives a closed mic still terminates deterministically -- via
    /// the relay path, never the mic. `sleeps` counts the arms so a test can assert the loop kept
    /// arming the keepalive/playout timer after the mic went away. The close is deferred to the
    /// returned future rather than done in `sleep()` itself: a real runtime's `sleep` has no
    /// construction-time effect, and the driver arms its timer before it parks on the select.
    struct CloseRelayOnSleepRuntime {
        sleeps: Arc<AtomicUsize>,
        relay_tx: async_channel::Sender<RelayTransportEvent>,
        close_after: usize,
    }
    #[async_trait]
    impl Runtime for CloseRelayOnSleepRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: crate::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(&self, _f: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) -> AbortHandle {
            AbortHandle::noop()
        }
        fn sleep(&self, _d: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let close = self.sleeps.fetch_add(1, Ordering::Relaxed) + 1 >= self.close_after;
            let relay_tx = self.relay_tx.clone();
            Box::pin(async move {
                if close {
                    relay_tx.close();
                }
            })
        }
        fn spawn_blocking(
            &self,
            _f: Box<dyn FnOnce() + Send + 'static>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async {})
        }
        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            None
        }
    }

    // Regression: a closed mic must NOT end the call. OS mute can make the mic source (pw-record) EOF,
    // closing the mic channel; if that tore the loop down, the relay would lose its 1s keepalive, drop
    // us after ~4s, and the peer would reconnect -- the mute/unmute reconnect loop. The loop must
    // instead disable the mic and keep arming the keepalive/playout timer. We pre-close the mic, then
    // let the runtime end the call via the relay after a couple of timer arms; had the closed mic
    // ended the call, the loop would break before arming any timer and `sleeps` would stay 0.
    #[test]
    fn closed_mic_does_not_end_the_call() {
        let sleeps = Arc::new(AtomicUsize::new(0));
        let (relay_tx, relay_rx) = async_channel::unbounded();
        let rt: Arc<dyn Runtime> = Arc::new(CloseRelayOnSleepRuntime {
            sleeps: sleeps.clone(),
            relay_tx,
            close_after: 2,
        });
        let transport = Arc::new(RecordingTransport::default());
        let (mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        mic_tx.close(); // mic source gone before the call even starts
        let (spk_tx, _spk_rx) = async_channel::unbounded();
        let (ev_tx, _ev_rx) = async_channel::unbounded();

        let eng = CallEngine::new(config(), Box::new(SequentialTxIds::new())).unwrap();
        futures::executor::block_on(run_call(
            rt,
            transport.clone() as Arc<dyn RelayTransport>,
            relay_rx,
            test_channels(mic_rx, spk_tx, ev_tx),
            eng,
        ));

        assert!(
            sleeps.load(Ordering::Relaxed) >= 1,
            "a closed mic must not end the call: the loop has to keep arming the keepalive timer"
        );
        assert!(
            transport
                .sent
                .lock()
                .unwrap()
                .iter()
                .any(|b| stun::stun_message_type(b) == Some(stun::MSG_ALLOCATE_REQUEST)),
            "the call must still start (emit the allocate) with a dead mic"
        );
    }

    // A continuously-ready relay must not starve the keepalive/playout timers. `select_biased!`
    // always prefers the relay arm, so without the in-line overdue-timer fire a relay flood would
    // defer Timeout forever (no keepalive -> relay drops us -> reconnect). The clock races forward so
    // every deadline is overdue; the relay is pre-filled (the flood) then closed. With the fix, each
    // drained packet fires the overdue timer, so playout frames keep flowing during the flood.
    #[test]
    fn relay_flood_does_not_starve_the_timer() {
        let rt: Arc<dyn Runtime> = Arc::new(PendingSleepRuntime); // the timer arm never resolves itself
        let transport = Arc::new(RecordingTransport::default());
        let (relay_tx, relay_rx) = async_channel::unbounded();
        for _ in 0..40 {
            relay_tx
                .try_send(RelayTransportEvent::PacketReceived(Bytes::from_static(
                    b"\0\0\0\0",
                )))
                .unwrap();
        }
        relay_tx
            .try_send(RelayTransportEvent::Disconnected(
                RelayDisconnectReason::Closed,
            ))
            .unwrap();
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, spk_rx) = async_channel::unbounded();
        let (ev_tx, _ev_rx) = async_channel::unbounded();

        // Each clock read jumps a full second, so the 1s keepalive and 20ms playout are always overdue.
        let clock = Arc::new(AtomicU64::new(0));
        let clk = clock.clone();
        let eng = CallEngine::new(config(), Box::new(SequentialTxIds::new())).unwrap();
        futures::executor::block_on(run_call_with_clock(
            rt,
            transport.clone() as Arc<dyn RelayTransport>,
            relay_rx,
            test_channels(mic_rx, spk_tx, ev_tx),
            eng,
            move || clk.fetch_add(1000, Ordering::Relaxed),
        ));

        let playouts = std::iter::from_fn(|| spk_rx.try_recv().ok()).count();
        assert!(
            playouts > 0,
            "the playout timer must keep firing during a relay flood (not starved); got {playouts}"
        );
    }

    /// Records sends and fails after `fail_after` of them, so a drive terminates deterministically via
    /// the send-failure `break 'drive`. A mic-starvation test needs this: a relay event would be
    /// biased ahead of the mic arm and pre-empt the very backlog under test, so the terminator must
    /// not come from the relay.
    struct FailAfterTransport {
        sent: Mutex<Vec<Bytes>>,
        fail_after: usize,
    }
    #[async_trait]
    impl RelayTransport for FailAfterTransport {
        async fn send(&self, data: Bytes) -> crate::voip::transport::RelayResult<()> {
            let mut s = self.sent.lock().unwrap();
            s.push(data);
            if s.len() > self.fail_after {
                return Err(crate::voip::transport::RelayTransportError::adapter(
                    std::io::Error::other("send failure (test terminator)"),
                ));
            }
            Ok(())
        }
        async fn disconnect(&self) {}
    }

    // The mic side of the same starvation hazard as `relay_flood_does_not_starve_the_timer`:
    // `select_biased!` prefers the mic arm over the timer, so without the in-line overdue-timer fire
    // (mirroring the relay arm) a continuously-ready mic -- a custom producer on an unbounded channel,
    // or a built-up backlog -- would defer the keepalive/playout `Timeout` indefinitely. The relay
    // stays empty+open so the mic arm wins every iteration; the clock races forward so every deadline
    // is overdue; a send-failure terminator ends the drive (a relay event would win the bias). With
    // the fix, each drained mic frame fires the overdue timer, so playout frames keep flowing.
    #[test]
    fn mic_flood_does_not_starve_the_timer() {
        let rt: Arc<dyn Runtime> = Arc::new(PendingSleepRuntime); // the timer arm never resolves itself
        let transport = Arc::new(FailAfterTransport {
            sent: Mutex::new(Vec::new()),
            fail_after: 60,
        });
        // Relay empty but OPEN: `_relay_tx` keeps the channel from closing (a closed/Err relay would
        // win the bias and break immediately), so `recv()` just pends and the mic arm always wins.
        let (_relay_tx, relay_rx) = async_channel::unbounded::<RelayTransportEvent>();
        // A deep backlog of non-silent frames, so the mic arm is continuously ready (never drains
        // before the send-failure terminator fires).
        let (mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let tone: Vec<i16> = (0..960i32).map(|i| (i % 200) as i16 - 99).collect();
        for _ in 0..300 {
            mic_tx.try_send(tone.clone()).unwrap();
        }
        let (spk_tx, spk_rx) = async_channel::unbounded();
        let (ev_tx, _ev_rx) = async_channel::unbounded();

        // Each clock read jumps a full second, so the 1s keepalive and 20ms playout are always overdue.
        let clock = Arc::new(AtomicU64::new(0));
        let clk = clock.clone();
        let eng = CallEngine::new(config(), Box::new(SequentialTxIds::new())).unwrap();
        futures::executor::block_on(run_call_with_clock(
            rt,
            transport.clone() as Arc<dyn RelayTransport>,
            relay_rx,
            test_channels(mic_rx, spk_tx, ev_tx),
            eng,
            move || clk.fetch_add(1000, Ordering::Relaxed),
        ));

        let playouts = std::iter::from_fn(|| spk_rx.try_recv().ok()).count();
        assert!(
            playouts > 0,
            "the playout timer must keep firing during a mic flood (not starved); got {playouts}"
        );
    }

    // A terminal allocate-error must end run_call: the driver breaks after forwarding the terminal
    // event, so the call tears down instead of keepaliving a dead relay forever. The relay event
    // stream is never closed (only the allocate error is pushed); if the engine did not terminate
    // the loop, block_on would deadlock on the pending timer/relay arms.
    #[test]
    fn allocate_error_ends_run_call() {
        let rt: Arc<dyn Runtime> = Arc::new(PendingSleepRuntime);
        let transport = Arc::new(RecordingTransport::default());
        let (relay_tx, relay_rx) = async_channel::unbounded();
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded();
        let (ev_tx, ev_rx) = async_channel::unbounded();

        let mut eng = CallEngine::new(config(), Box::new(SequentialTxIds::new())).unwrap();
        eng.start(0, 0);
        let allocation = match eng.poll_output() {
            Output::Transmit(packet) => packet,
            other => panic!("expected initial allocation, got {other:?}"),
        };
        let transaction_id: [u8; 12] = stun::stun_transaction_id(&allocation)
            .expect("allocation transaction id")
            .try_into()
            .expect("STUN transaction IDs are 12 bytes");

        // Raw Allocate-error STUN packet carrying ERROR-CODE 486 (class 4, number 86).
        let err_attr = [0x00, 0x09, 0x00, 0x04, 0x00, 0x00, 4u8, 86u8];
        let err = stun::encode_stun_request(
            stun::MSG_ALLOCATE_ERROR,
            &transaction_id,
            &err_attr,
            None,
            false,
        );
        relay_tx
            .try_send(RelayTransportEvent::PacketReceived(Bytes::from(err)))
            .unwrap();
        // Note: the relay stream is intentionally NOT closed; the engine termination must end the loop.

        futures::executor::block_on(run_call(
            rt,
            transport.clone() as Arc<dyn RelayTransport>,
            relay_rx,
            test_channels(mic_rx, spk_tx, ev_tx),
            eng,
        ));

        // The terminal event reached the consumer before the loop broke.
        let events: Vec<CallEvent> = std::iter::from_fn(|| ev_rx.try_recv().ok()).collect();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, CallEvent::RelayAllocateFailed(486))),
            "the terminal RelayAllocateFailed must be delivered before teardown"
        );
    }

    /// A runtime with virtual time: `sleep(d)` advances the shared clock by `d` and resolves at once,
    /// so a `block_on` drive steps deterministically through the keepalive/playout deadlines with no
    /// real waiting. Pair with a `now_ms` closure that reads the same clock.
    struct VirtualTimeRuntime {
        clock: Arc<AtomicU64>,
    }
    #[async_trait]
    impl Runtime for VirtualTimeRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: crate::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(&self, _f: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) -> AbortHandle {
            AbortHandle::noop()
        }
        fn sleep(&self, d: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            self.clock
                .fetch_add(d.as_millis() as u64, Ordering::Relaxed);
            Box::pin(async {})
        }
        fn spawn_blocking(
            &self,
            _f: Box<dyn FnOnce() + Send + 'static>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async {})
        }
        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            None
        }
    }

    /// An in-memory relay that closes the media loop end-to-end without a real UDP/DTLS/SCTP socket.
    /// It records what the engine transmits and reacts like a real relay+peer: it accepts the first
    /// STUN allocate (so the engine's media path goes live) and then streams two MLow tone frames
    /// back as a mirrored peer. After `stop_after_allocates` allocates (one keepalive cycle) it pushes
    /// Disconnected to end the call.
    struct FakeRelay {
        events: async_channel::Sender<RelayTransportEvent>,
        sent: Mutex<Vec<Bytes>>,
        peer: Mutex<PeerSim>,
    }
    struct PeerSim {
        pipe: MediaPipeline,
        enc: MlowEncoder,
        allocates: usize,
        stop_after_allocates: usize,
    }
    #[async_trait]
    impl RelayTransport for FakeRelay {
        async fn send(&self, data: Bytes) -> crate::voip::transport::RelayResult<()> {
            self.sent.lock().unwrap().push(data.clone());
            if stun::stun_message_type(&data) != Some(stun::MSG_ALLOCATE_REQUEST) {
                return Ok(());
            }
            let mut peer = self.peer.lock().unwrap();
            peer.allocates += 1;
            if peer.allocates == 1 {
                // The relay accepts the allocate, then the mirrored peer streams two MLow tone frames.
                let transaction_id: [u8; 12] = stun::stun_transaction_id(&data)
                    .expect("allocate transaction id")
                    .try_into()
                    .expect("STUN transaction IDs are 12 bytes");
                let ok = stun::encode_stun_request(
                    stun::MSG_ALLOCATE_SUCCESS,
                    &transaction_id,
                    &[],
                    None,
                    false,
                );
                let _ = self
                    .events
                    .try_send(RelayTransportEvent::PacketReceived(Bytes::from(ok)));
                for n in 0..2u32 {
                    let tone: Vec<f32> = (0..960usize)
                        .map(|i| 0.3 * ((i as f32 + (n * 960) as f32) * 0.07).sin())
                        .collect();
                    let frame = peer.enc.encode(&tone).expect("mlow encode");
                    let pkt = peer.pipe.protect_audio(&frame);
                    let _ = self
                        .events
                        .try_send(RelayTransportEvent::PacketReceived(Bytes::from(pkt)));
                }
            } else if peer.allocates >= peer.stop_after_allocates {
                let _ = self.events.try_send(RelayTransportEvent::Disconnected(
                    RelayDisconnectReason::Closed,
                ));
            }
            Ok(())
        }
        async fn disconnect(&self) {}
    }

    // End-to-end over the in-memory FakeRelay: allocate handshake -> RelayAllocated, mic tone ->
    // outbound RTP, peer RTP -> audible playout, a keepalive over (virtual) time, then teardown. This
    // drives the real run_call + engine + RelayTransport seam; only the webrtc-rs socket is mocked,
    // closing the "media path not exercised end-to-end" gap.
    #[test]
    fn full_media_path_over_fake_relay() {
        let clock = Arc::new(AtomicU64::new(0));
        let rt: Arc<dyn Runtime> = Arc::new(VirtualTimeRuntime {
            clock: clock.clone(),
        });

        let (relay_tx, relay_rx) = async_channel::unbounded();
        let cfg = config();
        // Mirror: the peer's self LID is our peer LID, so its protect keys match the engine's unprotect.
        let peer_pipe = MediaPipeline::new(&MediaPipelineParams {
            call_key: &cfg.call_key,
            self_lid: &cfg.peer_lid,
            peer_lid: &cfg.self_lid,
            ssrc: cfg.ssrc,
            samples_per_packet: cfg.audio.format.rtp_timestamp_step,
            warp_mi_tag_len: cfg.warp_mi_tag_len,
        })
        .unwrap();
        let relay = Arc::new(FakeRelay {
            events: relay_tx,
            sent: Mutex::new(Vec::new()),
            peer: Mutex::new(PeerSim {
                pipe: peer_pipe,
                enc: MlowEncoder::new(),
                allocates: 0,
                stop_after_allocates: 2,
            }),
        });

        let (mic_tx, mic_rx) = async_channel::unbounded();
        let tone: Vec<i16> = (0..cfg.audio.format.samples_per_frame as usize)
            .map(|i| (8000.0 * (i as f32 * 0.1).sin()) as i16)
            .collect();
        mic_tx.try_send(tone).unwrap();
        let (spk_tx, spk_rx) = async_channel::unbounded();
        let (ev_tx, ev_rx) = async_channel::unbounded();

        let eng = CallEngine::new(cfg, Box::new(SequentialTxIds::new())).unwrap();
        let clk = clock.clone();
        futures::executor::block_on(run_call_with_clock(
            rt,
            relay.clone() as Arc<dyn RelayTransport>,
            relay_rx,
            test_channels(mic_rx, spk_tx, ev_tx),
            eng,
            move || clk.load(Ordering::Relaxed),
        ));
        // mic_tx stays alive until here so the mic channel never closes during the drive.
        drop(mic_tx);

        // 1. The allocate handshake surfaced RelayAllocated to the shell.
        let events: Vec<CallEvent> = std::iter::from_fn(|| ev_rx.try_recv().ok()).collect();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, CallEvent::RelayAllocated)),
            "the allocate handshake must surface RelayAllocated"
        );

        // 2. Outbound: an initial allocate, the mic tone's RTP, and a keepalive re-allocate.
        let sent = relay.sent.lock().unwrap();
        let allocates = sent
            .iter()
            .filter(|b| stun::stun_message_type(b) == Some(stun::MSG_ALLOCATE_REQUEST))
            .count();
        assert!(
            allocates >= 2,
            "initial allocate + at least one keepalive re-allocate; got {allocates}"
        );
        let rtp = sent
            .iter()
            .filter(|b| matches!(classify_relay_packet(b), RelayPacketKind::Rtp))
            .count();
        assert!(
            rtp >= 1,
            "the mic tone must produce at least one outbound RTP packet"
        );

        // 3. Inbound: the peer's RTP decoded to non-silent playout at the speaker.
        let peak = std::iter::from_fn(|| spk_rx.try_recv().ok())
            .flatten()
            .map(|s| s.abs())
            .max()
            .unwrap_or(0);
        assert!(
            peak > 0,
            "peer RTP must decode to audible playout end-to-end"
        );
    }

    /// Runtime for the decoupling test: each `sleep` advances a shared virtual clock (so the playout
    /// timer actually fires) and, once the clock passes `close_at_ms`, closes the relay channel to end
    /// the call deterministically -- independent of `transport.send()`, which is wedged in the test.
    struct DrivingRuntime {
        clock: Arc<AtomicU64>,
        relay_tx: async_channel::Sender<RelayTransportEvent>,
        close_at_ms: u64,
    }
    #[async_trait]
    impl Runtime for DrivingRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: crate::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(&self, _f: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) -> AbortHandle {
            AbortHandle::noop()
        }
        fn sleep(&self, d: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let now = self
                .clock
                .fetch_add(d.as_millis() as u64, Ordering::Relaxed)
                + d.as_millis() as u64;
            if now >= self.close_at_ms {
                self.relay_tx.close();
            }
            Box::pin(async {})
        }
        fn spawn_blocking(
            &self,
            _f: Box<dyn FnOnce() + Send + 'static>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async {})
        }
        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            None
        }
    }

    // Regression: a wedged relay write must NOT freeze the receive/playout path. This reproduces the
    // root cause of the whatsapp-rust<->whatsapp-rust glitching: with the old inline
    // `transport.send().await`, the first send (the STUN allocate) blocked the whole loop, so inbound
    // packets never decoded and the speaker starved (silent/choppy audio). Now the send is decoupled,
    // so injected peer RTP still decodes to audible playout while the send is stuck forever.
    #[test]
    fn wedged_send_does_not_freeze_inbound_playout() {
        struct WedgedSend;
        #[async_trait]
        impl RelayTransport for WedgedSend {
            async fn send(&self, _data: Bytes) -> crate::voip::transport::RelayResult<()> {
                // A congested SCTP / dead link: this write never completes.
                futures::future::pending().await
            }
            async fn disconnect(&self) {}
        }

        let cfg = config();
        // Mirror the peer's pipeline (its self LID is our peer LID) so the RTP it "sends" decrypts and
        // decodes on our side.
        let mut peer_pipe = MediaPipeline::new(&MediaPipelineParams {
            call_key: &cfg.call_key,
            self_lid: &cfg.peer_lid,
            peer_lid: &cfg.self_lid,
            ssrc: cfg.ssrc,
            samples_per_packet: cfg.audio.format.rtp_timestamp_step,
            warp_mi_tag_len: cfg.warp_mi_tag_len,
        })
        .unwrap();
        let mut enc = MlowEncoder::new();

        let (relay_tx, relay_rx) = async_channel::unbounded();
        // Several non-silent peer frames (enough to clear the playout prebuffer), fed directly so the
        // inbound path does NOT depend on our send reaching the relay.
        for n in 0..6u32 {
            let tone: Vec<f32> = (0..960usize)
                .map(|i| 0.3 * ((i as f32 + (n * 960) as f32) * 0.05).sin())
                .collect();
            let frame = enc.encode(&tone).expect("mlow encode");
            let pkt = peer_pipe.protect_audio(&frame);
            relay_tx
                .try_send(RelayTransportEvent::PacketReceived(Bytes::from(pkt)))
                .unwrap();
        }

        let clock = Arc::new(AtomicU64::new(0));
        let rt: Arc<dyn Runtime> = Arc::new(DrivingRuntime {
            clock: clock.clone(),
            relay_tx: relay_tx.clone(),
            // ~25 playout ticks: long enough to drain the injected frames before the relay closes.
            close_at_ms: 500,
        });
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, spk_rx) = async_channel::unbounded();
        let (ev_tx, _ev_rx) = async_channel::unbounded();

        let clk = clock.clone();
        let eng = CallEngine::new(cfg, Box::new(SequentialTxIds::new())).unwrap();
        // Run on a worker thread with a wall-clock bound: the OLD inline-send loop DEADLOCKS here (the
        // wedged allocate send freezes the loop forever), so without a bound a regression would hang the
        // whole test binary instead of failing. The fixed loop terminates in microseconds.
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            futures::executor::block_on(run_call_with_clock(
                rt,
                Arc::new(WedgedSend) as Arc<dyn RelayTransport>,
                relay_rx,
                test_channels(mic_rx, spk_tx, ev_tx),
                eng,
                move || clk.load(Ordering::Relaxed),
            ));
            // Despite `send()` being wedged forever, the injected peer RTP must have decoded to audible
            // playout; report its peak amplitude back to the test.
            let peak = std::iter::from_fn(|| spk_rx.try_recv().ok())
                .flatten()
                .map(|s| s.abs())
                .max()
                .unwrap_or(0);
            let _ = done_tx.send(peak);
        });

        let peak = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("run_call must terminate: a wedged transport.send() must not freeze the loop");
        assert!(
            peak > 0,
            "inbound audio must play out while transport.send() is wedged (send/receive decoupled)"
        );
    }

    // Video through the real drive loop: Enable + orientation via video_ctl (biased ahead of the
    // media arms), mirrored peer video packets via the relay (reassemble to video_out with the
    // orientation stamped), one of our own AUs via video_in (fans out to PT-97 FU-A transmits).
    // Poll through allocation with both input queues backlogged, then supply fresh video.
    #[test]
    fn drive_loop_routes_video_both_ways() {
        use crate::voip::rtp::{RTP_PAYLOAD_TYPE_H264, VIDEO_TS_STRIDE_15FPS, parse_rtp_header};
        use crate::voip::session::{VideoPipeline, VideoPipelineParams};
        use crate::voip::ssrc;

        let (relay_tx, relay_rx) = async_channel::unbounded();
        let clock = Arc::new(AtomicU64::new(0));
        let rt: Arc<dyn Runtime> = Arc::new(PendingSleepRuntime);
        let transport = Arc::new(RecordingTransport {
            allocate_answers: Some(relay_tx.clone()),
            ..RecordingTransport::default()
        });
        let cfg = config();

        // Mirrored peer video pipe (its self LID = our peer LID).
        let mut peer_video = VideoPipeline::new(&VideoPipelineParams {
            call_key: &cfg.call_key,
            self_lid: &cfg.peer_lid,
            peer_lid: &cfg.self_lid,
            ssrc: ssrc::derive_video_participant_ssrc(
                &cfg.call_id,
                &ssrc::format_e2e_srtp_participant_id(&cfg.peer_lid),
            ),
            ts_stride: VIDEO_TS_STRIDE_15FPS,
            warp_mi_tag_len: cfg.warp_mi_tag_len,
        })
        .unwrap();
        let make_au = |len: usize| -> Vec<u8> {
            let mut au = vec![0, 0, 0, 1, 0x65];
            au.extend((0..len).map(|i| (i % 251) as u8));
            au
        };
        let peer_au = make_au(2000);
        for p in peer_video.protect_video(&peer_au) {
            relay_tx
                .try_send(RelayTransportEvent::PacketReceived(Bytes::from(p)))
                .unwrap();
        }

        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded();
        let (ev_tx, _ev_rx) = async_channel::unbounded();
        let (vin_tx, vin_rx) = async_channel::unbounded::<Vec<u8>>();
        let (timed_tx, timed_rx) = async_channel::unbounded::<VideoInput>();
        let (vout_tx, vout_rx) = async_channel::unbounded::<VideoFrame>();
        let (vctl_tx, vctl_rx) = video_control_channel();

        // Control drains first (bias), so cadence, Enable, and orientation land before any AU.
        assert!(vctl_tx.send(VideoControl::DisableKeepLegacy));
        assert!(vctl_tx.send(VideoControl::SetInputGeneration(7)));
        assert!(vctl_tx.send(VideoControl::SetTimestampStride(4500)));
        assert!(vctl_tx.send(VideoControl::Enable));
        assert!(vctl_tx.send(VideoControl::SetOrientation(1)));
        let our_au = make_au(3000);
        vin_tx.try_send(our_au.clone()).unwrap();
        vin_tx.try_send(our_au.clone()).unwrap();
        timed_tx
            .try_send(VideoInput {
                data: our_au.clone(),
                timestamp: 9000,
                generation: 7,
                orientation: 0,
                captured_at: None,
            })
            .unwrap();
        timed_tx
            .try_send(VideoInput {
                data: our_au.clone(),
                timestamp: 18000,
                generation: 7,
                orientation: 0,
                captured_at: None,
            })
            .unwrap();
        for _ in 0..64 {
            timed_tx
                .try_send(VideoInput {
                    data: our_au.clone(),
                    timestamp: 9000,
                    generation: 6,
                    orientation: 0,
                    captured_at: None,
                })
                .unwrap();
        }

        let eng = CallEngine::new(cfg, Box::new(SequentialTxIds::new())).unwrap();
        let drive = run_call_with_clock(
            rt,
            transport.clone() as Arc<dyn RelayTransport>,
            relay_rx,
            CallChannels {
                mic: mic_rx,
                speaker: spk_tx,
                encoded_audio_in: async_channel::unbounded::<Bytes>().1,
                encoded_audio_out: async_channel::unbounded::<EncodedAudioFrame>().0,
                events: ev_tx,
                rekey: None,
                video_in: vin_rx,
                timed_video_in: Some(timed_rx),
                video_out: vout_tx,
                video_ctl: vctl_rx,
                group_ctl: None,
                media_stats: Arc::new(crate::voip::media_stats::MediaStatsCell::default()),
            },
            eng,
            move || clock.load(Ordering::Relaxed),
        );
        futures::pin_mut!(drive);
        assert!(drive.as_mut().now_or_never().is_none());
        assert!(
            transport.sent.lock().unwrap().iter().all(|packet| {
                parse_rtp_header(packet).is_none_or(|h| h.payload_type != RTP_PAYLOAD_TYPE_H264)
            }),
            "both pre-allocation input queues must be retired before publishing readiness"
        );

        vin_tx.try_send(our_au.clone()).unwrap();
        vin_tx.try_send(our_au.clone()).unwrap();
        for (timestamp, orientation) in [(9000, 3), (18000, 1)] {
            timed_tx
                .try_send(VideoInput {
                    data: our_au.clone(),
                    timestamp,
                    generation: 7,
                    orientation,
                    captured_at: None,
                })
                .unwrap();
        }
        assert!(drive.as_mut().now_or_never().is_none());
        relay_tx.close();
        futures::executor::block_on(drive);

        // RTP frame metadata takes precedence over the signaling fallback.
        let frames: Vec<VideoFrame> = std::iter::from_fn(|| vout_rx.try_recv().ok()).collect();
        assert_eq!(frames.len(), 1, "peer AU must reach video_out exactly once");
        assert_eq!(frames[0].data, peer_au);
        assert!(frames[0].keyframe);
        assert_eq!(
            frames[0].orientation, 0,
            "the upright frame must not inherit the device orientation"
        );

        // Outbound: the two legacy AUs retain fixed-stride timestamps, while the two current timed AUs
        // preserve their capture gap. The stale generation is ignored even though it was queued before
        // the driver processed the replacement controls.
        let sent = transport.sent.lock().unwrap();
        let video_headers = sent
            .iter()
            .filter_map(|packet| {
                parse_rtp_header(packet).filter(|h| h.payload_type == RTP_PAYLOAD_TYPE_H264)
            })
            .collect::<Vec<_>>();
        assert_eq!(video_headers.len(), 16);
        for header in &video_headers {
            let rotation = match header.timestamp {
                9000 => 3,
                18000 => 1,
                _ => 0, // The legacy source sends upright frames.
            };
            assert_eq!(
                header.video_extension.as_ref().unwrap().media_frame_info,
                VIDEO_MEDIA_FRAME_INFO_IDR | rotation
            );
        }
        let mut marker_timestamps = video_headers
            .iter()
            .filter(|header| header.marker)
            .map(|header| header.timestamp)
            .collect::<Vec<_>>();
        marker_timestamps.sort_unstable();
        assert_eq!(marker_timestamps, [0, 4500, 9000, 18000]);
    }

    #[test]
    fn a_video_disable_retires_carried_fec_without_reusing_its_stream() {
        let mut cfg = config();
        cfg.enable_video = true;
        let mut eng = CallEngine::new(cfg, Box::new(SequentialTxIds::new())).unwrap();
        eng.start(0, 0);
        let allocation = loop {
            if let Output::Transmit(packet) = eng.poll_output() {
                break packet;
            }
        };
        let tx: [u8; 12] = stun::stun_transaction_id(&allocation)
            .unwrap()
            .try_into()
            .unwrap();
        eng.handle_input(
            0,
            Input::RelayPacket(&stun::encode_stun_request(
                stun::MSG_ALLOCATE_SUCCESS,
                &tx,
                &[],
                None,
                false,
            )),
        );
        eng.set_video_fec(crate::voip_control::VideoFecConfig {
            clean_group: 2,
            clean_interleave: 1,
            ..crate::voip_control::VideoFecConfig::default()
        });
        let (relay_tx, relay_rx) = async_channel::unbounded();
        let (_mic_tx, mic_rx) = async_channel::unbounded();
        let (spk_tx, _spk_rx) = async_channel::unbounded();
        let (ev_tx, _ev_rx) = async_channel::unbounded();
        let mut channels = test_channels(mic_rx, spk_tx, ev_tx);
        let (video_tx, video_rx) = async_channel::unbounded();
        let (control_tx, control_rx) = video_control_channel();
        channels.video_in = video_rx;
        channels.video_ctl = control_rx;
        let transport = Arc::new(RecordingTransport::default());
        let drive = run_call_with_clock(
            Arc::new(PendingSleepRuntime),
            transport.clone(),
            relay_rx,
            channels,
            eng,
            || 0,
        );
        futures::pin_mut!(drive);
        let au = vec![0, 0, 0, 1, 0x65, 1, 2, 3];
        for _ in 0..3 {
            video_tx.try_send(au.clone()).unwrap();
            assert!(drive.as_mut().now_or_never().is_none());
        }
        assert!(control_tx.send(VideoControl::Disable));
        assert!(control_tx.send(VideoControl::Enable));
        assert!(drive.as_mut().now_or_never().is_none());
        video_tx.try_send(au.clone()).unwrap();
        assert!(drive.as_mut().now_or_never().is_none());
        let repairs = || {
            transport
                .sent
                .lock()
                .unwrap()
                .iter()
                .filter_map(|packet| {
                    parse_rtp_header(packet)
                        .filter(|header| header.payload_type == RTP_PAYLOAD_TYPE_VIDEO_FEC)
                })
                .collect::<Vec<_>>()
        };
        assert!(
            repairs().len() == 1,
            "the retired frame cannot complete the new group"
        );
        video_tx.try_send(au).unwrap();
        assert!(drive.as_mut().now_or_never().is_none());
        assert_eq!(repairs().len(), 2);
        assert_eq!(repairs()[1].sequence_number, 2);
        relay_tx.close();
        futures::executor::block_on(drive);
    }

    #[test]
    fn discarding_a_protected_frame_retires_repairs_in_surviving_batches() {
        let mut packet = vec![0x80, 0x80 | RTP_PAYLOAD_TYPE_H264];
        packet.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0, 0, 1]);
        packet.push(0x65);
        let video = vec![Bytes::from(packet)];
        let mut repair = video[0].to_vec();
        repair[1] = (repair[1] & 0x80) | RTP_PAYLOAD_TYPE_VIDEO_FEC;
        let repair = Bytes::from(repair);
        let mut batch = SendBatch::video(video.clone());
        batch.packets.push_back(repair.clone());
        batch.bytes += repair.len();
        let mut queue = VecDeque::from([batch]);
        let mut pending = vec![repair];
        assert_eq!(discard_queued_fec(&mut queue, &mut pending), 2);
        assert!(pending.is_empty());
        assert_eq!(queue[0].packets, VecDeque::from(video));
        assert_eq!(
            queue[0].bytes,
            queue[0].packets.iter().map(Bytes::len).sum::<usize>()
        );
    }

    fn retiring_a_started_fec_tail_keeps_video_moving(overflow: bool) {
        use crate::voip::rtp::{VideoRtpStream, encode_rtp_header};

        let mut stream = VideoRtpStream::new(0x1122_3344, 4500).unwrap();
        let first = Bytes::from(encode_rtp_header(
            &stream.next_video_packet(true, VIDEO_MEDIA_FRAME_INFO_IDR),
        ));
        let mut repair = first.to_vec();
        repair[1] = (repair[1] & 0x80) | RTP_PAYLOAD_TYPE_VIDEO_FEC;
        let mut queue = VecDeque::new();
        let mut pending = Vec::new();
        let mut gate = SendKeyframeGate::default();
        queue_transmit(&mut queue, &mut pending, &mut gate, first.clone());
        queue_transmit(&mut queue, &mut pending, &mut gate, Bytes::from(repair));
        assert_eq!(pop_next_packet(&mut queue, true).unwrap().0, first);
        assert!(queue[0].started);
        assert_eq!(queue[0].packets.len(), 1);

        let delta =
            overflow.then(|| Bytes::from(encode_rtp_header(&stream.next_video_packet(true, 0))));
        let fresh = Bytes::from(encode_rtp_header(
            &stream.next_video_packet(true, VIDEO_MEDIA_FRAME_INFO_IDR),
        ));
        let mut controls = 0;
        if let Some(delta) = delta {
            queue_transmit(&mut queue, &mut pending, &mut gate, delta);
            queue_transmit(&mut queue, &mut pending, &mut gate, fresh.clone());
            let mut dropped = 0;
            controls = SEND_QUEUE_BATCH_CAP - 2;
            for _ in 0..controls {
                dropped += enqueue_batch(
                    &mut queue,
                    &mut gate,
                    SendBatch::packet(Bytes::from_static(&[0, 1])),
                )
                .video_access_units;
            }
            assert_eq!(dropped, 1, "overflow must shed the unstarted delta");
        } else {
            assert_eq!(purge_unstarted_video(&mut queue, &mut gate).packets, 0);
        }
        assert_eq!(discard_queued_fec(&mut queue, &mut pending), 1);
        if !overflow {
            queue_transmit(&mut queue, &mut pending, &mut gate, fresh.clone());
        }
        let mut sent_video = Vec::new();
        let mut sent_controls = 0;
        while let Some((packet, kind)) = pop_next_packet(&mut queue, true) {
            if kind == SendBatchKind::Video {
                sent_video.push(packet);
            } else {
                sent_controls += 1;
            }
        }
        assert_eq!(
            sent_video,
            vec![fresh],
            "a retired repair must not block later video"
        );
        assert_eq!(sent_controls, controls);
        assert!(
            queue.is_empty(),
            "an empty batch must not keep the pacer armed"
        );
    }

    #[test]
    fn disabling_after_the_last_video_packet_does_not_block_resumed_video() {
        retiring_a_started_fec_tail_keeps_video_moving(false);
    }

    #[test]
    fn overflow_after_the_last_video_packet_does_not_block_the_next_keyframe() {
        retiring_a_started_fec_tail_keeps_video_moving(true);
    }

    #[test]
    fn fec_stats_count_only_successful_transport_writes() {
        for fail_after in [0, 10, usize::MAX] {
            let (relay_tx, relay_rx) = async_channel::unbounded();
            let clock = Arc::new(AtomicU64::new(0));
            let transport = Arc::new(FailAfterTransport {
                sent: Mutex::new(Vec::new()),
                fail_after,
            });
            let mut cfg = config();
            cfg.enable_video = true;
            let mut eng = CallEngine::new(cfg, Box::new(SequentialTxIds::new())).unwrap();
            eng.start(0, 0);
            let allocation = loop {
                if let Output::Transmit(packet) = eng.poll_output() {
                    break packet;
                }
            };
            let tx: [u8; 12] = stun::stun_transaction_id(&allocation)
                .unwrap()
                .try_into()
                .unwrap();
            let success =
                stun::encode_stun_request(stun::MSG_ALLOCATE_SUCCESS, &tx, &[], None, false);
            eng.handle_input(0, Input::RelayPacket(&success));
            let mut au = vec![0, 0, 0, 1, 0x65];
            au.extend(vec![1; 20_000]);
            eng.handle_input(1, Input::VideoFrame(&au));
            let (_mic_tx, mic_rx) = async_channel::unbounded();
            let (spk_tx, _spk_rx) = async_channel::unbounded();
            let (ev_tx, _ev_rx) = async_channel::unbounded();
            let channels = test_channels(mic_rx, spk_tx, ev_tx);
            let stats = channels.media_stats.clone();
            let rt = Arc::new(ScheduleRuntime {
                clock: clock.clone(),
                arms: Arc::new(Mutex::new(Vec::new())),
                relay_tx,
                horizon_ms: 5_000,
            });
            futures::executor::block_on(run_call_with_clock(
                rt,
                transport.clone(),
                relay_rx,
                channels,
                eng,
                move || clock.load(Ordering::Relaxed),
            ));
            let sent = transport.sent.lock().unwrap();
            let fec: Vec<_> = sent
                .iter()
                .take(fail_after)
                .filter(|packet| {
                    parse_rtp_header(packet)
                        .is_some_and(|header| header.payload_type == RTP_PAYLOAD_TYPE_VIDEO_FEC)
                })
                .collect();
            assert_eq!(stats.snapshot().video_fec_sent as usize, fec.len());
            assert_eq!(
                stats.snapshot().video_fec_bytes_sent,
                fec.iter().map(|packet| packet.len() as u64).sum::<u64>()
            );
        }
    }

    // A captured keyframe is paced out over hundreds of milliseconds, and each packet carries the
    // time from capture to its own departure, not to when the frame was packetized; the packets
    // still authenticate after the restamp. A frame without a capture time keeps a zero offset.
    #[test]
    fn paced_video_carries_capture_to_departure_offset() {
        use crate::voip::rtp::{RTP_PAYLOAD_TYPE_H264, VIDEO_TS_STRIDE_15FPS, parse_rtp_header};
        use crate::voip::session::{VideoPipeline, VideoPipelineParams};
        use crate::voip::ssrc;

        let (relay_tx, relay_rx) = async_channel::unbounded();
        let rt = Arc::new(ManualDeadlineRuntime::default());
        let clock = rt.clock.clone();
        let transport = Arc::new(RecordingTransport {
            allocate_answers: Some(relay_tx.clone()),
            ..RecordingTransport::default()
        });
        let cfg = config();
        let nack_keys =
            crate::voip::e2e_srtp::derive_srtcp_keys(&cfg.call_key, &cfg.peer_lid).unwrap();

        // Receives what we send: its peer is us.
        let mut receiver = VideoPipeline::new(&VideoPipelineParams {
            call_key: &cfg.call_key,
            self_lid: &cfg.peer_lid,
            peer_lid: &cfg.self_lid,
            ssrc: ssrc::derive_video_participant_ssrc(
                &cfg.call_id,
                &ssrc::format_e2e_srtp_participant_id(&cfg.peer_lid),
            ),
            ts_stride: VIDEO_TS_STRIDE_15FPS,
            warp_mi_tag_len: cfg.warp_mi_tag_len,
        })
        .unwrap();
        let make_au = |len: usize| -> Vec<u8> {
            let mut au = vec![0, 0, 0, 1, 0x65];
            au.extend((0..len).map(|i| (i % 251) as u8));
            au
        };

        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded();
        let (ev_tx, _ev_rx) = async_channel::unbounded();
        let (_vin_tx, vin_rx) = async_channel::unbounded::<Vec<u8>>();
        let (timed_tx, timed_rx) = async_channel::unbounded::<VideoInput>();
        let (vout_tx, _vout_rx) = async_channel::unbounded::<VideoFrame>();
        let (vctl_tx, vctl_rx) = video_control_channel();
        assert!(vctl_tx.send(VideoControl::DisableKeepLegacy));
        assert!(vctl_tx.send(VideoControl::SetInputGeneration(1)));
        assert!(vctl_tx.send(VideoControl::Enable));
        let mut eng = CallEngine::new(cfg, Box::new(SequentialTxIds::new())).unwrap();
        // Departure stamps apply only to video outside FEC, whose repair packets cover the
        // headers as built.
        eng.set_video_fec(crate::voip_control::VideoFecConfig::disabled());
        let mut drive = Box::pin(run_call_with_clock(
            rt.clone(),
            transport.clone() as Arc<dyn RelayTransport>,
            relay_rx,
            CallChannels {
                mic: mic_rx,
                speaker: spk_tx,
                encoded_audio_in: async_channel::unbounded::<Bytes>().1,
                encoded_audio_out: async_channel::unbounded::<EncodedAudioFrame>().0,
                events: ev_tx,
                rekey: None,
                video_in: vin_rx,
                timed_video_in: Some(timed_rx),
                video_out: vout_tx,
                video_ctl: vctl_rx,
                group_ctl: None,
                media_stats: Arc::new(crate::voip::media_stats::MediaStatsCell::default()),
            },
            eng,
            move || clock.load(Ordering::Relaxed),
        ));
        let mut context = std::task::Context::from_waker(futures::task::noop_waker_ref());
        // Video queued before the relay allocates is dropped, so it goes in once the call is up.
        assert!(drive.as_mut().poll(&mut context).is_pending());
        // 300 KB at the pacer's floor of 4 Mbit/s, past its 40 ms burst: over half a second from
        // first packet to last.
        timed_tx
            .try_send(VideoInput {
                data: make_au(300_000),
                timestamp: 9000,
                generation: 1,
                orientation: 0,
                captured_at: Some(Instant::now()),
            })
            .unwrap();
        timed_tx
            .try_send(VideoInput {
                data: make_au(3000),
                timestamp: 18000,
                generation: 1,
                orientation: 0,
                captured_at: None,
            })
            .unwrap();
        let video_sent = || {
            transport
                .sent
                .lock()
                .unwrap()
                .iter()
                .filter(|p| {
                    parse_rtp_header(p)
                        .is_some_and(|h| h.payload_type == RTP_PAYLOAD_TYPE_H264 && h.marker)
                })
                .count()
        };
        for _ in 0..10_000 {
            assert!(drive.as_mut().poll(&mut context).is_pending());
            if video_sent() == 2 {
                break;
            }
            let at = *rt
                .deadlines
                .lock()
                .unwrap()
                .values()
                .min()
                .expect("driver armed a deadline");
            rt.clock.store(at, Ordering::Relaxed);
        }
        let original = transport
            .sent
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|packet| {
                parse_rtp_header(packet)
                    .is_some_and(|h| h.payload_type == RTP_PAYLOAD_TYPE_H264 && h.timestamp == 9000)
            })
            .unwrap()
            .clone();
        let header = parse_rtp_header(&original).unwrap();
        assert!(header.video_extension.unwrap().short_offset >= 300);
        let peer_ssrc = 0x1234_5678u32;
        let mut nack = vec![0x91, crate::voip::rtcp::RTCP_PT_RTPFB, 0, 3];
        nack.extend_from_slice(&peer_ssrc.to_be_bytes());
        nack.extend_from_slice(&header.ssrc.to_be_bytes());
        nack.extend_from_slice(&header.sequence_number.to_be_bytes());
        nack.extend_from_slice(&[0, 0]);
        relay_tx
            .try_send(RelayTransportEvent::PacketReceived(Bytes::from(
                crate::voip::e2e_srtp::protect_srtcp(&nack_keys, peer_ssrc, 1, &nack),
            )))
            .unwrap();
        let copies = || {
            transport
                .sent
                .lock()
                .unwrap()
                .iter()
                .filter(|p| {
                    parse_rtp_header(p).is_some_and(|h| {
                        h.ssrc == header.ssrc && h.sequence_number == header.sequence_number
                    })
                })
                .cloned()
                .collect::<Vec<_>>()
        };
        for _ in 0..100 {
            assert!(drive.as_mut().poll(&mut context).is_pending());
            if copies().len() == 2 {
                break;
            }
            let at = *rt
                .deadlines
                .lock()
                .unwrap()
                .values()
                .min()
                .expect("driver armed a deadline");
            rt.clock.store(at, Ordering::Relaxed);
        }
        let retransmissions = copies();
        assert_eq!(
            retransmissions.len(),
            2,
            "NACK retransmits the paced packet"
        );
        assert_eq!(
            retransmissions[1], original,
            "retransmission preserves the actual departure bytes"
        );
        drop(drive);

        let sent = transport.sent.lock().unwrap();
        let offsets_at = |timestamp: u32| {
            sent.iter()
                .filter_map(|packet| parse_rtp_header(packet))
                .filter(|h| h.payload_type == RTP_PAYLOAD_TYPE_H264 && h.timestamp == timestamp)
                .map(|h| h.video_extension.unwrap().short_offset)
                .collect::<Vec<_>>()
        };
        let captured = offsets_at(9000);
        assert!(captured.len() > 40, "the keyframe spans many packets");
        assert!(
            captured.windows(2).all(|pair| pair[0] <= pair[1]),
            "offsets only grow as the frame leaves: {captured:?}"
        );
        let (first, last) = (captured[0], captured[captured.len() - 1]);
        assert!(first < 50, "the first packet leaves at once: {first}");
        assert!(
            last - first >= 300,
            "the pacer's hold is part of the offset: {first}..{last}"
        );
        let uncaptured = offsets_at(18000);
        assert!(!uncaptured.is_empty());
        assert!(uncaptured.iter().all(|&offset| offset == 0));

        let mut seen = std::collections::BTreeSet::new();
        for packet in sent.iter().filter(|packet| {
            parse_rtp_header(packet).is_some_and(|h| {
                h.payload_type == RTP_PAYLOAD_TYPE_H264 && seen.insert((h.ssrc, h.sequence_number))
            })
        }) {
            assert!(
                receiver.unprotect_without_picture(packet).is_ok(),
                "a restamped packet must still authenticate"
            );
        }
    }

    // A relay stall backs the queue up past cap: the overflow policy must shed media, never the STUN
    // control (keepalive / consent Binding Success) sharing the queue, or relay consent fails.
    #[test]
    fn overflow_sheds_media_and_spares_control() {
        // version 2 + extension bit -> 0x90, classified as Rtp media.
        let media = |seq: u8| Bytes::from(vec![0x90, seq]);
        // Top two bits zero -> STUN control.
        let control = || Bytes::from(vec![0x00, 0x01]);

        let mut q: VecDeque<SendBatch> = VecDeque::new();
        let mut awaiting_keyframe = SendKeyframeGate::default();
        q.push_back(SendBatch::packet(control())); // oldest, must survive
        for n in 0..SEND_QUEUE_BATCH_CAP as u8 {
            q.push_back(SendBatch::packet(media(n)));
            let _ = shed_to_cap(&mut q, &mut awaiting_keyframe);
        }

        assert_eq!(q.len(), SEND_QUEUE_BATCH_CAP);
        assert_eq!(
            q[0].kind,
            SendBatchKind::Control,
            "the queued control packet must not be evicted by media backpressure"
        );
        // The oldest media (seq 0) is the one shed, not the control at the front.
        assert_eq!(&q[1].packets[0][..], &[0x90, 1]);
    }

    // Pathological: an all-control queue still has to honor the bound, so it falls back to dropping
    // the oldest.
    #[test]
    fn overflow_all_control_drops_oldest() {
        let mut q: VecDeque<SendBatch> = (0..=SEND_QUEUE_BATCH_CAP as u8)
            .map(|n| SendBatch::packet(Bytes::from(vec![0x00, n])))
            .collect();
        let mut awaiting_keyframe = SendKeyframeGate::default();
        let _ = shed_to_cap(&mut q, &mut awaiting_keyframe);
        assert_eq!(q.len(), SEND_QUEUE_BATCH_CAP);
        assert_eq!(
            &q[0].packets[0][..],
            &[0x00, 1],
            "oldest control dropped to keep bound"
        );
    }

    struct ManualSleep {
        clock: Arc<AtomicU64>,
        deadlines: Arc<Mutex<HashMap<usize, u64>>>,
        id: usize,
        at: u64,
    }

    impl Future for ManualSleep {
        type Output = ();
        fn poll(self: Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<()> {
            if self.clock.load(Ordering::Relaxed) >= self.at {
                self.deadlines.lock().unwrap().remove(&self.id);
                std::task::Poll::Ready(())
            } else {
                std::task::Poll::Pending
            }
        }
    }

    impl Drop for ManualSleep {
        fn drop(&mut self) {
            self.deadlines.lock().unwrap().remove(&self.id);
        }
    }

    #[derive(Default)]
    struct ManualDeadlineRuntime {
        clock: Arc<AtomicU64>,
        deadlines: Arc<Mutex<HashMap<usize, u64>>>,
        next_id: AtomicUsize,
    }

    #[async_trait]
    impl Runtime for ManualDeadlineRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: crate::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(&self, _: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) -> AbortHandle {
            AbortHandle::noop()
        }
        fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let at = self.clock.load(Ordering::Relaxed) + duration.as_millis() as u64;
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            self.deadlines.lock().unwrap().insert(id, at);
            Box::pin(ManualSleep {
                clock: self.clock.clone(),
                deadlines: self.deadlines.clone(),
                id,
                at,
            })
        }
        fn spawn_blocking(
            &self,
            _: Box<dyn FnOnce() + Send + 'static>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async {})
        }
        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            None
        }
    }

    #[test]
    fn pacing_deadlines_wake_the_idle_driver_and_pace_retransmissions() {
        struct TimedRelay {
            clock: Arc<AtomicU64>,
            events: async_channel::Sender<RelayTransportEvent>,
            sent: Mutex<Vec<(u64, Bytes)>>,
            nack: Mutex<Option<Bytes>>,
        }
        #[async_trait]
        impl RelayTransport for TimedRelay {
            async fn send(&self, packet: Bytes) -> crate::voip::transport::RelayResult<()> {
                let video = parse_rtp_header(&packet)
                    .is_some_and(|h| h.payload_type == RTP_PAYLOAD_TYPE_H264);
                // The relay answers the Allocate: our video waits for it.
                if stun::stun_message_type(&packet) == Some(stun::MSG_ALLOCATE_REQUEST) {
                    let transaction_id: [u8; 12] = stun::stun_transaction_id(&packet)
                        .and_then(|id| id.try_into().ok())
                        .expect("STUN transaction IDs are 12 bytes");
                    let ok = stun::encode_stun_request(
                        stun::MSG_ALLOCATE_SUCCESS,
                        &transaction_id,
                        &[],
                        None,
                        false,
                    );
                    self.events
                        .try_send(RelayTransportEvent::PacketReceived(Bytes::from(ok)))
                        .unwrap();
                }
                self.sent
                    .lock()
                    .unwrap()
                    .push((self.clock.load(Ordering::Relaxed), packet));
                if video && let Some(nack) = self.nack.lock().unwrap().take() {
                    self.events
                        .try_send(RelayTransportEvent::PacketReceived(nack))
                        .unwrap();
                }
                Ok(())
            }
            async fn disconnect(&self) {}
        }
        use crate::voip::e2e_srtp::{derive_srtcp_keys, protect_srtcp};
        use crate::voip::ssrc;
        let mut cfg = config();
        cfg.enable_video = true;
        let video_ssrc = ssrc::derive_video_participant_ssrc(
            &cfg.call_id,
            &ssrc::format_e2e_srtp_participant_id(&cfg.self_lid),
        );
        let peer_ssrc = 0x12345678u32;
        let mut nack = vec![0x91, crate::voip::rtcp::RTCP_PT_RTPFB, 0, 3];
        nack.extend_from_slice(&peer_ssrc.to_be_bytes());
        nack.extend_from_slice(&video_ssrc.to_be_bytes());
        nack.extend_from_slice(&[0, 1, 0, 0]);
        let keys = derive_srtcp_keys(&cfg.call_key, &cfg.peer_lid).unwrap();
        let nack = Bytes::from(protect_srtcp(&keys, peer_ssrc, 1, &nack));
        let rt = Arc::new(ManualDeadlineRuntime::default());
        let (relay_tx, relay_rx) = async_channel::unbounded();
        let transport = Arc::new(TimedRelay {
            clock: rt.clock.clone(),
            events: relay_tx.clone(),
            sent: Mutex::new(Vec::new()),
            nack: Mutex::new(Some(nack)),
        });
        let (_mic_tx, mic_rx) = async_channel::unbounded();
        let (speaker, _) = async_channel::unbounded();
        let (events, _) = async_channel::unbounded();
        let mut channels = test_channels(mic_rx, speaker, events);
        let (video_tx, video_rx) = async_channel::unbounded();
        channels.video_in = video_rx;
        // A 30 KB IDR slice: 32 fragments, past the 20 KB burst the pacer lets out at once, so
        // the rest waits on the pacer's deadlines.
        const FRAGMENTS: usize = 32;
        let mut au = vec![0, 0, 0, 1, 0x65];
        au.extend(vec![0x55; 30_000]);
        let engine = CallEngine::new(cfg, Box::new(SequentialTxIds::new())).unwrap();
        let clock = rt.clock.clone();
        let mut drive = Box::pin(run_call_with_clock(
            rt.clone(),
            transport.clone(),
            relay_rx,
            channels,
            engine,
            move || clock.load(Ordering::Relaxed),
        ));
        let mut context = std::task::Context::from_waker(futures::task::noop_waker_ref());
        assert!(drive.as_mut().poll(&mut context).is_pending());
        video_tx.try_send(au).unwrap();
        for _ in 0..100 {
            assert!(drive.as_mut().poll(&mut context).is_pending());
            let count = transport
                .sent
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, p)| {
                    parse_rtp_header(p).is_some_and(|h| h.payload_type == RTP_PAYLOAD_TYPE_H264)
                })
                .count();
            if count == FRAGMENTS + 1 {
                break;
            }
            let at = *rt
                .deadlines
                .lock()
                .unwrap()
                .values()
                .min()
                .expect("driver armed a deadline");
            assert!(at > rt.clock.load(Ordering::Relaxed), "no busy timer loop");
            rt.clock.store(at, Ordering::Relaxed);
        }
        let video: Vec<_> = transport
            .sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, p)| {
                parse_rtp_header(p).is_some_and(|h| h.payload_type == RTP_PAYLOAD_TYPE_H264)
            })
            .cloned()
            .collect();
        assert_eq!(
            video.len(),
            FRAGMENTS + 1,
            "every new fragment and one retransmission"
        );
        assert_eq!(
            video[1].1, video[FRAGMENTS].1,
            "retransmit the original protected fragment"
        );
        // The video's FEC is paced with it, right behind the span it repairs: four for 32
        // fragments at the default one per eight, two behind each span of sixteen.
        let paced: Vec<_> = transport
            .sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, p)| {
                parse_rtp_header(p).is_some_and(|h| {
                    h.payload_type == RTP_PAYLOAD_TYPE_H264
                        || h.payload_type == RTP_PAYLOAD_TYPE_VIDEO_FEC
                })
            })
            .cloned()
            .collect();
        assert_eq!(paced.len(), FRAGMENTS + 1 + 4);
        for group in 0..4 {
            let fec = parse_rtp_header(&paced[18 * (group / 2) + 16 + group % 2].1).unwrap();
            assert_eq!(fec.payload_type, RTP_PAYLOAD_TYPE_VIDEO_FEC);
            assert_eq!(fec.sequence_number, group as u16 + 1);
        }
        // At this small volume the 4 Mbit/s floor applies: each byte costs 2 us,
        // with a 40 ms burst allowance. Check dispatch times, not only packet count.
        let mut next_us = 0u64;
        for (at, packet) in &paced {
            let expected = next_us.saturating_sub(40_000).div_ceil(1000);
            assert_eq!(*at, expected);
            next_us = next_us.max(at * 1000) + packet.len() as u64 * 2;
        }
        assert!(
            video.last().unwrap().0 > 0,
            "the pacer held the fragments past the burst"
        );
        relay_tx.close();
        assert!(drive.as_mut().poll(&mut context).is_ready());
        assert!(
            rt.deadlines.lock().unwrap().is_empty(),
            "cancel timers on exit"
        );
    }

    #[test]
    fn retransmitted_idr_fragments_preserve_the_send_queue_recovery_gate() {
        use crate::voip::rtp::{VideoRtpStream, encode_rtp_header};
        let mut stream = VideoRtpStream::new(0x11223344, 4500).unwrap();
        let fragment = Bytes::from(encode_rtp_header(
            &stream.next_video_packet(false, VIDEO_MEDIA_FRAME_INFO_IDR),
        ));
        let mut gate = SendKeyframeGate::default();
        let mut queue = VecDeque::new();
        prepare_relay_reconnect(&mut queue, &mut Vec::new(), &mut gate);
        enqueue_batch(
            &mut queue,
            &mut gate,
            SendBatch::retransmit_video(fragment.clone()),
        );
        assert!(gate.awaiting());
        assert!(
            pop_next_packet(&mut queue, false).is_none(),
            "retransmissions obey video pacing"
        );
        assert_eq!(pop_next_packet(&mut queue, true).unwrap().0, fragment);
        let delta = Bytes::from(encode_rtp_header(&stream.next_video_packet(true, 0)));
        assert_eq!(
            enqueue_batch(&mut queue, &mut gate, SendBatch::video(vec![delta])).video_access_units,
            1
        );
        let idr = Bytes::from(encode_rtp_header(
            &stream.next_video_packet(true, VIDEO_MEDIA_FRAME_INFO_IDR),
        ));
        enqueue_batch(&mut queue, &mut gate, SendBatch::video(vec![idr]));
        assert!(!gate.awaiting(), "a fresh complete IDR repairs the gate");
        queue.clear();
        let mut resend = SendBatch::retransmit_video(fragment);
        resend.bytes = SEND_QUEUE_BYTE_CAP + 1;
        let dropped = enqueue_batch(&mut queue, &mut gate, resend);
        assert_eq!(dropped.packets, 1);
        assert_eq!(dropped.video_access_units, 0);
        assert!(
            !gate.awaiting(),
            "shedding an optional resend does not lose a new picture"
        );
        let mut sending = InFlightSend {
            future: futures::future::pending().boxed().fuse(),
            kind: Some(SendBatchKind::VideoRetransmission),
            fec_bytes: 0,
        };
        let cancelled = cancel_in_flight_group_media(&mut sending, true, false);
        assert_eq!(cancelled.packets, 1);
        assert_eq!(cancelled.video_access_units, 0);
    }

    /// Drain `queue` the way the drive loop does, one packet whenever the pacer allows, with the
    /// clock jumping to the pacer's next moment whenever it holds video back. Returns when each
    /// packet left, by kind.
    fn drain_paced(
        queue: &mut VecDeque<SendBatch>,
        pacer: &mut VideoPacer,
        mut now: engine::Millis,
    ) -> Vec<(engine::Millis, SendBatchKind)> {
        let mut sent = Vec::new();
        while !queue.is_empty() {
            match pop_next_packet(queue, pacer.ready(now)) {
                Some((packet, kind)) => {
                    if kind.is_video() {
                        pacer.sent(now, packet.len());
                    }
                    sent.push((now, kind));
                }
                None => {
                    let at = pacer.ready_at();
                    assert!(at > now, "a held packet must be due later, not now");
                    now = at;
                }
            }
        }
        sent
    }

    /// Bytes [`VIDEO_PACE_BURST_US`] of the pace lets out together at `rate_bps`.
    fn burst_bytes(rate_bps: u64) -> u64 {
        rate_bps * VIDEO_PACE_BURST_US / 8_000_000
    }

    #[test]
    fn an_ordinary_access_unit_leaves_in_one_burst() {
        // Six 960-byte packets: a 5.8 KB delta frame, the size of a 720p one at 700 kbit/s.
        let packets = (0..6).map(|_| Bytes::from(vec![0x90; 960])).collect();
        let mut queue = VecDeque::from([SendBatch::video(packets)]);
        let mut pacer = VideoPacer::default();

        let sent = drain_paced(&mut queue, &mut pacer, 10_000);

        assert_eq!(sent.len(), 6);
        assert!(
            sent.iter().all(|(at, _)| *at == 10_000),
            "every packet of the frame leaves at once: {sent:?}"
        );
    }

    #[test]
    fn a_keyframe_past_the_burst_drains_at_the_pacing_rate() {
        // Forty-five 960-byte packets: a 43 KB keyframe, the size of a 720p one.
        let packets = (0..45).map(|_| Bytes::from(vec![0x90; 960])).collect();
        let mut queue = VecDeque::from([SendBatch::video(packets)]);
        let mut pacer = VideoPacer::default();

        let sent = drain_paced(&mut queue, &mut pacer, 10_000);

        assert_eq!(sent.len(), 45);
        // Nothing has been sent yet, so the floor sets the pace: 960 bytes every 1.92 ms at
        // 4 Mbit/s. The burst's 20 KB, 21 packets, leave together; the other 24 follow at the pace.
        let together = sent.iter().filter(|(at, _)| *at == sent[0].0).count();
        assert_eq!(together, 21, "the burst budget leaves at once");
        let span = sent.last().unwrap().0 - sent[0].0;
        assert!(
            (44..=48).contains(&span),
            "24 packets past the burst at 4 Mbit/s take about 46 ms; took {span} ms"
        );
    }

    #[test]
    fn a_backlog_of_access_units_never_outruns_the_pace() {
        // Ten 10 KB frames queued at once, as after a stalled send: far past one burst.
        let frame = || SendBatch::video((0..10).map(|_| Bytes::from(vec![0x90; 1000])).collect());
        let mut queue: VecDeque<_> = (0..10).map(|_| frame()).collect();
        let mut pacer = VideoPacer::default();

        let sent = drain_paced(&mut queue, &mut pacer, 10_000);

        assert_eq!(sent.len(), 100);
        let budget = burst_bytes(VIDEO_PACE_FLOOR_BPS);
        for (n, (at, _)) in sent.iter().enumerate() {
            let bytes = (n as u64 + 1) * 1000;
            let allowed = budget + VIDEO_PACE_FLOOR_BPS * (at - 10_000) / 8_000 + 1000;
            assert!(
                bytes <= allowed,
                "{bytes} bytes out by {at} ms, past the burst plus the pace ({allowed})"
            );
        }
        let span = sent.last().unwrap().0 - sent[0].0;
        assert!(
            (158..=162).contains(&span),
            "80 KB past the burst at 4 Mbit/s take 160 ms; took {span} ms"
        );
    }

    #[test]
    fn the_pace_follows_the_rate_video_is_sent_at() {
        let mut pacer = VideoPacer::default();
        assert_eq!(pacer.rate_bps(), VIDEO_PACE_FLOOR_BPS);
        // A second of 2 Mbit/s video: 250 kB spread over the window.
        for ms in 0..1000 {
            pacer.sent(ms, 250);
        }
        assert_eq!(
            pacer.rate_bps(),
            5_000_000,
            "two and a half times the rate sent"
        );
        // A quiet second later the measured rate is gone and the floor is back.
        pacer.sent(2_500, 1);
        assert_eq!(pacer.rate_bps(), VIDEO_PACE_FLOOR_BPS);
    }

    #[test]
    fn an_idle_pacer_saves_no_credit_beyond_one_burst() {
        let budget = burst_bytes(VIDEO_PACE_FLOOR_BPS) as usize;
        let mut pacer = VideoPacer::default();
        pacer.sent(0, budget);
        pacer.sent(0, 960);
        assert!(
            !pacer.ready(0),
            "past the burst, the next packet waits for the pace"
        );
        // Ten seconds of silence refill one burst, not ten seconds' worth.
        assert!(pacer.ready(10_000));
        pacer.sent(10_000, budget);
        pacer.sent(10_000, 960);
        assert!(!pacer.ready(10_000));
        assert!(pacer.ready_at() > 10_000);
    }

    #[test]
    fn audio_and_control_pass_video_the_pacer_is_holding() {
        let audio = || SendBatch::packet(Bytes::from_static(&[0x90, 0x01]));
        let control = || SendBatch::packet(Bytes::from_static(&[0x00, 0x01]));
        let video = || SendBatch::video(vec![Bytes::from_static(&[0x90, 0x02]); 3]);
        let mut queue = VecDeque::from([video(), audio(), control()]);

        let (_, kind) = pop_next_packet(&mut queue, false).unwrap();
        assert_eq!(kind, SendBatchKind::Control);
        let (_, kind) = pop_next_packet(&mut queue, false).unwrap();
        assert_eq!(
            kind,
            SendBatchKind::Media,
            "audio does not wait behind paced video"
        );
        assert!(
            pop_next_packet(&mut queue, false).is_none(),
            "video waits for the pacer"
        );
        let (_, kind) = pop_next_packet(&mut queue, true).unwrap();
        assert_eq!(kind, SendBatchKind::Video);
        assert!(queue[0].started, "the access unit is now under way");
    }

    #[test]
    fn large_video_au_is_queued_atomically() {
        fn video_packet(seq: u16, marker: bool) -> Bytes {
            let mut packet = vec![0u8; 16];
            packet[0] = 0x90; // V=2, X=1
            packet[1] = ((marker as u8) << 7) | RTP_PAYLOAD_TYPE_H264;
            packet[2..4].copy_from_slice(&seq.to_be_bytes());
            packet[12..14].copy_from_slice(&0xdebeu16.to_be_bytes());
            Bytes::from(packet)
        }

        // The old 32-datagram queue truncated this AU before its marker.
        let mut queue = VecDeque::new();
        let mut pending = Vec::new();
        let mut awaiting_keyframe = SendKeyframeGate::default();
        for seq in 0..40u16 {
            let dropped = queue_transmit(
                &mut queue,
                &mut pending,
                &mut awaiting_keyframe,
                video_packet(seq, seq == 39),
            );
            assert_eq!(dropped.packets, 0);
        }
        assert!(pending.is_empty());
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].kind, SendBatchKind::Video);
        assert_eq!(queue[0].packets.len(), 40);

        let sent: Vec<u16> = std::iter::from_fn(|| pop_next_packet(&mut queue, true))
            .map(|(packet, _)| parse_rtp_header(&packet).unwrap().sequence_number)
            .collect();
        assert_eq!(sent, (0..40u16).collect::<Vec<_>>());
    }

    /// The STAP-A-first keyframe shape the packetizer now emits must queue as
    /// one atomic keyframe batch: the keyframe bit is read from the RTP
    /// extension (identical on every fragment), never from the payload type.
    #[test]
    fn stap_a_first_keyframe_au_batches_atomically_as_keyframe() {
        fn video_packet(seq: u16, marker: bool, payload: &[u8]) -> Bytes {
            let mut packet = vec![0x90, ((marker as u8) << 7) | RTP_PAYLOAD_TYPE_H264];
            packet.extend_from_slice(&seq.to_be_bytes());
            packet.extend_from_slice(&0u32.to_be_bytes());
            packet.extend_from_slice(&0x1122_3344u32.to_be_bytes());
            packet.extend_from_slice(&[0xde, 0xbe, 0x00, 0x03]);
            packet.extend_from_slice(&[
                0x30,
                VIDEO_MEDIA_FRAME_INFO_IDR,
                0x51,
                0,
                0,
                0x61,
                0,
                0,
                0x91,
                0,
                0,
                0,
            ]);
            packet.extend_from_slice(payload);
            Bytes::from(packet)
        }

        let stap = [0x78, 0, 2, 0x67, 0x42, 0, 2, 0x68, 0xce];
        let packets = [
            video_packet(0, false, &stap),
            video_packet(1, false, &[0x7c, 0x85, 0x01]),
            video_packet(2, true, &[0x7c, 0x45, 0x02]),
        ];
        let mut queue = VecDeque::new();
        let mut pending = Vec::new();
        let mut awaiting_keyframe = SendKeyframeGate::default();
        for packet in &packets {
            let dropped = queue_transmit(
                &mut queue,
                &mut pending,
                &mut awaiting_keyframe,
                packet.clone(),
            );
            assert_eq!(dropped.packets, 0);
        }
        assert!(pending.is_empty());
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].kind, SendBatchKind::Video);
        assert!(queue[0].video_keyframe, "STAP-A-first AU is a keyframe");
        assert_eq!(queue[0].packets.len(), 3);
        let sent: Vec<u16> = std::iter::from_fn(|| pop_next_packet(&mut queue, true))
            .map(|(packet, _)| parse_rtp_header(&packet).unwrap().sequence_number)
            .collect();
        assert_eq!(sent, vec![0, 1, 2]);
    }

    #[test]
    fn epoch_transition_cancels_media_already_removed_from_the_send_queue() {
        struct DropProbe(Arc<AtomicBool>);
        impl Drop for DropProbe {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let cancelled = Arc::new(AtomicBool::new(false));
        let probe = DropProbe(cancelled.clone());
        let future: BoxFuture<'static, crate::voip::transport::RelayResult<()>> =
            Box::pin(async move {
                let _probe = probe;
                futures::future::pending().await
            });
        let mut sending = InFlightSend {
            future: future.fuse(),
            kind: Some(SendBatchKind::Media),
            fec_bytes: 0,
        };

        let dropped = cancel_in_flight_group_media(&mut sending, true, false);

        assert!(sending.future.is_terminated());
        assert_eq!(sending.kind, None);
        assert!(cancelled.load(Ordering::SeqCst));
        assert_eq!(dropped.packets, 1);
        assert_eq!(dropped.video_access_units, 0);
    }

    #[test]
    fn oversized_video_is_dropped_as_a_whole_au() {
        let packets = (0..40)
            .map(|_| Bytes::from(vec![0x90; 64 * 1024]))
            .collect();
        let mut queue = VecDeque::new();
        let mut awaiting_keyframe = SendKeyframeGate::default();
        let dropped = enqueue_batch(
            &mut queue,
            &mut awaiting_keyframe,
            SendBatch::video(packets),
        );
        assert_eq!(dropped.video_access_units, 1);
        assert_eq!(dropped.packets, 40);
        assert!(queue.is_empty(), "no partial AU may remain queued");
        assert!(awaiting_keyframe.awaiting());
    }

    #[test]
    fn disabling_purges_only_video_batches_that_have_not_started() {
        let mut started = SendBatch::video(vec![
            Bytes::from_static(b"started-1"),
            Bytes::from_static(b"started-2"),
        ]);
        started.started = true;
        let mut queue = VecDeque::from([
            SendBatch::packet(Bytes::from_static(&[0x90, 0x01])),
            started,
            SendBatch::video(vec![Bytes::from_static(b"stale")]),
            SendBatch::packet(Bytes::from_static(&[0x00, 0x01])),
        ]);
        let mut awaiting_keyframe = SendKeyframeGate::default();

        let dropped = purge_unstarted_video(&mut queue, &mut awaiting_keyframe);

        assert_eq!(dropped.video_access_units, 1);
        assert_eq!(dropped.packets, 1);
        assert!(awaiting_keyframe.awaiting());
        assert_eq!(queue.len(), 3);
        assert!(queue.iter().any(|batch| {
            batch.kind == SendBatchKind::Video && batch.started && batch.packets.len() == 2
        }));
        assert!(
            queue
                .iter()
                .all(|batch| batch.kind != SendBatchKind::Video || batch.started)
        );
    }

    #[test]
    fn video_batch_keyframe_classification_ignores_rotation() {
        use crate::voip::rtp::{VideoRtpStream, encode_rtp_header};

        let mut stream = VideoRtpStream::new(0x1122_3344, 4500).unwrap();
        for rotation in 0..=3 {
            for keyframe in [false, true] {
                let info = rotation | if keyframe { 0x08 } else { 0 };
                let header = stream.next_video_packet(true, info);
                let packet = Bytes::from(encode_rtp_header(&header));
                let batch = SendBatch::video(vec![packet.clone()]);
                assert_eq!(batch.video_keyframe, keyframe, "frame info {info:#04x}");
                assert_eq!(batch.packets.front(), Some(&packet));
            }
        }
    }

    #[test]
    fn video_backpressure_recovers_at_the_next_keyframe() {
        fn video_packet(seq: u16, keyframe: bool) -> Bytes {
            let mut packet = Vec::new();
            crate::voip::rtp::encode_rtp_header_into(
                &crate::voip::rtp::RtpHeader {
                    marker: true,
                    payload_type: RTP_PAYLOAD_TYPE_H264,
                    sequence_number: seq,
                    timestamp: u32::from(seq) * 4500,
                    ssrc: 0x1122_3344,
                    extension_word: None,
                    video_extension: Some(crate::voip::rtp::VideoRtpExtension {
                        media_frame_info: if keyframe {
                            VIDEO_MEDIA_FRAME_INFO_IDR
                        } else {
                            crate::voip::rtp::VIDEO_MEDIA_FRAME_INFO_DELTA
                        },
                        initial_bandwidth: 20_000,
                        short_offset: 0,
                        transport_sequence: seq,
                    }),
                },
                &mut packet,
            );
            Bytes::from(packet)
        }

        let mut queue = VecDeque::new();
        let mut awaiting_keyframe = {
            let mut gate = SendKeyframeGate::default();
            gate.raise();
            gate
        };

        let dropped = enqueue_batch(
            &mut queue,
            &mut awaiting_keyframe,
            SendBatch::video(vec![video_packet(1, false)]),
        );
        assert_eq!(dropped.video_access_units, 1);
        assert!(queue.is_empty());

        let dropped = enqueue_batch(
            &mut queue,
            &mut awaiting_keyframe,
            SendBatch::video(vec![video_packet(2, true)]),
        );
        assert_eq!(dropped.video_access_units, 0);
        assert!(!awaiting_keyframe.awaiting());

        let dropped = enqueue_batch(
            &mut queue,
            &mut awaiting_keyframe,
            SendBatch::video(vec![video_packet(3, false)]),
        );
        assert_eq!(dropped.video_access_units, 0);
        assert_eq!(queue.len(), 2);
        assert!(queue[0].video_keyframe);
        assert!(!queue[1].video_keyframe);

        let mut queued: VecDeque<_> = (0..=SEND_QUEUE_BATCH_CAP as u16)
            .map(|seq| SendBatch::video(vec![video_packet(seq, seq == 10)]))
            .collect();
        let mut awaiting_keyframe = SendKeyframeGate::default();
        let dropped = shed_to_cap(&mut queued, &mut awaiting_keyframe);
        assert_eq!(dropped.video_access_units, 10);
        assert!(queued.front().is_some_and(|batch| batch.video_keyframe));
        assert!(
            !awaiting_keyframe.awaiting(),
            "a queued IDR is a valid recovery point"
        );
    }

    /// Virtual-time runtime for the deadline-timer tests. `sleep` only records the arm; the clock
    /// advances when the returned future is awaited, exactly like a real runtime, so an armed timer
    /// that never fires cannot move time on its own. Once a sleep elapses at or past `horizon_ms` it
    /// closes the relay, ending the drive loop deterministically.
    struct ScheduleRuntime {
        clock: Arc<AtomicU64>,
        arms: Arc<Mutex<Vec<(u64, u64)>>>,
        relay_tx: async_channel::Sender<RelayTransportEvent>,
        horizon_ms: u64,
    }

    #[async_trait]
    impl Runtime for ScheduleRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: crate::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(&self, _f: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) -> AbortHandle {
            AbortHandle::noop()
        }
        fn sleep(&self, d: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let duration = d.as_millis() as u64;
            let armed_at = self.clock.load(Ordering::Relaxed);
            self.arms.lock().unwrap().push((armed_at, duration));
            let clock = self.clock.clone();
            let relay_tx = self.relay_tx.clone();
            let horizon_ms = self.horizon_ms;
            Box::pin(async move {
                let fired_at = armed_at.saturating_add(duration);
                clock.fetch_max(fired_at, Ordering::Relaxed);
                if fired_at >= horizon_ms {
                    relay_tx.close();
                }
            })
        }
        fn spawn_blocking(
            &self,
            _f: Box<dyn FnOnce() + Send + 'static>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async {})
        }
        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            None
        }
    }

    /// The distinct deadlines the loop armed for, in order. Rearming for the deadline already armed is
    /// the work this suite's subject removes, so the schedule has to be compared with those collapsed.
    fn armed_deadlines(arms: &[(u64, u64)]) -> Vec<u64> {
        let mut deadlines: Vec<u64> = Vec::new();
        for (armed_at, duration) in arms {
            let deadline = armed_at.saturating_add(*duration);
            if deadlines.last() != Some(&deadline) {
                deadlines.push(deadline);
            }
        }
        deadlines
    }

    /// Relay that timestamps every transmission against the virtual clock and behaves like the real
    /// one: it accepts the first allocate (bringing the media plane and RTCP up) and then probes us
    /// once for consent freshness, which the loop must answer with a Binding Success.
    struct ScheduleRelay {
        clock: Arc<AtomicU64>,
        events: async_channel::Sender<RelayTransportEvent>,
        sent: Mutex<Vec<(u64, Bytes)>>,
        allocates: AtomicUsize,
    }

    #[async_trait]
    impl RelayTransport for ScheduleRelay {
        async fn send(&self, data: Bytes) -> crate::voip::transport::RelayResult<()> {
            self.sent
                .lock()
                .unwrap()
                .push((self.clock.load(Ordering::Relaxed), data.clone()));
            if stun::stun_message_type(&data) != Some(stun::MSG_ALLOCATE_REQUEST)
                || self.allocates.fetch_add(1, Ordering::Relaxed) != 0
            {
                return Ok(());
            }
            let transaction_id: [u8; 12] = stun::stun_transaction_id(&data)
                .expect("allocate transaction id")
                .try_into()
                .expect("STUN transaction IDs are 12 bytes");
            let ok = stun::encode_stun_request(
                stun::MSG_ALLOCATE_SUCCESS,
                &transaction_id,
                &[],
                None,
                false,
            );
            let _ = self
                .events
                .try_send(RelayTransportEvent::PacketReceived(Bytes::from(ok)));
            let probe =
                stun::encode_stun_request(stun::MSG_BINDING_REQUEST, &[7u8; 12], &[], None, false);
            let _ = self
                .events
                .try_send(RelayTransportEvent::PacketReceived(Bytes::from(probe)));
            Ok(())
        }
        async fn disconnect(&self) {}
    }

    fn packet_kind(packet: &Bytes) -> &'static str {
        match classify_relay_packet(packet) {
            RelayPacketKind::Rtcp => "rtcp",
            RelayPacketKind::Rtp => "rtp",
            _ => match stun::stun_message_type(packet) {
                Some(stun::MSG_ALLOCATE_REQUEST) => "allocate",
                Some(stun::MSG_BINDING_SUCCESS) => "binding-success",
                _ => "keepalive-ping",
            },
        }
    }

    /// Run a drive loop off the test thread and fail instead of hanging when it never ends: a timer
    /// that stops rearming parks the loop on inputs that never arrive, and a hung test reports
    /// nothing. The timeout is a watchdog, not a pacing device -- the loop runs on virtual time and
    /// finishes in microseconds.
    fn drive_bounded(drive: impl FnOnce() + Send + 'static) {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drive();
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("the drive loop never ended: its deadline timer stopped rearming");
    }

    struct ScheduleHarness {
        clock: Arc<AtomicU64>,
        arms: Arc<Mutex<Vec<(u64, u64)>>>,
        relay: Arc<ScheduleRelay>,
        speaker: async_channel::Receiver<Vec<i16>>,
        video_out: async_channel::Receiver<VideoFrame>,
        media_stats: Arc<crate::voip::media_stats::MediaStatsCell>,
    }

    /// Drive one audio-only call over virtual time until `horizon_ms`, with the video plane wired but
    /// never enabled.
    fn drive_schedule(horizon_ms: u64) -> ScheduleHarness {
        drive_schedule_with_speaker(horizon_ms, None)
    }

    /// The same call with a bounded speaker, so the sink can be made to refuse playout.
    fn drive_schedule_with_speaker(horizon_ms: u64, speaker_cap: Option<usize>) -> ScheduleHarness {
        let clock = Arc::new(AtomicU64::new(0));
        let arms = Arc::new(Mutex::new(Vec::new()));
        let (relay_tx, relay_rx) = async_channel::unbounded();
        let rt: Arc<dyn Runtime> = Arc::new(ScheduleRuntime {
            clock: clock.clone(),
            arms: arms.clone(),
            relay_tx: relay_tx.clone(),
            horizon_ms,
        });
        let relay = Arc::new(ScheduleRelay {
            clock: clock.clone(),
            events: relay_tx,
            sent: Mutex::new(Vec::new()),
            allocates: AtomicUsize::new(0),
        });
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, spk_rx) = match speaker_cap {
            Some(cap) => async_channel::bounded(cap),
            None => async_channel::unbounded(),
        };
        let (ev_tx, _ev_rx) = async_channel::unbounded();
        let (vout_tx, vout_rx) = async_channel::unbounded::<VideoFrame>();
        let mut channels = test_channels(mic_rx, spk_tx, ev_tx);
        channels.video_out = vout_tx;
        let media_stats = channels.media_stats.clone();

        let eng = CallEngine::new(config(), Box::new(SequentialTxIds::new())).unwrap();
        let drive_relay = relay.clone();
        let drive_clock = clock.clone();
        drive_bounded(move || {
            futures::executor::block_on(run_call_with_clock(
                rt,
                drive_relay as Arc<dyn RelayTransport>,
                relay_rx,
                channels,
                eng,
                move || drive_clock.load(Ordering::Relaxed),
            ));
        });

        ScheduleHarness {
            clock,
            arms,
            relay,
            speaker: spk_rx,
            video_out: vout_rx,
            media_stats,
        }
    }

    // Playout the application never takes is a real loss, and it is the one loss on this path that
    // belongs to the application rather than to the call. The engine counts a frame as produced
    // when it hands it over, so without this the counters describe a healthy call while the
    // consumer hears nothing, and no alarm distinguishes the two.
    #[test]
    fn playout_a_stalled_sink_refuses_is_counted() {
        const HORIZON_MS: u64 = 2_600;
        // One slot, never drained: the first playout frame fills it and every later one is refused.
        let harness = drive_schedule_with_speaker(HORIZON_MS, Some(1));
        let ticks = HORIZON_MS / engine::PLAYOUT_MS;
        let stats = harness.media_stats.snapshot();
        assert_eq!(
            u64::from(stats.audio_sink_dropped),
            ticks - 1,
            "every playout tick past the one the sink took is a counted drop"
        );
    }

    // The happy path for the hoisted deadline timer: an armed sleep that survives across iterations
    // must not shift a single tick. Both sequences below are invariant to how often the loop rearms --
    // the deadlines it arms for and the stanzas the peer sees at each instant -- so they pin the
    // schedule (playout every 20ms, keepalive every 1s, RTCP every 1.5s, consent answered inline)
    // rather than the arming policy.
    #[test]
    fn hoisted_timer_keeps_the_call_schedule() {
        const HORIZON_MS: u64 = 2_600;
        let harness = drive_schedule(HORIZON_MS);

        let deadlines = armed_deadlines(&harness.arms.lock().unwrap());
        let playout_ticks: Vec<u64> = (1..=HORIZON_MS / engine::PLAYOUT_MS)
            .map(|n| n * engine::PLAYOUT_MS)
            .collect();
        assert!(
            deadlines.starts_with(&playout_ticks),
            "every 20ms playout tick must be armed for, once, in order; got {deadlines:?}"
        );
        // Teardown may add one arm past the horizon: the fire that closed the relay rearms before the
        // next select observes the closed channel.
        assert!(deadlines.len() <= playout_ticks.len() + 1);

        let stanzas: Vec<(u64, &'static str)> = harness
            .relay
            .sent
            .lock()
            .unwrap()
            .iter()
            .map(|(at, packet)| (*at, packet_kind(packet)))
            .collect();
        assert_eq!(
            stanzas,
            [
                (0, "allocate"),
                (0, "rtcp"),
                (0, "binding-success"),
                (1000, "allocate"),
                (1000, "keepalive-ping"),
                (1500, "rtcp"),
                (2000, "allocate"),
                (2000, "keepalive-ping"),
            ],
            "the peer-visible schedule must not move"
        );

        assert_eq!(
            std::iter::from_fn(|| harness.speaker.try_recv().ok()).count() as u64,
            HORIZON_MS / engine::PLAYOUT_MS,
            "one playout frame per 20ms tick"
        );
        assert_eq!(harness.clock.load(Ordering::Relaxed), HORIZON_MS);
    }

    // A call with no video must stay entirely on the audio plane: nothing reaches the video sink and
    // no H.264 packet is transmitted, while the audio schedule keeps running. The video-control fast
    // path runs on every iteration of this call, so this is also its empty-queue case.
    #[test]
    fn audio_only_call_never_touches_the_video_plane() {
        let harness = drive_schedule(1_200);

        assert!(
            harness.video_out.try_recv().is_err(),
            "an audio-only call must not produce video frames"
        );
        let sent = harness.relay.sent.lock().unwrap();
        assert!(
            !sent.iter().any(|(_, packet)| parse_rtp_header(packet)
                .is_some_and(|header| header.payload_type == RTP_PAYLOAD_TYPE_H264)),
            "an audio-only call must not transmit H.264"
        );
        assert!(
            sent.iter()
                .filter(|(_, packet)| stun::stun_message_type(packet)
                    == Some(stun::MSG_ALLOCATE_REQUEST))
                .count()
                >= 2,
            "the keepalive must keep running on an audio-only call"
        );
    }

    // Regression: the timer has to rearm after it fires. A `Fuse` that completed never resolves again,
    // so a loop that reuses the armed sleep without rearming goes silent -- no playout, no keepalive,
    // no consent -- and the relay drops the call. Two consecutive keepalive deadlines a second apart
    // prove the rearm; with the bug the drive never reaches the second one at all.
    #[test]
    fn timer_rearms_after_every_fire() {
        let harness = drive_schedule(2_200);

        let deadlines = armed_deadlines(&harness.arms.lock().unwrap());
        let keepalives: Vec<u64> = deadlines
            .iter()
            .copied()
            .filter(|deadline| deadline % 1_000 == 0)
            .collect();
        assert_eq!(
            keepalives,
            [1_000, 2_000],
            "the timer must rearm past its first deadline and keep the keepalive cadence"
        );
        assert_eq!(
            harness
                .relay
                .sent
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, packet)| stun::stun_message_type(packet)
                    == Some(stun::MSG_ALLOCATE_REQUEST))
                .map(|(at, _)| *at)
                .collect::<Vec<_>>(),
            [0, 1_000, 2_000],
            "each keepalive deadline must put its allocate on the wire"
        );
    }

    /// Relay whose reconnect hands back a replacement that immediately reports Disconnected. It
    /// records the virtual instant of the migration and how many timers had been armed by then, so
    /// the test can look only at what the loop armed *after* it.
    struct ClockedReconnectTransport {
        clock: Arc<AtomicU64>,
        arms: Arc<Mutex<Vec<(u64, u64)>>>,
        migration: Mutex<Option<(u64, usize)>>,
        replacement: Mutex<Option<ReplacementRelay>>,
    }

    #[async_trait]
    impl RelayTransport for ClockedReconnectTransport {
        async fn send(&self, _data: Bytes) -> crate::voip::transport::RelayResult<()> {
            Ok(())
        }
        async fn disconnect(&self) {}
        async fn reconnect(
            &self,
            _endpoint: std::net::SocketAddr,
        ) -> crate::voip::transport::RelayResult<ReplacementRelay> {
            *self.migration.lock().unwrap() = Some((
                self.clock.load(Ordering::Relaxed),
                self.arms.lock().unwrap().len(),
            ));
            self.replacement.lock().unwrap().take().ok_or_else(|| {
                crate::voip::transport::RelayTransportError::adapter(std::io::Error::other(
                    "one reconnect only",
                ))
            })
        }
    }

    /// Runtime for the migration test: virtual time as above, plus it hands the driver its relay
    /// migration once the clock has passed `migrate_at_ms`, so the reconnect lands mid-call with a
    /// timer already armed for the old schedule.
    struct MigrationRuntime {
        clock: Arc<AtomicU64>,
        arms: Arc<Mutex<Vec<(u64, u64)>>>,
        group_tx: async_channel::Sender<GroupControl>,
        migrate_at_ms: u64,
        migrated: Arc<AtomicBool>,
    }

    #[async_trait]
    impl Runtime for MigrationRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: crate::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn spawn(&self, _f: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) -> AbortHandle {
            AbortHandle::noop()
        }
        fn sleep(&self, d: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let duration = d.as_millis() as u64;
            let armed_at = self.clock.load(Ordering::Relaxed);
            self.arms.lock().unwrap().push((armed_at, duration));
            let clock = self.clock.clone();
            let group_tx = self.group_tx.clone();
            let migrate_at_ms = self.migrate_at_ms;
            let migrated = self.migrated.clone();
            Box::pin(async move {
                let fired_at = armed_at.saturating_add(duration);
                clock.fetch_max(fired_at, Ordering::Relaxed);
                if fired_at >= migrate_at_ms && !migrated.swap(true, Ordering::Relaxed) {
                    let _ = group_tx.try_send(GroupControl::Update(Box::new(group_update(
                        8,
                        "203.0.113.8",
                        3481,
                    ))));
                }
            })
        }
        fn spawn_blocking(
            &self,
            _f: Box<dyn FnOnce() + Send + 'static>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(async {})
        }
        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            None
        }
    }

    // Regression: a mid-call relay migration restarts every deadline from the reconnect instant, so an
    // armed sleep still pointing at the retired relay's schedule has to go. If the loop kept it, the
    // next fire would land on a deadline the engine no longer holds and the fresh keepalive/playout
    // cadence would be off by however long the old timer had left.
    #[test]
    fn relay_reconnect_rearms_the_timer_from_the_new_schedule() {
        const MIGRATE_AT_MS: u64 = 500;
        let clock = Arc::new(AtomicU64::new(0));
        let arms = Arc::new(Mutex::new(Vec::new()));
        let (group_tx, group_rx) = async_channel::bounded(1);
        let rt: Arc<dyn Runtime> = Arc::new(MigrationRuntime {
            clock: clock.clone(),
            arms: arms.clone(),
            group_tx,
            migrate_at_ms: MIGRATE_AT_MS,
            migrated: Arc::new(AtomicBool::new(false)),
        });

        let replacement = Arc::new(RecordingTransport::default());
        let (replacement_tx, replacement_rx) = async_channel::unbounded();
        replacement_tx
            .try_send(RelayTransportEvent::Disconnected(
                RelayDisconnectReason::Closed,
            ))
            .unwrap();
        let transport = Arc::new(ClockedReconnectTransport {
            clock: clock.clone(),
            arms: arms.clone(),
            migration: Mutex::new(None),
            replacement: Mutex::new(Some((
                replacement as Arc<dyn RelayTransport>,
                replacement_rx,
            ))),
        });

        let (_relay_tx, relay_rx) = async_channel::unbounded();
        let (_mic_tx, mic_rx) = async_channel::unbounded::<Vec<i16>>();
        let (spk_tx, _spk_rx) = async_channel::unbounded();
        let (ev_tx, _ev_rx) = async_channel::unbounded();
        let mut channels = test_channels(mic_rx, spk_tx, ev_tx);
        channels.group_ctl = Some(group_rx);

        let drive_transport = transport.clone();
        let drive_clock = clock.clone();
        drive_bounded(move || {
            futures::executor::block_on(run_call_with_clock(
                rt,
                drive_transport as Arc<dyn RelayTransport>,
                relay_rx,
                channels,
                group_engine(),
                move || drive_clock.load(Ordering::Relaxed),
            ));
        });

        let (reconnect_at, arms_before) = transport
            .migration
            .lock()
            .unwrap()
            .expect("the group update must migrate the relay");
        assert_eq!(reconnect_at, MIGRATE_AT_MS);
        let after_migration = arms
            .lock()
            .unwrap()
            .iter()
            .skip(arms_before)
            .copied()
            // The migration also arms its own bounded reconnect/disconnect timeouts; they are not the
            // engine's deadline timer.
            .find(|(_, duration)| *duration != RELAY_RECONNECT_TIMEOUT.as_millis() as u64)
            .expect("the loop must arm the deadline timer again after the migration");
        assert_eq!(
            after_migration,
            (reconnect_at, engine::PLAYOUT_MS),
            "the first timer after a migration must be a full interval measured from the reconnect"
        );
    }

    // Item 2's failure case: the lock-free empty check must never swallow an orientation that is
    // actually queued, including one enqueued concurrently with the `try_recv` sitting in that check.
    // The sender fills the map before publishing its wake marker, so the reader either sees the
    // counter or is woken by the marker; a reader that trusted a stale zero forever would drop the
    // participant's rotation for the rest of the call.
    #[test]
    fn queued_participant_orientation_survives_the_lock_free_empty_check() {
        const ROUNDS: u8 = 64;
        let participants: Vec<Jid> = (0..4)
            .map(|n| Jid::new(format!("20000{n}"), Server::Lid).with_device(3))
            .collect();

        let (tx, rx) = video_control_channel();
        let sender_participants = participants.clone();
        let sender = std::thread::spawn(move || {
            for round in 0..ROUNDS {
                for participant in &sender_participants {
                    assert!(tx.send(VideoControl::SetParticipantOrientation {
                        participant: participant.clone(),
                        orientation: round % 4,
                    }));
                }
            }
        });

        // Race the sender: most of these calls land in the empty fast path, which is the point.
        let mut observed: HashMap<Jid, u8> = HashMap::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match rx.try_recv() {
                Ok(VideoControl::SetParticipantOrientation {
                    participant,
                    orientation,
                }) => {
                    observed.insert(participant, orientation);
                }
                Ok(other) => panic!("unexpected control {other:?}"),
                Err(_) => {
                    if sender.is_finished() && observed.len() == participants.len() {
                        break;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "an orientation was swallowed by the empty fast path: saw {observed:?}"
                    );
                    std::thread::yield_now();
                }
            }
        }
        sender.join().expect("sender thread");

        // Drain whatever the last round left behind, then every participant must carry its last value.
        while let Ok(VideoControl::SetParticipantOrientation {
            participant,
            orientation,
        }) = rx.try_recv()
        {
            observed.insert(participant, orientation);
        }
        let last = (ROUNDS - 1) % 4;
        for participant in &participants {
            assert_eq!(
                observed.get(participant),
                Some(&last),
                "the final orientation for {participant} must reach the drive loop"
            );
        }
    }
}
