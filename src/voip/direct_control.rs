//! Signaling controls shared by native and injected direct-call hosts.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use wacore::stanza::call::{TerminateParams, build_mute_v2, build_reject, build_terminate};
use wacore::stanza::group_call::{build_active_group_accept, build_active_group_preaccept};
use wacore::types::call::{CallAction, IncomingCall};
use wacore::voip_control::CallDirection;
use wacore::voip_control::registry::CallRegistry;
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

/// Tell the device that answered an outgoing direct call our microphone state, once its media is
/// up. Without it a callee shows this side as open until the caller happens to toggle mute, and a
/// caller that muted while the call rang never says so.
///
/// Runs under the call's answer-transition lane, the one `CallHandle::set_muted` holds across its
/// own commit and send, and reads the mute flag only once it holds the lane. So an announcement
/// racing a `set_muted` either goes first and is followed by the newer state, or goes second and
/// repeats it: an older state can never land after a newer one.
pub(crate) async fn announce_initial_mute(
    host: Arc<dyn DirectCallHost>,
    call_id: String,
    generation: u64,
    muted: Arc<AtomicBool>,
) {
    let registry = host.call_state().registry();
    // `CallRegistry::accept_direct_if_current` hands the answer's keys to media, which can bring
    // media up and fire this hook, before it records `answering_device`, and it holds the call's
    // group-transition lock across both. Passing through that lock once waits out an in-flight
    // answer commit. It is released before the answer lane is taken, so the two never nest.
    if let Some(lock) = registry.group_transition_lock(&call_id, generation) {
        drop(lock.lock().await);
    }
    let _transition = host.lock_answer_transition(&call_id).await;
    if registry
        .group_state_if_current(&call_id, generation)
        .is_some()
    {
        return;
    }
    let Some(session) = registry.snapshot_if_current(&call_id, generation) else {
        return;
    };
    if session.direction != CallDirection::Outgoing {
        return;
    }
    let Some(target) = session.answering_device else {
        return;
    };
    let state = muted.load(Ordering::Relaxed);
    if let Err(error) = announce_muted_locked(
        &*host,
        &call_id,
        &target,
        &session.call_creator,
        generation,
        state,
    )
    .await
    {
        log::warn!("call: failed to announce the initial mute state for {call_id}: {error}");
    }
}

pub(crate) async fn terminate(
    host: &dyn DirectCallHost,
    call_id: &str,
    peer: &Jid,
    call_creator: &Jid,
) -> Result<(), CallError> {
    let epoch = host.call_state().epoch();
    let pinned = host.call_state().registry().generation_of(call_id);
    let _teardown = pinned.map(|generation| DirectTeardown::new(host, call_id, generation));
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
    let _teardown = generation.map(|generation| DirectTeardown::new(host, call_id, generation));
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

pub(crate) struct DirectTeardown<'a> {
    host: &'a dyn DirectCallHost,
    call_id: &'a str,
    generation: u64,
    armed: bool,
}

impl<'a> DirectTeardown<'a> {
    pub(crate) fn new(host: &'a dyn DirectCallHost, call_id: &'a str, generation: u64) -> Self {
        Self {
            host,
            call_id,
            generation,
            armed: true,
        }
    }

    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for DirectTeardown<'_> {
    fn drop(&mut self) {
        if self.armed {
            super::direct::terminate_local_if_current(self.host, self.call_id, self.generation);
        }
    }
}

/// Settles an in-flight terminal send for one ringing token when dropped at the
/// end of the send. A failed or cancelled write may already have been handed to
/// the transport, so settling never resurrects the offer.
struct TerminalSendGuard<'a> {
    registry: Arc<CallRegistry>,
    call_id: &'a str,
    token: u64,
}

impl<'a> TerminalSendGuard<'a> {
    fn new(host: &'a dyn DirectCallHost, call_id: &'a str, token: u64) -> Self {
        Self {
            registry: host.call_registry(),
            call_id,
            token,
        }
    }
}

impl Drop for TerminalSendGuard<'_> {
    fn drop(&mut self) {
        self.registry
            .settle_terminal_ringing_offer(self.call_id, self.token);
    }
}

pub(super) fn answer_terminate(
    host: &dyn DirectCallHost,
    call_id: &str,
    peer: &Jid,
    creator: &Jid,
) -> wacore_binary::Node {
    build_terminate(&TerminateParams {
        call_id,
        to: peer,
        id: Some(&host.generate_request_id()),
        call_creator: creator,
        reason: None,
    })
}

