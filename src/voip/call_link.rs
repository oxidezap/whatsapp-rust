//! Call links over any call host: create, preview and join, including admission state that can
//! race the join request's ACK.

use std::sync::Arc;

use wacore::stanza::group_call::{
    build_call_link_create, build_call_link_join_with_capability, build_call_link_query,
    parse_call_link_create_ack, parse_call_link_join_ack, parse_call_link_query_ack,
};
use wacore::types::group_call::{CallLink, CallLinkJoin, CallLinkMedia, CallLinkPreview};
use wacore::voip_control::{CallPhase, CallSession, MediaAudioFormat as AudioFormat};
use wacore_binary::{Jid, Server};

use super::direct::DirectCallHost;
use super::group_control::{GroupControl, execute_call_service_request};
use crate::client::CallError;

pub(crate) struct CallLinkRegistrationGuard {
    client: std::sync::Weak<dyn DirectCallHost>,
    registry: Arc<wacore::voip_control::registry::CallRegistry>,
    call_id: String,
    call_creator: Jid,
    generation: u64,
    armed: bool,
}

pub(crate) struct CallLinkJoinRegistration {
    pub(crate) join: CallLinkJoin,
    pub(crate) generation: u64,
}

impl CallLinkRegistrationGuard {
    pub(crate) fn new(
        client: &Arc<dyn DirectCallHost>,
        registry: Arc<wacore::voip_control::registry::CallRegistry>,
        call_id: &str,
        call_creator: Jid,
        generation: u64,
    ) -> Self {
        Self {
            client: Arc::downgrade(client),
            registry,
            call_id: call_id.to_string(),
            call_creator,
            generation,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CallLinkRegistrationGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Some(client) = self.client.upgrade() else {
            self.registry
                .remove_if_current(&self.call_id, self.generation);
            return;
        };
        let registry = self.registry.clone();
        let call_id = self.call_id.clone();
        let call_creator = self.call_creator.clone();
        let generation = self.generation;
        let runtime = client.runtime();
        runtime
            .spawn(Box::pin(async move {
                // A cancelled admitted join is still live on the call service. Claim this exact
                // generation under the replacement lane before deciding whether a wire terminate
                // is required; waiting-room cancellation remains local-only. The state's own
                // lane, not the host-overridable one, so registration and terminal ingress
                // serialize against this cleanup.
                let _transition = client.call_state().transition(&call_id).lock_arc().await;
                let Some(phase) = registry.remove_if_current_with_phase(&call_id, generation)
                else {
                    return;
                };
                if phase == CallPhase::WaitingRoom {
                    return;
                }
                leave_admitted_call(&*client, &call_id, &call_creator).await;
            }))
            .detach();
    }
}

/// Send the terminate that leaves an admitted call-link call. Callers hold the call-id lane so a
/// replacement cannot register in between; the deadline keeps a stalled write from holding it.
async fn leave_admitted_call(client: &dyn DirectCallHost, call_id: &str, call_creator: &Jid) {
    let target = Jid::new(call_id, Server::Call);
    let leaving =
        crate::voip::facade::send_answer_terminate(client, call_id, &target, call_creator);
    if wacore::runtime::timeout(
        &*client.runtime(),
        super::group_control::CALL_SERVICE_REQUEST_TIMEOUT,
        leaving,
    )
    .await
    .is_err()
    {
        log::warn!("voip: terminate for abandoned call-link join {call_id} did not complete");
    }
}

/// Leaves an admitted call-link join that never reached registration. Once the ACK admits us, the
/// call service counts this device as joined whatever happens locally, so a join that fails or is
/// cancelled before its generation exists still owes the server a terminate. Registration hands
/// cleanup over to [`CallLinkRegistrationGuard`].
struct AdmittedJoinCleanup {
    client: std::sync::Weak<dyn DirectCallHost>,
    call_id: String,
    call_creator: Jid,
    admitted: bool,
    /// The connection the join was admitted on; a later one never heard of this call.
    epoch: u64,
}

impl AdmittedJoinCleanup {
    fn new(client: &Arc<dyn DirectCallHost>, join: &CallLinkJoin, epoch: u64) -> Self {
        Self {
            client: Arc::downgrade(client),
            call_id: join.call_id.clone(),
            call_creator: join.call_creator.clone(),
            admitted: !join.in_waiting_room,
            epoch,
        }
    }

