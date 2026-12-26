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

/// Prune buffered reactions to the sessions the roster still names.
///
/// A reaction is latest-state for one media session, and a PID is that
/// session's name in a group roster: the registry replaces a device's
/// receiver when its PID changes, and admits a device only as connected
/// with a PID. A direct reaction buffered across promotion carries no PID;
/// the roster that admits its device adopts the seeded direct receiver
/// under that PID, so that roster -- and only that roster -- binds the
/// reaction to it. Left unbound, it would survive every later PID change
/// and be delivered for a session that no longer exists; bound to a PID
/// merely advertised by a non-connected entry, it would label the fresh
/// receiver a later admission creates. A roster naming the device without
/// admitting it drops the direct receiver, so the unbound reaction is
/// pruned with it. Once bound, only that PID keeps it, except that a
/// connected roster entry omitting PIDs names no replacement session and
/// so retires nothing.
pub(crate) fn retain_current_reactions(
    pending: &mut VecDeque<CallEvent>,
    update: &crate::types::group_call::GroupCallUpdate,
) {
    pending.retain_mut(|held| {
        let CallEvent::Reaction { device, pid, .. } = held else {
            return false;
        };
        let Some((participant, roster_device)) = update
            .participants
            .iter()
            .filter(|p| p.state.as_deref() != Some("disconnected"))
            .find_map(|p| p.devices.iter().find(|d| &d.jid == device).map(|d| (p, d)))
        else {
            return false;
        };
        match (*pid, roster_device.pid) {
            (None, Some(adopted)) if participant.is_connected() => {
                *pid = Some(adopted);
                true
            }
            (None, _) => false,
            (Some(held_pid), Some(roster_pid)) => held_pid == roster_pid,
            (Some(_), None) => participant.is_connected(),
        }
    });
}

#[cfg(test)]
mod tests {
    use wacore_binary::{Jid, Server};

    use super::*;
    use crate::types::group_call::{GroupCallDevice, GroupCallParticipant, GroupCallUpdate};

    fn device(user: &str) -> Jid {
        Jid::new(user, Server::Lid).with_device(1)
    }

    fn reaction(user: &str, pid: Option<u32>, emoji: &str) -> CallEvent {
        CallEvent::Reaction {
            participant: Jid::new(user, Server::Lid),
            device: device(user),
            pid,
            emoji: Some(emoji.to_string()),
            removed: false,
        }
    }

    fn roster(state: &str, user: &str, pid: Option<u32>) -> GroupCallUpdate {
        GroupCallUpdate {
            call_id: "CALL".to_string(),
            call_creator: device("100001"),
            group_jid: None,
            transaction_id: 1,
            media: "audio".to_string(),
            connected_limit: 32,
            joinable: true,
            av_upgradable: true,
            rekey_requested: false,
            participants: vec![GroupCallParticipant {
                jid: Jid::new(user, Server::Lid),
                pn: None,
                state: Some(state.to_string()),
                participant_type: None,
                error: None,
                devices: vec![GroupCallDevice {
                    jid: device(user),
                    platform: None,
                    pid,
                    capability_version: None,
                    capability: Vec::new(),
                }],
            }],
            relay: None,
        }
    }

    fn held_pid(pending: &VecDeque<CallEvent>) -> Option<Option<u32>> {
        match pending.front() {
            Some(CallEvent::Reaction { pid, .. }) => Some(*pid),
            _ => None,
        }
    }

    #[test]
    fn buffered_direct_reaction_binds_to_promoted_pid_and_dies_with_it() {
        let (events, rx) = async_channel::bounded(1);
        events.try_send(CallEvent::MediaConnected).expect("fill");
        let mut pending = VecDeque::new();
        publish_reaction_event(&events, &mut pending, reaction("200002", None, "👍"));
        assert_eq!(pending.len(), 1);

        // Promotion names the peer's group PID; the buffered direct reaction
        // adopts it, and repeating that roster keeps it.
        retain_current_reactions(&mut pending, &roster("connected", "200002", Some(7)));
        assert_eq!(held_pid(&pending), Some(Some(7)));
        retain_current_reactions(&mut pending, &roster("connected", "200002", Some(7)));
        assert_eq!(held_pid(&pending), Some(Some(7)));

        // A later PID is a replacement session: the reaction from the retired
        // one is pruned instead of delivered after the replacement roster,
        // and repeating the replacement roster cannot resurrect it.
        retain_current_reactions(&mut pending, &roster("connected", "200002", Some(9)));
        assert!(pending.is_empty());
        retain_current_reactions(&mut pending, &roster("connected", "200002", Some(9)));
        assert!(pending.is_empty());
        drop(rx);
    }