pub(super) enum Abandoned<'a> {
    Unregistered,
    Answer(u64),
    LocalAnswer(u64),
    Lobby(&'a Arc<super::direct::announcements::Announcement>),
}

pub(super) async fn terminate_abandoned(
    host: &dyn DirectCallHost,
    call_id: &str,
    peer: &Jid,
    creator: &Jid,
    epoch: u64,
    owner: Abandoned<'_>,
) {
    let lane = host.lock_answer_transition(call_id).await;
    terminate_abandoned_locked(host, call_id, peer, creator, epoch, owner, lane).await;
}

pub(super) async fn leave_group_locked(
    host: &dyn DirectCallHost,
    call_id: &str,
    creator: &Jid,
    epoch: u64,
    lane: async_lock::MutexGuardArc<()>,
) {
    let target = Jid::new(call_id, wacore_binary::Server::Call);
    terminate_abandoned_locked(
        host,
        call_id,
        &target,
        creator,
        epoch,
        Abandoned::Unregistered,
        lane,
    )
    .await;
}

async fn terminate_abandoned_locked(
    host: &dyn DirectCallHost,
    call_id: &str,
    peer: &Jid,
    creator: &Jid,
    epoch: u64,
    owner: Abandoned<'_>,
    mut lane: async_lock::MutexGuardArc<()>,
) {
    use wacore::voip_control::registry::GroupLeaveAdmission;
    let state = host.call_state();
    let registry = host.call_registry();
    let mut check_join = matches!(owner, Abandoned::Unregistered);
    let token = loop {
        if state.ensure_epoch(epoch).is_err() {
            return;
        }
        let generation = match owner {
            Abandoned::Unregistered => None,
            Abandoned::Answer(generation) | Abandoned::LocalAnswer(generation)
                if peer.server != wacore_binary::Server::Call =>
            {
                if registry.remove_if_current(call_id, generation) {
                    super::facade::send_answer_terminate(host, call_id, peer, creator).await;
                }
                return;
            }
            Abandoned::Answer(generation) | Abandoned::LocalAnswer(generation) => Some(generation),
            Abandoned::Lobby(entry) => {
                if !state
                    .voice_chats
                    .get(call_id, creator, epoch)
                    .is_some_and(|current| Arc::ptr_eq(&current, entry))
                {
                    return;
                }
                None
            }
        };
        // Until the ACK identifies a link join it could own this ID. Never wait
        // for its publication while holding the very transition it needs.
        let join = if check_join {
            let Some(guard) = state.pending_call_link_join_lane.try_lock() else {
                let transition = Arc::clone(async_lock::MutexGuardArc::source(&lane));
                drop(lane);
                drop(state.pending_call_link_join_lane.lock().await);
                lane = transition.lock_arc().await;
                continue;
            };
            Some(guard)
        } else {
            None
        };
        let admission = registry.claim_group_leave(call_id, generation);
        drop(join);
        match admission {
            GroupLeaveAdmission::Reserved(token) => break token,
            GroupLeaveAdmission::Superseded => return,
            GroupLeaveAdmission::Wait(space) => {
                let changed = match owner {
                    Abandoned::Answer(generation) | Abandoned::LocalAnswer(generation) => {
                        let Some(changed) = registry.listen_group_update(call_id, generation)
                        else {
                            return;
                        };
                        changed
                    }
                    Abandoned::Lobby(entry) => {
                        // The announcement and the registry have separate locks. Subscribe
                        // before rechecking so a remote end cannot strand this call's lane.
                        let ended = entry.ended.listen();
                        if !state
                            .voice_chats
                            .get(call_id, creator, epoch)
                            .is_some_and(|current| Arc::ptr_eq(&current, entry))
                        {
                            return;
                        }
                        ended
                    }
                    Abandoned::Unregistered => registry.listen_registration(),
                };
                let registration =
                    matches!(owner, Abandoned::Lobby(_)).then(|| registry.listen_registration());
                let transition = Arc::clone(async_lock::MutexGuardArc::source(&lane));
                drop(lane);
                let waiting = futures::future::select(space, changed);
                if let Some(registration) = registration {
                    futures::future::select(waiting, registration).await;
                } else {
                    waiting.await;
                }
                lane = transition.lock_arc().await;
                check_join = true;
            }
        }
    };
    let reservation = super::direct::GroupLeave {
        registry,
        id: call_id.to_owned(),
        token,
        epoch,
        delivery: match owner {
            Abandoned::LocalAnswer(_) => super::direct::LeaveDelivery::LocalOnlyOnCancel,
            Abandoned::Answer(_) | Abandoned::Lobby(_) | Abandoned::Unregistered => {
                super::direct::LeaveDelivery::Required
            }
        },
    };
    let node = answer_terminate(host, call_id, peer, creator);
    if !reservation.is_required() {
        drop(lane);
        if let Err(error) = host.send_group_leave(node, reservation).await {
            log::warn!("group leave failed: {error}");
        }
        return;
    }
    match wacore::runtime::timeout(
        &*host.runtime(),
        super::group_control::CALL_SERVICE_REQUEST_TIMEOUT,
        host.send_group_leave(node, reservation),
    )
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => log::warn!("group leave failed: {error}"),
        Err(_) => log::warn!("group leave timed out"),
    }
}