    fn track(&mut self, join: &CallLinkJoin) {
        self.call_id.clone_from(&join.call_id);
        self.call_creator.clone_from(&join.call_creator);
        self.admitted = !join.in_waiting_room;
    }

    fn disarm(&mut self) {
        self.admitted = false;
    }
}

impl Drop for AdmittedJoinCleanup {
    fn drop(&mut self) {
        if !self.admitted {
            return;
        }
        let Some(client) = self.client.upgrade() else {
            return;
        };
        let call_id = std::mem::take(&mut self.call_id);
        let call_creator = self.call_creator.clone();
        let epoch = self.epoch;
        client
            .runtime()
            .spawn(Box::pin(async move {
                // Under the call-id lane, a generation that now exists belongs to a later join
                // or offer for the same call; leaving would end that one too. Same lane as
                // call-link registration.
                let _transition = client.call_state().transition(&call_id).lock_arc().await;
                if client.call_state().ensure_epoch(epoch).is_err()
                    || client.call_registry().generation_of(&call_id).is_some()
                {
                    return;
                }
                leave_admitted_call(&*client, &call_id, &call_creator).await;
            }))
            .detach();
    }
}

/// Create a reusable audio or video call link.
pub(crate) async fn create(
    client: &dyn DirectCallHost,
    media: CallLinkMedia,
) -> Result<CallLink, CallError> {
    let request_id = client.generate_request_id();
    let request = build_call_link_create(media, &request_id)
        .map_err(|error| CallError::Response(error.to_string()))?;
    let link =
        execute_call_service_request(client, &request_id, request, parse_call_link_create_ack)
            .await?;
    if link.media != media {
        return Err(CallError::Response(
            "call-link creation changed the requested media mode".to_string(),
        ));
    }
    Ok(link)
}

/// Inspect a call link without joining it.
pub(crate) async fn preview(
    client: &dyn DirectCallHost,
    token_or_url: &str,
    media: CallLinkMedia,
) -> Result<CallLinkPreview, CallError> {
    let token = normalize_call_link_token(token_or_url, media)?;
    let request_id = client.generate_request_id();
    let request = build_call_link_query(&token, media, &request_id)
        .map_err(|error| CallError::Response(error.to_string()))?;
    let preview =
        execute_call_service_request(client, &request_id, request, parse_call_link_query_ack)
            .await?;
    if preview.token != token || preview.media != media {
        return Err(CallError::Response(
            "call-link preview changed the requested link identity".to_string(),
        ));
    }
    Ok(preview)
}

pub(crate) async fn join_registration(
    client: &Arc<dyn DirectCallHost>,
    token_or_url: &str,
    media: CallLinkMedia,
    audio_format: AudioFormat,
) -> Result<CallLinkJoinRegistration, CallError> {
    // Before the ACK arrives, creator-authenticated admission traffic has no trusted call id
    // to associate with this request. Keep one such request active at a time so bounded-buffer
    // saturation can fail only its owning join; other joins wait here and start with clean
    // staging state.
    let pending_join_lane = client.call_state().pending_call_link_join_lane.lock().await;
    // A disconnect clears the registry but cannot recall an ACK already delivered to this task.
    // Registration is fenced on the connection the join started on.
    let epoch = client.call_state().epoch();
    let own_lid = client.own_lid().ok_or(CallError::Media("no own LID"))?;
    let token = normalize_call_link_token(token_or_url, media)?;
    let capability = crate::voip::facade::offer_capability(
        match media {
            CallLinkMedia::Video => wacore::types::call::CallMedia::Video,
            CallLinkMedia::Audio => wacore::types::call::CallMedia::Audio,
        },
        audio_format,
    );
    let pending_join = client.call_state().begin_call_link_join_for(media);
    let mut join = execute_call_link_join_request(client, &token, media, capability, epoch).await?;
    if join.call_id.is_empty() {
        return Err(CallError::EmptyCallId);
    }
    let mut admitted_cleanup = AdmittedJoinCleanup::new(client, &join, epoch);
    if join.media != media {
        return Err(CallError::Response(
            "call-link response changed the requested media mode".to_string(),
        ));
    }
    if client
        .call_state()
        .prepare_pending_call_link_join_retry(&join.call_id)
    {
        let first_call_id = join.call_id.clone();
        let first_call_creator = join.call_creator.clone();
        // The first ACK may have reached this task across a reconnect: the refresh belongs to the
        // connection the join started on, never to its replacement.
        client.call_state().ensure_epoch(epoch)?;
        let refreshed =
            execute_call_link_join_request(client, &token, media, capability, epoch).await?;
        if refreshed.media != media
            || refreshed.call_id != first_call_id
            || refreshed.call_creator != first_call_creator
        {
            // The refresh may have admitted this device to the call it names; leave that one too.
            // The first ACK's guard stays as it was, and a same-id refresh adds nothing when that
            // guard already leaves the call.
            let _refreshed_cleanup = (refreshed.call_id != first_call_id
                || !admitted_cleanup.admitted)
                .then(|| AdmittedJoinCleanup::new(client, &refreshed, epoch));
            return Err(CallError::Response(
                "call-link identity changed while refreshing admission state".to_string(),
            ));
        }
        join = refreshed;
        admitted_cleanup.track(&join);
    }

    let mut session = CallSession::new_outgoing(
        &join.call_id,
        Jid::new(&join.call_id, Server::Call),
        join.call_creator.clone(),
    );
    session.audio_format = Some(audio_format);
    session.media = match media {
        CallLinkMedia::Video => wacore::types::call::CallMedia::Video,
        CallLinkMedia::Audio => wacore::types::call::CallMedia::Audio,
    };
    session.group = join.group.clone();
    let _ = session.transition_to(CallPhase::Calling);
    let _ = session.transition_to(if join.in_waiting_room {
        CallPhase::WaitingRoom
    } else {
        CallPhase::Connecting
    });
    let registry = client.call_registry();
    let generation = client
        .call_state()
        .register_call_link_session_in_epoch(
            session,
            join.waiting_room.clone(),
            media,
            &token,
            Some(epoch),
        )
        .await
        .map_err(|_| {
            client
                .call_state()
                .ensure_epoch(epoch)
                .err()
                .unwrap_or_else(|| {
                    CallError::Response("call-link admission snapshot was rejected".to_string())
                })
        })?;
    if let Err(error) = client.call_state().ensure_epoch(epoch) {
        // Only this join's generation, which the new connection knows nothing about.
        registry.remove_if_current(&join.call_id, generation);
        return Err(error);
    }
    // Publication transfers admission controls to the generation-scoped registry. Clear the
    // provisional binding before another serialized unknown-id join starts with a clean buffer.
    drop(pending_join);
    drop(pending_join_lane);
    let mut registration = CallLinkRegistrationGuard::new(
        client,
        registry.clone(),
        &join.call_id,
        join.call_creator.clone(),
        generation,
    );
    admitted_cleanup.disarm();

    if join.in_waiting_room && join.waiting_room.is_none() {
        return Err(CallError::Response(
            "call-link join omitted its waiting-room state".to_string(),
        ));
    }

    registry.set_group_invite_self_device(
        &join.call_id,
        generation,
        wacore::types::group_call::GroupCallDevice::new(own_lid).with_capability(1, capability),
    );
    let rekey_required = join
        .group
        .as_ref()
        .is_some_and(|update| update.rekey_requested);
    let mut still_waiting =
        synchronize_call_link_admission(client, &mut join, generation, rekey_required).await?;
    if still_waiting {
        // Bounded like a call-service request: a stalled write must not keep the join from
        // rechecking admission.
        let heartbeat = wacore::runtime::timeout(
            &*client.runtime(),
            super::group_control::CALL_SERVICE_REQUEST_TIMEOUT,
            GroupControl::new(client).waiting_room_heartbeat(&join.call_id, &join.call_creator),
        )
        .await
        .unwrap_or(Err(CallError::ResponseTimeout));
        // The heartbeat crosses a transport await. Admission may have committed
        // while it was in flight, so re-read the generation before publishing the result or
        // starting a task that now belongs to an admitted call.
        still_waiting =
            synchronize_call_link_admission(client, &mut join, generation, rekey_required).await?;
        if still_waiting {
            heartbeat?;
        }
    }
    if still_waiting {
        GroupControl::new(client).start_waiting_room_heartbeat(
            join.call_id.clone(),
            join.call_creator.clone(),
            generation,
        );
    }

    registration.disarm();
    Ok(CallLinkJoinRegistration { join, generation })
}

pub(crate) async fn synchronize_call_link_admission(
    client: &Arc<dyn DirectCallHost>,
    join: &mut CallLinkJoin,
    generation: u64,
    rekey_required: bool,
) -> Result<bool, CallError> {
    let registry = client.call_registry();
    let transition_lock = registry
        .group_transition_lock(&join.call_id, generation)
        .ok_or(CallError::CallEndedDuringSetup)?;
    let _transition_guard = transition_lock.lock().await;
    let state = registry
        .group_state_if_current(&join.call_id, generation)
        .ok_or(CallError::CallEndedDuringSetup)?;
    if let Some(room) = state.waiting_room().cloned() {
        join.waiting_room_enabled = room.enabled;
        join.is_admin = room.is_admin;
        join.waiting_room = Some(room);
    }
    let phase = registry
        .phase_if_current(&join.call_id, generation)
        .ok_or(CallError::CallEndedDuringSetup)?;
    if phase == CallPhase::WaitingRoom {
        join.in_waiting_room = true;
        return Ok(true);
    }

    let update = state.snapshot().cloned().ok_or(CallError::Media(
        "admitted call link has no authoritative group snapshot",
    ))?;
    join.in_waiting_room = false;
    join.group = Some(update.clone());
    let retained_epoch =
        registry.pending_group_epoch_transaction_if_current(&join.call_id, generation);
    if (rekey_required || update.rekey_requested)
        && retained_epoch.is_none_or(|transaction| transaction < update.transaction_id)
        && claim_join_rekey(&registry, &join.call_id, generation, update.transaction_id)?
    {
        // The shared transition lane keeps roster selection, fan-out, and publication on the
        // same transaction even if a post-registration update tries to overtake the ACK.
        // Scoped to this join's generation, not whichever one owns the id when fan-out starts:
        // a replacement must neither receive this epoch nor be torn down by its failure.
        super::facade::fanout_group_epoch_for_generation_host(
            client.clone(),
            &update,
            Some(generation),
        )
        .await?
        .commit(|epoch| {
            registry
                .send_group_epoch_if_current(
                    &join.call_id,
                    generation,
                    update.transaction_id,
                    epoch.to_vec(),
                )
                .then_some(())
                .ok_or(CallError::Media(
                    "call-link group epoch could not be retained",
                ))
        })?;
    }
    Ok(false)
}

/// Claim the join's rekey for `transaction_id`. `Ok(false)` when the transaction was already
/// answered; a generation replaced since the phase check is the join ending during setup, not a
/// join that succeeded without a key.
fn claim_join_rekey(
    registry: &wacore::voip_control::registry::CallRegistry,
    call_id: &str,
    generation: u64,
    transaction_id: u32,
) -> Result<bool, CallError> {
    if registry.claim_group_rekey_if_current(call_id, generation, transaction_id) {
        Ok(true)
    } else if registry.is_current(call_id, generation) {
        Ok(false)
    } else {
        Err(CallError::CallEndedDuringSetup)
    }
}

/// The `<media>/<token>` part of a call-link URL, for the hosts
/// `WAWebParseCallLinkType` accepts: `call.whatsapp.com`, regional
/// `call.<region>.whatsapp.com` and `web.whatsapp.com/call`. The scheme and
/// host match case-insensitively, as WA Web's patterns carry the `i` flag.
fn call_link_url_path(value: &str) -> Option<&str> {
    const SCHEME: &str = "https://";
    let scheme = value.get(..SCHEME.len())?;
    if !scheme.eq_ignore_ascii_case(SCHEME) {
        return None;
    }
    let rest = &value[SCHEME.len()..];
    let (host, path) = rest.split_once('/')?;
    let host = host.to_ascii_lowercase();
    if host == "web.whatsapp.com" {
        let (prefix, path) = path.split_once('/')?;
        return prefix.eq_ignore_ascii_case("call").then_some(path);
    }
    let regional = host
        .strip_prefix("call.")
        .and_then(|host| host.strip_suffix(".whatsapp.com"))
        // Hostname characters only: `call.us@chat.whatsapp.com` is userinfo
        // in front of `chat.whatsapp.com`, and a `:` would carry a port.
        .is_some_and(|region| {
            !region.is_empty()
                && region
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        });
    (host == "call.whatsapp.com" || regional).then_some(path)
}

pub(crate) fn normalize_call_link_token(
    token_or_url: &str,
    expected_media: CallLinkMedia,
) -> Result<String, CallError> {
    let value = token_or_url.trim();
    if value.is_empty() {
        return Err(CallError::Response(
            "call-link token is required".to_string(),
        ));
    }
    if let Some(path) = call_link_url_path(value) {
        let path = path.split_once(['?', '#']).map_or(path, |(path, _)| path);
        let mut parts = path.split('/');
        let media = parts.next().and_then(CallLinkMedia::from_url_segment);
        let Some(token) = parts.next().filter(|token| !token.is_empty()) else {
            return Err(CallError::Response(
                "invalid call-link URL or media mode".to_string(),
            ));
        };
        if parts.next().is_some() || media != Some(expected_media) {
            return Err(CallError::Response(
                "invalid call-link URL or media mode".to_string(),
            ));
        }
        return Ok(token.to_string());
    }
    if value.contains("://") || value.contains('/') {
        return Err(CallError::Response("invalid call-link token".to_string()));
    }
    Ok(value.to_string())
}

#[inline(never)]
async fn execute_call_link_join_request(
    client: &Arc<dyn DirectCallHost>,
    token: &str,
    media: CallLinkMedia,
    capability: &[u8],
    epoch: u64,
) -> Result<CallLinkJoin, CallError> {
    let request_id = client.generate_request_id();
    let request = build_call_link_join_with_capability(token, media, &request_id, capability)
        .map_err(|error| CallError::Response(error.to_string()))?;
    // Only this request's ACK may bind the join's staging buffer; a late ACK of a cancelled join
    // would otherwise bind it to that join's call id.
    client.call_state().expect_call_link_join_ack(&request_id);
    let late_client = Arc::downgrade(client);
    let late_token = token.to_owned();
    super::group_control::execute_call_service_request_with_late_ack(
        &**client,
        &request_id,
        request,
        |response| {
            // The native read loop (and a host following `direct::observe_response`) has bound
            // this already, before the waiter woke. Binding again is idempotent, and for a host
            // that does not observe responses it is the earliest point this task can reach.
            client
                .call_state()
                .bind_pending_call_link_join_ack(response);
            parse_call_link_join_ack(response, token)
        },
        move |late| leave_on_late_admission(late_client, late, late_token, epoch),
    )
    .await
}

/// A `link_join` whose deadline expired can still be admitted by an ACK that arrives afterwards.
/// Nobody registers that join, so wait (bounded) for the ACK and leave the call it admitted, on
/// the connection the join was sent on, unless a later join or offer owns the call id by then.
fn leave_on_late_admission(
    client: std::sync::Weak<dyn DirectCallHost>,
    late: super::direct::CallAckFuture,
    token: String,
    epoch: u64,
) {
    let Some(host) = client.upgrade() else {
        return;
    };
    let runtime = host.runtime();
    drop(host);
    runtime
        .spawn(Box::pin(async move {
            let Some(runtime) = client.upgrade().map(|host| host.runtime()) else {
                return;
            };
            let Ok(Ok(ack)) = wacore::runtime::timeout(
                &*runtime,
                super::group_control::CALL_SERVICE_REQUEST_TIMEOUT,
                late,
            )
            .await
            else {
                return;
            };
            let Ok(join) = parse_call_link_join_ack(&ack.as_node_ref(), &token) else {
                return;
            };
            if join.in_waiting_room || join.call_id.is_empty() {
                return;
            }
            let Some(client) = client.upgrade() else {
                return;
            };
            // Behind any join still in flight (a newer join for the same link included), then
            // under the call-id lane: a generation that exists by then is not this request's.
            let _pending_join_lane = client.call_state().pending_call_link_join_lane.lock().await;
            let _transition = client
                .call_state()
                .transition(&join.call_id)
                .lock_arc()
                .await;
            if client.call_state().ensure_epoch(epoch).is_err()
                || client
                    .call_registry()
                    .generation_of(&join.call_id)
                    .is_some()
            {
                return;
            }
            leave_admitted_call(&*client, &join.call_id, &join.call_creator).await;
        }))
        .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use wacore::voip_control::registry::CallRegistry;
    use wacore::voip_control::signaling::CallSession;
    use wacore_binary::Server;

    #[test]
    fn a_replaced_join_generation_ends_setup_instead_of_skipping_the_rekey() {
        let registry = CallRegistry::new();
        let session = || {
            CallSession::new_outgoing(
                "LINK",
                Jid::new("LINK", Server::Call),
                Jid::new("111111111111111", Server::Lid),
            )
        };
        let first = registry.insert(session());
        assert!(
            matches!(claim_join_rekey(&registry, "LINK", first, 3), Ok(false)),
            "a current generation that cannot claim skips the fan-out"
        );
        registry.insert(session());
        assert!(matches!(
            claim_join_rekey(&registry, "LINK", first, 3),
            Err(CallError::CallEndedDuringSetup)
        ));
    }
}
