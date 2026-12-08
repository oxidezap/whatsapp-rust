//! Signaling controls shared by native and injected direct-call hosts.

use wacore::stanza::call::{TerminateParams, build_mute_v2, build_reject, build_terminate};
use wacore::stanza::group_call::{build_active_group_accept, build_active_group_preaccept};
use wacore::types::call::{CallAction, IncomingCall};
use wacore_binary::Jid;

use super::direct::DirectCallHost;
use crate::client::{CallError, voip::TerminateDelivery};

pub(crate) async fn announce_muted_locked(
    host: &dyn DirectCallHost,
    call_id: &str,
    peer: &Jid,
    call_creator: &Jid,
    generation: u64,
    muted: bool,
) -> Result<(), CallError> {
    if host.call_state().registry().generation_of(call_id) != Some(generation) {
        return Err(CallError::Media("call is no longer active"));
    }
    if call_id.is_empty() {
        return Err(CallError::EmptyCallId);
    }
    host.send_node(build_mute_v2(
        call_id,
        peer,
        call_creator,
        &host.generate_request_id(),
        muted,
    ))
    .await
}

pub(crate) async fn terminate(
    host: &dyn DirectCallHost,
    call_id: &str,
    peer: &Jid,
    call_creator: &Jid,
) -> Result<(), CallError> {
    let epoch = host.call_state().epoch();
    let pinned = host.call_state().registry().generation_of(call_id);
    let _teardown = pinned.map(|generation| DirectTeardown {
        host,
        call_id,
        generation,
    });
    let _transition = host.lock_answer_transition(call_id).await;
    host.call_state().ensure_epoch(epoch)?;
    if host.call_state().registry().generation_of(call_id) != pinned {
        return Err(CallError::Media("call is no longer active"));
    }
    terminate_inner(
        host,
        call_id,
        std::slice::from_ref(peer),
        call_creator,
        pinned,
    )
    .await
    .1
}

pub(crate) async fn terminate_for_generation(
    host: &dyn DirectCallHost,
    call_id: &str,
    peers: &[Jid],
    call_creator: &Jid,
    generation: u64,
) -> TerminateDelivery {
    let (notified, result) =
        terminate_inner(host, call_id, peers, call_creator, Some(generation)).await;
    TerminateDelivery {
        notified,
        failure: result.err(),
    }
}

pub(crate) async fn terminate_inner(
    host: &dyn DirectCallHost,
    call_id: &str,
    peers: &[Jid],
    call_creator: &Jid,
    generation: Option<u64>,
) -> (usize, Result<(), CallError>) {
    let epoch = host.call_state().epoch();
    let _teardown = generation.map(|generation| DirectTeardown {
        host,
        call_id,
        generation,
    });
    if call_id.is_empty() {
        return (0, Err(CallError::EmptyCallId));
    }
    let mut notified = 0;
    let mut failure = None;
    for peer in peers {
        if let Err(error) = host.call_state().ensure_epoch(epoch) {
            if failure.is_none() {
                failure = Some(error);
            }
            break;
        }
        let id = host.generate_request_id();
        let stanza = build_terminate(&TerminateParams {
            call_id,
            to: peer,
            id: Some(&id),
            call_creator,
            reason: None,
        });
        match host.send_node(stanza).await {
            Ok(()) => notified += 1,
            Err(error) if failure.is_none() => failure = Some(error),
            Err(_) => {}
        }
    }
    (notified, failure.map_or(Ok(()), Err))
}

struct DirectTeardown<'a> {
    host: &'a dyn DirectCallHost,
    call_id: &'a str,
    generation: u64,
}

impl Drop for DirectTeardown<'_> {
    fn drop(&mut self) {
        super::direct::terminate_local_if_current(self.host, self.call_id, self.generation);
    }
}

/// Decline a call. A retained offer (`ringing_generation`) is declined only while it is still the
/// ringing generation; without one, whatever rings under the call id is dropped.
pub(crate) async fn reject(
    host: &dyn DirectCallHost,
    call_id: &str,
    peer: &Jid,
    call_creator: &Jid,
    ringing_generation: Option<u64>,
    direct_offer: bool,
) -> Result<(), CallError> {
    if call_id.is_empty() {
        return Err(CallError::EmptyCallId);
    }
    let _transition = if direct_offer && ringing_generation.is_some() {
        let epoch = host.call_state().epoch();
        let lane = host.lock_answer_transition(call_id).await;
        host.call_state().ensure_epoch(epoch)?;
        Some(lane)
    } else {
        None
    };
    let id = host.generate_request_id();
    let stanza = build_reject(call_id, peer, call_creator, &id);
    // Consume the ringing flag BEFORE the async send: a caller <terminate> processed while we await
    // the send would otherwise hit take_ringing first and surface a phantom missed call for a call
    // we already declined (WA Web deletes it from _ringingCalls on reject). No-op if never ringing.
    let registry = host.call_registry();
    if let Some(generation) = ringing_generation {
        let removed = if direct_offer {
            registry.take_current_ringing_offer(call_id, generation)
        } else {
            registry.reject_ringing_if_current(call_id, generation)
        };
        if !removed {
            return Err(CallError::CallEndedDuringSetup);
        }
    } else {
        let generation = registry.ringing_group_generation(call_id, call_creator);
        registry.take_ringing(call_id);
        if let Some(generation) = generation {
            registry.remove_if_current(call_id, generation);
        }
    }
    host.send_node(stanza).await
}

/// Send the eager `<preaccept>` (or, with `accept`, the early call-scoped `<accept>`) for a
/// retained active group invitation. The offer keeps ringing so a later media accept attaches to
/// the same generation.
pub(crate) async fn answer_group_invite(
    host: &dyn DirectCallHost,
    incoming: &IncomingCall,
    accept: bool,
) -> Result<(), CallError> {
    let CallAction::Offer {
        call_id,
        call_creator,
        is_video,
        ..
    } = &incoming.action
    else {
        return Err(CallError::NotAnOffer);
    };
    if incoming.group.is_none() {
        return Err(CallError::Media("offer is not an active group invitation"));
    }
    let registry = host.call_registry();
    let Some(retained_generation) = incoming.ringing_generation() else {
        return Err(CallError::CallEndedDuringSetup);
    };
    let generation = registry
        .ringing_group_generation(call_id, call_creator)
        .ok_or(CallError::CallEndedDuringSetup)?;
    if generation != retained_generation {
        return Err(CallError::CallEndedDuringSetup);
    }
    // The same check the media accept makes, against the same current roster: the answer states
    // a media mode, and the offer's signaling and roster must agree on which one. A newer roster
    // for this ringing generation can correct the one the offer carried.
    let group = registry
        .group_state_if_current(call_id, generation)
        .and_then(|state| state.snapshot().cloned())
        .ok_or(CallError::CallEndedDuringSetup)?;
    if (group.media == "video") != *is_video {
        return Err(CallError::Response(
            "group offer signaling and roster media modes differ".to_string(),
        ));
    }
    let id = host.generate_request_id();
    let node = if accept {
        build_active_group_accept(call_id, call_creator, &id, *is_video)
    } else {
        build_active_group_preaccept(call_id, call_creator, &id, *is_video)
    }
    .map_err(|error| CallError::Response(error.to_string()))?;
    host.send_node(node).await?;
    if registry.ringing_group_generation(call_id, call_creator) != Some(generation) {
        return Err(CallError::CallEndedDuringSetup);
    }
    Ok(())
}