async fn finish_direct_offer(
    host: &dyn DirectCallHost,
    call_id: &str,
    generation: u64,
    build: impl FnOnce(&str) -> wacore_binary::Node,
) -> Result<(), CallError> {
    let epoch = host.call_state().epoch();
    let _transition = host.lock_answer_transition(call_id).await;
    host.call_state().ensure_epoch(epoch)?;
    // A same-ID redelivery of a call this device already answered gets a fresh ringing
    // token, so the token check below would pass. The registered call is the authority:
    // never signal a pending-offer ending for it. Drop only this token so a later peer
    // terminate cannot report the answered call as missed.
    if host.call_registry().generation_of(call_id).is_some() {
        let _ = host
            .call_registry()
            .take_current_ringing_offer(call_id, generation);
        return Err(CallError::CallEndedDuringSetup);
    }
    let stanza = build(&host.generate_request_id());
    // Consume before the send so a peer terminate during the write cannot report a missed call.
    // The terminal marker blocks same-ID admission until the send settles.
    if !host
        .call_registry()
        .take_current_ringing_offer_for_terminal(call_id, generation)
    {
        return Err(CallError::CallEndedDuringSetup);
    }
    let _terminal = TerminalSendGuard::new(host, call_id, generation);
    host.send_node(stanza).await
}

pub(crate) async fn timeout(
    host: &dyn DirectCallHost,
    incoming: &IncomingCall,
) -> Result<(), CallError> {
    let CallAction::Offer {
        call_id,
        call_creator,
        group_jid,
        ..
    } = &incoming.action
    else {
        return Err(CallError::NotAnOffer);
    };
    if incoming.group.is_some() || group_jid.is_some() {
        return Err(CallError::Media("timeout requires a direct offer"));
    }
    if call_id.is_empty() {
        return Err(CallError::EmptyCallId);
    }
    let generation = incoming
        .ringing_generation()
        .ok_or(CallError::CallEndedDuringSetup)?;
    if host
        .call_registry()
        .is_group_call_if_current(call_id, generation)
    {
        return Err(CallError::Media("timeout requires a direct offer"));
    }
    finish_direct_offer(host, call_id, generation, |id| {
        build_terminate(&TerminateParams {
            call_id,
            to: &incoming.from,
            id: Some(id),
            call_creator,
            reason: Some("timeout"),
        })
    })
    .await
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
    let build = |id: &str| build_reject(call_id, peer, call_creator, id);
    if direct_offer && let Some(generation) = ringing_generation {
        return finish_direct_offer(host, call_id, generation, build).await;
    }
    let stanza = build(&host.generate_request_id());
    let registry = host.call_registry();
    if let Some(generation) = ringing_generation {
        if !registry.reject_ringing_if_current(call_id, generation) {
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
    let media = wacore::types::call::CallMedia::from_is_video(*is_video);
    let node = if accept {
        build_active_group_accept(call_id, call_creator, &id, media)
    } else {
        build_active_group_preaccept(call_id, call_creator, &id, media)
    }
    .map_err(|error| CallError::Response(error.to_string()))?;
    host.send_node(node).await?;
    if registry.ringing_group_generation(call_id, call_creator) != Some(generation) {
        return Err(CallError::CallEndedDuringSetup);
    }
    Ok(())
}
