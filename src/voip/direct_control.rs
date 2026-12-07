//! Signaling controls shared by native and injected direct-call hosts.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use wacore::stanza::call::{TerminateParams, build_mute_v2, build_terminate};
use wacore::voip_control::CallDirection;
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