    #[test]
    fn unbound_reaction_dies_with_a_roster_that_does_not_admit_its_device() {
        // Connected without a PID (call-link ack roster): the registry drops
        // the seeded direct receiver, and the PID a completion roster adds
        // later names a fresh receiver, not the direct session.
        let mut pending = VecDeque::from([reaction("200002", None, "👍")]);
        retain_current_reactions(&mut pending, &roster("connected", "200002", None));
        assert!(pending.is_empty());
        retain_current_reactions(&mut pending, &roster("connected", "200002", Some(7)));
        assert!(pending.is_empty());

        // An invited entry advertising a PID does not adopt the direct
        // receiver either; binding to that PID would label the fresh
        // receiver created when the device later connects under it.
        let mut pending = VecDeque::from([reaction("200002", None, "👍")]);
        retain_current_reactions(&mut pending, &roster("invited", "200002", Some(7)));
        assert!(pending.is_empty());
        retain_current_reactions(&mut pending, &roster("connected", "200002", Some(7)));
        assert!(pending.is_empty());
    }

    #[test]
    fn bound_reaction_survives_only_a_connected_pidless_roster() {
        let mut pending = VecDeque::from([reaction("200002", Some(7), "👍")]);
        retain_current_reactions(&mut pending, &roster("connected", "200002", None));
        assert_eq!(held_pid(&pending), Some(Some(7)));
        retain_current_reactions(&mut pending, &roster("connected", "200002", Some(7)));
        assert_eq!(held_pid(&pending), Some(Some(7)));

        // Pidless and no longer connected names no live session for the bound
        // PID, so the buffered reaction is retired with it.
        retain_current_reactions(&mut pending, &roster("invited", "200002", None));
        assert!(pending.is_empty());

        // Disconnecting prunes even though the PID still matches.
        let mut pending = VecDeque::from([reaction("200002", Some(7), "👍")]);
        retain_current_reactions(&mut pending, &roster("disconnected", "200002", Some(7)));
        assert!(pending.is_empty());
    }

    #[test]
    fn reaction_for_a_device_the_roster_no_longer_names_is_pruned() {
        let mut pending = VecDeque::from([
            reaction("200002", None, "👍"),
            reaction("300003", Some(4), "❤️"),
        ]);
        retain_current_reactions(&mut pending, &roster("connected", "300003", Some(4)));
        assert_eq!(pending.len(), 1);
        assert_eq!(held_pid(&pending), Some(Some(4)));
    }

    #[test]
    fn publish_coalesces_per_device_and_retry_delivers_the_latest() {
        let (events, rx) = async_channel::bounded(1);
        events.try_send(CallEvent::MediaConnected).expect("fill");
        let mut pending = VecDeque::new();
        publish_reaction_event(&events, &mut pending, reaction("200002", None, "👍"));
        publish_reaction_event(&events, &mut pending, reaction("300003", Some(4), "❤️"));
        // The same device reacting again replaces its buffered state instead
        // of queueing a second, stale delivery behind it.
        publish_reaction_event(&events, &mut pending, reaction("200002", Some(7), "🎉"));
        assert_eq!(pending.len(), 2);

        assert!(matches!(rx.try_recv(), Ok(CallEvent::MediaConnected)));
        retry_reaction_events(&events, &mut pending);
        assert!(matches!(
            rx.try_recv(),
            Ok(CallEvent::Reaction { pid: Some(4), .. })
        ));
        retry_reaction_events(&events, &mut pending);
        assert!(matches!(
            rx.try_recv(),
            Ok(CallEvent::Reaction {
                pid: Some(7),
                emoji: Some(emoji),
                ..
            }) if emoji == "🎉"
        ));
        assert!(pending.is_empty());
    }

    #[test]
    fn buffered_reactions_are_capped_at_sixty_four_devices() {
        let (events, _rx) = async_channel::bounded(1);
        events.try_send(CallEvent::MediaConnected).expect("fill");
        let mut pending = VecDeque::new();
        for n in 0..65 {
            publish_reaction_event(
                &events,
                &mut pending,
                reaction(&format!("{}", 200_000 + n), None, "👍"),
            );
        }
        assert_eq!(pending.len(), 64);
        // The oldest device was evicted; the newest is still buffered.
        assert!(matches!(
            pending.front(),
            Some(CallEvent::Reaction {
                device: held_device,
                ..
            }) if *held_device == device("200001")
        ));
        assert!(matches!(
            pending.back(),
            Some(CallEvent::Reaction {
                device: held_device,
                ..
            }) if *held_device == device("200064")
        ));
    }
}
