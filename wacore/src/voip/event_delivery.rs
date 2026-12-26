//! Call-event delivery under backpressure: force-send, coalesce, or retry by event class.

use std::collections::VecDeque;

use super::engine::CallEvent;
use super::registry::force_send_call_event;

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
pub(crate) fn publish_engine_event(
    events: &async_channel::Sender<CallEvent>,
    event: CallEvent,
) -> bool {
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
pub(crate) fn retry_media_connected_event(
    events: &async_channel::Sender<CallEvent>,
    pending: &mut bool,
) {
    if *pending {
        *pending = matches!(
            events.try_send(CallEvent::MediaConnected),
            Err(async_channel::TrySendError::Full(_))
        );
    }
}

pub(crate) fn queue_media_connected_event(
    events: &async_channel::Sender<CallEvent>,
    stats: &crate::voip::media_stats::MediaStatsCell,
    pending: &mut bool,
) {
    *pending = stats.notify_media_connected();
    retry_media_connected_event(events, pending);
}

/// Reactions are latest-state per participant, so a saturated event queue coalesces them
/// instead of losing a removal whose watermark has already advanced in the engine.
pub(crate) fn publish_reaction_event(
    events: &async_channel::Sender<CallEvent>,
    pending: &mut VecDeque<CallEvent>,
    event: CallEvent,
) {
    if let CallEvent::Reaction { device, .. } = &event {
        pending
            .retain(|held| !matches!(held, CallEvent::Reaction { device: d, .. } if d == device));
    }
    if events.try_send(event.clone()).is_err() {
        if pending.len() == 64 {
            pending.pop_front();
        }
        pending.push_back(event);
    }
}

pub(crate) fn retry_reaction_events(
    events: &async_channel::Sender<CallEvent>,
    pending: &mut VecDeque<CallEvent>,
) {
    while let Some(event) = pending.front().cloned() {
        if events.try_send(event).is_err() {
            break;
        }
        pending.pop_front();
    }
}

pub(crate) fn retain_current_reactions(
    pending: &mut VecDeque<CallEvent>,
    update: &crate::types::group_call::GroupCallUpdate,
) {
    pending.retain(|held| {
        matches!(held, CallEvent::Reaction { device, pid, .. }
        if update.participants.iter()
            .any(|p| {
                p.state.as_deref() != Some("disconnected")
                    && p.devices.iter().any(|d| {
                        &d.jid == device
                            && (pid.is_none()
                                || d.pid == *pid
                                || (d.pid.is_none() && p.is_connected()))
                    })
            }))
    });
}
