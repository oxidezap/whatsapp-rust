//! Direct-call ingress shared by the native dispatcher and external socket adapters.

use super::call_ingress::Ingested;
use super::direct::DirectCallHost;
use crate::client::CallError;
use log::{debug, warn};
use std::sync::Arc;
use wacore::stanza::call::{
    CAPABILITY_INDEX_MLOW_V1, CapabilityBit, REJECT_REASON_BUSY, REJECT_REASON_ENC,
    TERMINATE_REASON_ACCEPTED_ELSEWHERE, TERMINATE_REASON_REJECTED_ELSEWHERE,
    TERMINATE_REASON_TIMEOUT, TerminateParams, VideoStateParams, build_offer_ack_receipt,
    build_terminate, build_video_state, capability_bit, parse_call_stanza,
};
use wacore::types::call::{CallAction, CallActionTag, IncomingCall, VideoState};
use wacore::types::group_call::GroupCallDevice;
use wacore::voip_control::CallEvent;
use wacore_binary::{Jid, NodeRef, Server};

pub(crate) type AuthorizedAnswer = (u64, Jid, Jid);

pub(crate) enum AnswerAuthorization {
    Continue {
        answer: Option<AuthorizedAnswer>,
        alias: Option<Jid>,
    },
    Observe,
    Ignore,
}

fn announced_mlow_bit(capability: Option<&NodeRef<'_>>) -> CapabilityBit {
    capability.map_or(CapabilityBit::Unknown, |capability| {
        let version = capability
            .get_attr("ver")
            .and_then(|version| version.as_str().parse::<u32>().ok());
        capability_bit(
            version,
            capability.content_bytes().unwrap_or_default(),
            CAPABILITY_INDEX_MLOW_V1,
        )
    })
}

pub(crate) async fn authorize_answer(
    client: &dyn DirectCallHost,
    call: &mut IncomingCall,
    node: &NodeRef<'_>,
) -> AnswerAuthorization {
    let mut direct_accept_alias = None;
    let accepting = matches!(&call.action, CallAction::Accept { .. });
    let rejecting = matches!(&call.action, CallAction::Reject { .. });
    let terminating = matches!(&call.action, CallAction::Terminate { .. });
    let preaccepting = matches!(&call.action, CallAction::PreAccept { .. });
    let answer = if accepting || rejecting || terminating || preaccepting {
        let registry = client.call_registry();
        match registry.generation_of(call.action.call_id()) {
            Some(generation)
                if registry.is_group_call_if_current(call.action.call_id(), generation) =>
            {
                None
            }
            Some(generation) => {
                let Some(session) = registry.snapshot_if_current(call.action.call_id(), generation)
                else {
                    return AnswerAuthorization::Ignore;
                };
                if accepting
                    && (session.direction != wacore::voip_control::CallDirection::Outgoing
                        || session.answering_device.is_some())
                {
                    return AnswerAuthorization::Ignore;
                }
                // Participant metadata is authoritative only inside this call's
                // service envelope, never on a peer-authored or foreign-call stanza.
                if call.participant.is_some()
                    && !is_call_service_sender(&call.from, call.action.call_id())
                {
                    return AnswerAuthorization::Ignore;
                }
                let Some(creator) = canonical_call_identity(
                    client,
                    call.action.call_creator(),
                    &session.call_creator,
                )
                .await
                else {
                    return AnswerAuthorization::Ignore;
                };
                let observed = routed_call_sender(call);
                // Preserve the native trusted-service authority model for terminal events.
                // This narrow compatibility exception is not an observed direct wire fixture:
                // peer-authored and participant-routed traffic still requires peer identity.
                let service_termination = terminating
                    && call.participant.is_none()
                    && is_call_service_sender(&call.from, call.action.call_id());
                let sender = if service_termination {
                    Some(observed.clone())
                } else {
                    match canonical_call_identity(client, &observed, &session.peer_jid).await {
                        Some(peer) => Some(peer),
                        // A linked sibling may decline the same call for our account. Its identity
                        // must still be a trusted alias of ours, never the stanza's caller_pn hint.
                        None if rejecting || terminating => {
                            if let Some(own) = client.own_lid() {
                                canonical_call_identity(client, &observed, &own).await
                            } else {
                                None
                            }
                        }
                        None => None,
                    }
                };
                let Some(sender) = sender else {
                    if preaccepting
                        && call.participant.is_none()
                        && matches!(
                            (observed.server, session.peer_jid.server),
                            (Server::Pn, Server::Lid) | (Server::Lid, Server::Pn)
                        )
                    {
                        // Retain only a device-local statement until a later authenticated
                        // accept resolves its namespace. This cannot select media or tear down
                        // the call; no identity is learned from this stanza.
                        let capability = node
                            .children()
                            .and_then(|children| {
                                children.iter().find(|action| {
                                    CallActionTag::try_from(action.tag.as_ref()).is_ok()
                                })
                            })
                            .and_then(|action| action.get_optional_child("capability"));
                        let bit = announced_mlow_bit(capability);
                        registry.note_peer_capability(
                            call.action.call_id(),
                            generation,
                            &observed,
                            bit,
                        );
                    }
                    return AnswerAuthorization::Ignore;
                };
                if accepting {
                    direct_accept_alias = client.namespace_alias(&sender).await;
                }
                if !registry.is_current(call.action.call_id(), generation) {
                    return AnswerAuthorization::Ignore;
                }
                if call.participant.is_some() {
                    call.participant = Some(sender.clone());
                } else {
                    call.from = sender.clone();
                }
                Some((generation, creator, sender))
            }
            None if accepting => return AnswerAuthorization::Observe,
            None => None,
        }
    } else {
        None
    };
    AnswerAuthorization::Continue {
        answer,
        alias: direct_accept_alias,
    }
}

pub(crate) async fn apply_answer(
    client: &Arc<dyn DirectCallHost>,
    call: &IncomingCall,
    nr: &NodeRef<'_>,
    direct_accept: Option<&AuthorizedAnswer>,
    direct_accept_alias: Option<&Jid>,
    timeout_scope: TimeoutTerminateScope,
) -> bool {
    let epoch = client.call_state().epoch();
    let initial_generation = client.call_registry().generation_of(call.action.call_id());
    let current = || operation_current(&**client, call.action.call_id(), epoch, initial_generation);
    if direct_accept.is_some_and(|(generation, _, _)| initial_generation != Some(*generation)) {
        return false;
    }
    if let CallAction::PreAccept { audio, .. } | CallAction::Accept { audio, .. } = &call.action
        && !audio.is_empty()
        && let Some(expected) = client
            .call_registry()
            .snapshot(call.action.call_id())
            .and_then(|session| session.audio_format)
        && !audio.iter().any(|codec| {
            codec.enc.eq_ignore_ascii_case("opus") && codec.rate == expected.signaling_rate
        })
    {
        let received_rates = audio.iter().map(|codec| codec.rate).collect::<Vec<_>>();
        warn!(
            "call: peer selected audio rates {received_rates:?}, expected {}",
            expected.signaling_rate
        );
        dismiss_outgoing_siblings(&**client, call, epoch, initial_generation, timeout_scope).await;
        if !current() {
            return false;
        }
        client.call_registry().send_call_event(
            call.action.call_id(),
            CallEvent::AudioFormatMismatch {
                expected_rate: expected.signaling_rate,
                received_rates,
            },
        );
        let registry = client.call_registry();
        let is_group = registry
            .generation_of(call.action.call_id())
            .is_some_and(|generation| {
                registry.is_group_call_if_current(call.action.call_id(), generation)
            });
        if is_group {
            dismiss_incompatible_group_invitee(&**client, call, epoch, initial_generation).await;
        } else if let Some(generation) = registry.generation_of(call.action.call_id()) {
            let _transition = client.lock_answer_transition(call.action.call_id()).await;
            if !current() || !registry.is_current(call.action.call_id(), generation) {
                return false;
            }
            let delivery = super::direct::terminate_for_generation(
                &**client,
                call.action.call_id(),
                std::slice::from_ref(&routed_call_sender(call)),
                call.action.call_creator(),
                generation,
            )
            .await;
            if let Some(error) = delivery.failure {
                warn!("call: failed to terminate incompatible audio profile: {error}");
            }
        }
        return false;
    }
    // Defaults to Unknown, which is "the peer said nothing" and resets nothing:
    // a `<preaccept>`/`<accept>` we never parsed must not look like a refusal.
    let mut peer_mlow_bit = CapabilityBit::Unknown;
    let mut accepting_device_capability = None;
    let mut caller_transport: Option<(Jid, Jid)> = None;
    if matches!(
        &call.action,
        CallAction::PreAccept { .. } | CallAction::Accept { .. }
    ) && let Some(generation) = direct_accept
        .map(|(generation, _, _)| *generation)
        .or_else(|| client.call_registry().generation_of(call.action.call_id()))
    {
        let capability = nr
            .children()
            .and_then(|children| {
                children
                    .iter()
                    .find(|action| CallActionTag::try_from(action.tag.as_ref()).is_ok())
            })
            .and_then(|action| action.get_optional_child("capability"));
        // Only an ABSENT node is `Unknown`; a present one reads through
        // `capability_bit`, which owns what an unreadable `ver` means.
        peer_mlow_bit = announced_mlow_bit(capability);
        let mut capability_sender = routed_call_sender(call);
        if matches!(&call.action, CallAction::PreAccept { .. })
            && !client
                .call_registry()
                .is_group_call_if_current(call.action.call_id(), generation)
            && let Some(session) = client
                .call_registry()
                .snapshot_if_current(call.action.call_id(), generation)
            && let Some(canonical) =
                canonical_call_identity(&**client, &capability_sender, &session.peer_jid).await
        {
            // The accept authenticates in the session's namespace. Retain earlier
            // codec statements under that same trusted device identity.
            capability_sender = canonical;
        }
        if !current() {
            return false;
        }
        // A device states its codec capability in the `<preaccept>` and its
        // `<accept>` need not repeat it -- a video answer omits the child by
        // construction. Retained per device so the accept below reads what THIS
        // device said rather than treating the omission as "the peer said nothing",
        // which would leave MLow on against a peer outside the rollout.
        client.call_registry().note_peer_capability(
            call.action.call_id(),
            generation,
            &capability_sender,
            peer_mlow_bit,
        );
        let device = if let Some(capability) = capability
            && let Some(bytes) = capability.content_bytes().filter(|bytes| !bytes.is_empty())
        {
            let version = match capability.get_attr("ver") {
                None => Some(1),
                Some(version) => version.as_str().parse::<u32>().ok(),
            };
            if let Some(version) = version {
                Some(
                    GroupCallDevice::new(capability_sender)
                        .with_capability(version, bytes.to_vec()),
                )
            } else {
                warn!(
                    "call: ignored invalid peer capability version for {}",
                    call.action.call_id()
                );
                None
            }
        } else {
            None
        };
        if matches!(&call.action, CallAction::Accept { .. }) {
            accepting_device_capability = device;
        } else if let Some(device) = device {
            client.call_registry().set_group_invite_peer_device(
                call.action.call_id(),
                generation,
                device,
            );
        }
    }
    // Caller-side: key our recv path to the device that actually answered. We dial the
    // base callee LID, but a companion answers from `:N` and encrypts under its own
    // device id; without this every inbound frame decrypts to garbage. One-shot, and a
    // no-op for an incoming call or a call we aren't the caller of (no sender registered).
    if let CallAction::Accept { .. } = &call.action {
        let sender = routed_call_sender(call);
        // Record the device that answered so a later <terminate> targets it (call
        // signaling is addressed per device, not to the bare peer the offer rang).
        if direct_accept.is_none() {
            client
                .call_registry()
                .set_answering_device(call.action.call_id(), sender.clone());
        }
        // The peer's capability and the answering device land in the same stanza
        // and both have to be applied before the first inbound packet, so they
        // travel as one message rather than racing.
        let mut peer_mlow_bit = client.call_registry().resolve_peer_capability(
            call.action.call_id(),
            &sender,
            peer_mlow_bit,
        );
        if peer_mlow_bit == CapabilityBit::Unknown
            && let Some(alias) = direct_accept_alias
        {
            // The mapping may have arrived after preaccept. Never borrow another
            // device's rollout bit: this trusted alias preserves the device id.
            peer_mlow_bit = client.call_registry().resolve_peer_capability(
                call.action.call_id(),
                alias,
                CapabilityBit::Unknown,
            );
        }
        let audio_codec = client
            .call_registry()
            .peer_selected_audio_codec(call.action.call_id(), peer_mlow_bit);
        let answer = wacore::voip_control::control::PeerAnswer::builder()
            .answering_lid(sender.to_string())
            .maybe_audio_codec(audio_codec)
            .build();
        if let Some((generation, creator, device)) = direct_accept {
            if !client
                .call_registry()
                .accept_direct_with_capability_if_current(
                    call.action.call_id(),
                    *generation,
                    creator,
                    device.clone(),
                    answer,
                    peer_mlow_bit,
                )
                .await
            {
                return false;
            }
            if !current() {
                return false;
            }
            // #1098: answer the callee's `<accept>` with our `<transport>`, as the
            // phone does when it is the caller. Sent after the accept's own
            // stanzas (rotation, sibling dismiss) below.
            caller_transport = Some((sender.clone(), creator.clone()));
        } else {
            client
                .call_registry()
                .send_rekey(call.action.call_id(), answer);
        }
        // Only the answer that reached media may select promotion capabilities.
        // A refused or concurrent sibling answer must not latch a different device.
        if let Some(generation) = direct_accept
            .map(|(generation, _, _)| *generation)
            .or_else(|| client.call_registry().generation_of(call.action.call_id()))
        {
            if let Some(device) = accepting_device_capability {
                client.call_registry().select_group_invite_peer_device(
                    call.action.call_id(),
                    generation,
                    Some(device),
                );
            } else {
                client
                    .call_registry()
                    .select_group_invite_peer_without_capability(
                        call.action.call_id(),
                        generation,
                        &sender,
                    );
            }
        }
        // The answering device's camera rotation, announced on
        // the `<accept>`'s `<video>` and nowhere else until it
        // turns. After `set_answering_device`, so the registry
        // can tell a winning answer from a late sibling's.
        if let Some(orientation) = call.video_orientation
            && let Some(generation) = direct_accept
                .map(|(generation, _, _)| *generation)
                .or_else(|| client.call_registry().generation_of(call.action.call_id()))
        {
            client.call_registry().set_peer_video_orientation(
                call.action.call_id(),
                generation,
                &sender,
                orientation,
            );
        }
        if let Some(generation) = direct_accept
            .map(|(generation, _, _)| *generation)
            .or_else(|| client.call_registry().generation_of(call.action.call_id()))
        {
            announce_orientation_on_accept(
                &**client,
                call.action.call_id(),
                generation,
                &sender,
                epoch,
            )
            .await;
            if !current() {
                return false;
            }
        }
    }
    // Caller-side multi-device dismiss: when one of the callee's devices accepts or
    // rejects an outbound call of ours, tell the rest to stop ringing.
    dismiss_outgoing_siblings(&**client, call, epoch, initial_generation, timeout_scope).await;
    if !current() {
        return false;
    }
    if let Some((to, creator)) = caller_transport.take() {
        let transport =
            wacore::stanza::call::build_transport(&wacore::stanza::call::TransportParams {
                call_id: call.action.call_id(),
                to: &to,
                call_creator: &creator,
                p2p_cand_round: Some("1"),
                transport_message_type: Some("1"),
                relay_te: None,
            });
        crate::voip::facade::send_caller_call_signal_host(
            client,
            transport,
            "transport",
            call.action.call_id(),
        )
        .await;
    }
    current()
}

fn operation_current(
    host: &dyn DirectCallHost,
    id: &str,
    epoch: u64,
    generation: Option<u64>,
) -> bool {
    host.call_state().ensure_epoch(epoch).is_ok()
        && host.call_registry().generation_of(id) == generation
}

pub(crate) fn is_call_service_sender(sender: &Jid, call_id: &str) -> bool {
    sender.server == Server::Call
        && sender.device == 0
        && sender.agent == 0
        && sender.integrator == 0
        && sender.user.as_str() == call_id
}

pub(crate) fn routed_call_sender(call: &IncomingCall) -> Jid {
    call.participant.as_ref().unwrap_or(&call.from).clone()
}

/// Reads existing trusted PN/LID identity mappings; a call stanza never teaches this lookup.
/// Unknown or ambiguous aliases cannot authorize an answer to the current direct call.
pub(crate) async fn canonical_call_identity(
    client: &dyn DirectCallHost,
    observed: &Jid,
    expected: &Jid,
) -> Option<Jid> {
    let canonical = if observed.server == expected.server {
        observed.clone()
    } else {
        client.namespace_alias(observed).await?
    };
    (canonical.to_non_ad() == expected.to_non_ad()).then_some(canonical)
}

/// Caller-side sibling dismiss. When a callee device accepts/rejects one of OUR outbound calls, the
/// caller (us) tells the callee's OTHER devices to stop ringing via `<terminate reason=...>` -- the
/// dismiss is caller-driven (the callee never dismisses its own siblings; verified vs WA Web + APK).
/// The rung device set lives on the registry session (`take_dismiss_targets`), consumed one-shot so a
/// duplicate accept/reject can't re-dismiss. No-op for any other action, or a call we aren't the
/// caller of (inbound call, single-device callee, or one already dismissed). A timeout
/// `<terminate>` on a still-unanswered outgoing call is terminal like a decline, so it
/// dismisses the other rung devices with reason `timeout`. Once an answer is recorded,
/// that reason is out of scope and neither dismiss nor teardown runs for it.
/// Whether a `<reject>` says the DEVICE is unavailable rather than that the callee declined.
///
/// `busy` is a per-device statement (already in a call, or a companion with no voice support); the
/// callee's other devices go on ringing and may still answer. `enc` is the same shape: the device
/// could not decrypt the offer (its registration changed device-side, observed with registration
/// bytes on the reject), so it decided nothing for the callee either. Any other reason - including
/// none - is the callee's own decision and ends the call.
pub(crate) fn reject_is_device_busy(action: &CallAction) -> bool {
    matches!(
        action,
        CallAction::Reject { reason, .. }
            if reason.as_deref() == Some(REJECT_REASON_BUSY)
                || reason.as_deref() == Some(REJECT_REASON_ENC)
    )
}

/// How a timeout `<terminate>` relates to the generation it arrived for. Only an
/// outgoing direct call is in scope for the timeout path: a group generation can
/// also carry an `answering_device`, and incoming or stale generations keep the
/// normal terminate handling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TimeoutTerminateScope {
    DirectOutgoingPending(u64),
    DirectOutgoingAnswered(u64),
    Other,
}

/// Whether `sender` is a late sibling of the answering device: the fields preserved by
/// `Jid::to_non_ad` match without cloning, and the device differs. Agent is ignored, like
/// `to_non_ad`, and `server` and `integrator` are preserved by it.
#[inline]
pub(crate) fn is_late_sibling_timeout_sender(sender: &Jid, winner: &Jid) -> bool {
    sender.user == winner.user
        && sender.server == winner.server
        && sender.integrator == winner.integrator
        && sender.device != winner.device
}

/// Classify a timeout `<terminate>` against one generation, decided once by the
/// ingress lane and reused for dismiss, teardown and dispatch. An answered scope
/// requires the late sibling sender: the winner account on a different device.
/// The winner and service senders stay on normal terminate handling.
pub(crate) fn timeout_terminate_scope(
    host: &dyn DirectCallHost,
    call_id: &str,
    generation: u64,
    sender: &Jid,
    action: &CallAction,
) -> TimeoutTerminateScope {
    if !matches!(action, CallAction::Terminate { reason, .. }
        if reason.as_deref() == Some(TERMINATE_REASON_TIMEOUT))
    {
        return TimeoutTerminateScope::Other;
    }
    let registry = host.call_registry();
    if registry.is_group_call_if_current(call_id, generation)
        || registry.phase_if_current(call_id, generation).is_none()
        || !registry.is_outgoing_call(call_id)
    {
        return TimeoutTerminateScope::Other;
    }
    match registry.answering_device_if_current(call_id, generation) {
        Some(winner) if is_late_sibling_timeout_sender(sender, &winner) => {
            TimeoutTerminateScope::DirectOutgoingAnswered(generation)
        }
        Some(_) => TimeoutTerminateScope::Other,
        None => TimeoutTerminateScope::DirectOutgoingPending(generation),
    }
}

async fn dismiss_outgoing_siblings(
    client: &dyn DirectCallHost,
    call: &IncomingCall,
    epoch: u64,
    generation: Option<u64>,
    timeout_scope: TimeoutTerminateScope,
) {
    if !operation_current(client, call.action.call_id(), epoch, generation) {
        return;
    }
    if matches!(
        timeout_scope,
        TimeoutTerminateScope::DirectOutgoingAnswered(_)
    ) {
        return;
    }
    let reason = match &call.action {
        CallAction::Accept { .. } => TERMINATE_REASON_ACCEPTED_ELSEWHERE,
        // A `busy`/`enc` device has not decided anything for the callee, so its siblings must keep
        // ringing. Returning BEFORE take_dismiss_targets matters: that take is one-shot, and
        // consuming the rung set here would leave a later genuine accept with nothing to dismiss.
        CallAction::Reject { .. } if reject_is_device_busy(&call.action) => return,
        CallAction::Reject { .. } => TERMINATE_REASON_REJECTED_ELSEWHERE,
        CallAction::Terminate { reason, .. }
            if reason.as_deref() == Some(TERMINATE_REASON_TIMEOUT)
                && matches!(
                    timeout_scope,
                    TimeoutTerminateScope::DirectOutgoingPending(scope_generation)
                        if generation == Some(scope_generation)
                ) =>
        {
            TERMINATE_REASON_TIMEOUT
        }
        _ => return,
    };
    let call_id = call.action.call_id();

    let taken = match generation {
        Some(generation) => client
            .call_registry()
            .take_dismiss_targets_if_current(call_id, generation),
        None => client.call_registry().take_dismiss_targets(call_id),
    };
    let Some((call_creator, devices)) = taken else {
        // Either not our outgoing call, the call already deregistered, the rung set was already
        // consumed (a duplicate accept), or it rang a single device. If a multi-device callee's
        // sibling is still ringing and we land here, the rung set wasn't there to dismiss from.
        debug!("call: {reason} for {call_id}: no sibling-dismiss targets tracked");
        return;
    };

    // Send ONE <terminate> per sibling device, addressed to that DEVICE JID with a generated wrapper
    // id -- the WA Web/APK form. (A single stanza with a <destination> block to the bare peer is NOT
    // it: WA Web gates the destination fan-out to offer/enc_rekey, and the server routes call
    // signaling per device.) Skip the device that accepted/rejected: compare on device identity
    // (user + server + device), not full Jid equality, since the usync device-list and the accept's
    // `from` can carry a different `agent` for the same physical device.
    let answerer = routed_call_sender(call);
    let others: Vec<Jid> = devices
        .into_iter()
        .filter(|device| !same_device(device, &answerer))
        .collect();
    debug!(
        "call: {reason} from {} for {call_id}: dismissing {} sibling device(s)",
        answerer.observe(),
        others.len()
    );
    for dev in &others {
        if !operation_current(client, call_id, epoch, generation) {
            return;
        }
        let id = client.generate_request_id();
        let node = build_terminate(&TerminateParams {
            call_id,
            to: dev,
            id: Some(&id),
            call_creator: &call_creator,
            reason: Some(reason),
        });
        match client.send_node(node).await {
            Ok(()) => debug!(
                "call: dismissed sibling device {} ({reason}) for {call_id}",
                dev.observe()
            ),
            Err(e) => warn!(
                "call: failed to dismiss sibling device {}: {e}",
                dev.observe()
            ),
        }
    }
}

async fn dismiss_incompatible_group_invitee(
    client: &dyn DirectCallHost,
    call: &IncomingCall,
    epoch: u64,
    generation: Option<u64>,
) {
    if !operation_current(client, call.action.call_id(), epoch, generation) {
        return;
    }
    let target = routed_call_sender(call);
    if target.server == Server::Call {
        warn!(
            "call: ignored codec mismatch without a routed group invitee for {}",
            call.action.call_id()
        );
        return;
    }
    let id = client.generate_request_id();
    let node = build_terminate(&TerminateParams {
        call_id: call.action.call_id(),
        to: &target,
        id: Some(&id),
        call_creator: call.action.call_creator(),
        reason: None,
    });
    if let Err(error) = client.send_node(node).await {
        warn!(
            "call: failed to dismiss codec-incompatible group invitee {}: {error}",
            target.observe()
        );
    }
}

/// Whether two JIDs name the same device: user + server + device id. Excludes `agent`/`integrator`,
/// representation details that can differ between the usync device-list and a stanza's `from`.
fn same_device(a: &Jid, b: &Jid) -> bool {
    a.user == b.user && a.server == b.server && a.device == b.device
}

async fn announce_orientation_on_accept(
    client: &dyn DirectCallHost,
    call_id: &str,
    generation: u64,
    to: &Jid,
    epoch: u64,
) {
    if !operation_current(client, call_id, epoch, Some(generation)) {
        return;
    }
    let registry = client.call_registry();
    let orientation = registry
        .local_video_orientation(call_id, generation)
        .unwrap_or(0);
    if orientation == 0 {
        return;
    }
    let sending_video = registry
        .video_states(call_id, generation)
        .is_some_and(|(self_state, _)| self_state == VideoState::Enabled);
    if !sending_video {
        return;
    }
    let Some(session) = registry.snapshot_if_current(call_id, generation) else {
        return;
    };
    let stanza = build_video_state(&VideoStateParams {
        call_id,
        // The device that answered, not `call_creator`: on an outgoing call that
        // is our own LID, and the stanza would come straight back to us.
        to,
        id: &client.generate_request_id(),
        call_creator: &session.call_creator,
        state: VideoState::Enabled,
        dec: Some("H264"),
        device_orientation: Some(orientation),
    });
    if let Err(e) = client.send_node(stanza).await {
        warn!("call: failed to announce video orientation after accept: {e}");
    }
}

/// The host dispatcher owns generic ACKs. This function sends only call-specific receipts.
pub(crate) async fn send_offer_receipt(
    host: &dyn DirectCallHost,
    call: &IncomingCall,
) -> Result<(), CallError> {
    let own_from = if call.from.server == Server::Lid {
        host.own_lid()
    } else {
        host.own_pn()
    };
    if let Some(receipt) = build_offer_ack_receipt(call, own_from.as_ref()) {
        host.send_node(receipt).await?;
    }
    Ok(())
}

/// Only the offer's authenticated routing envelope supplies a candidate mapping. Acceptance never
/// teaches an alias that could authorize itself; the host retains conflict and durability policy.
pub(crate) async fn learn_offer_identity(
    host: &dyn DirectCallHost,
    call: &IncomingCall,
) -> Result<(), CallError> {
    let CallAction::Offer {
        caller_pn: Some(pn),
        ..
    } = &call.action
    else {
        return Ok(());
    };
    let peer = &call.from;
    if !peer.server.is_lid_family()
        || !pn.server.is_pn_family()
        || peer.user.is_empty()
        || pn.user.is_empty()
    {
        return Ok(());
    }
    let username = if call
        .caller_username
        .as_deref()
        .is_some_and(|username| !username.is_empty())
    {
        super::direct::CallerUsername::Present
    } else {
        super::direct::CallerUsername::Absent
    };
    // Only a stale offline replay, which never rings, stays cache-only. A fresh
    // offline offer can be answered, and answering decrypts through the LID, so
    // it needs the same PN-keyed session migration as a live offer.
    let learning = if call.offline && call.is_stale_offer() {
        super::direct::IdentityLearning::CacheOnly
    } else {
        super::direct::IdentityLearning::Durable
    };
    host.learn_identity(peer, pn, learning, username).await
}

pub(crate) struct PendingOffer {
    registry: Arc<wacore::voip_control::registry::CallRegistry>,
    id: String,
    token: u64,
    retained: bool,
}

impl PendingOffer {
    pub(crate) fn new(
        registry: Arc<wacore::voip_control::registry::CallRegistry>,
        id: &str,
        token: u64,
    ) -> Self {
        Self {
            registry,
            id: id.to_owned(),
            token,
            retained: false,
        }
    }

    pub(crate) fn is_current(&self) -> bool {
        self.registry.is_current_ringing_offer(&self.id, self.token)
    }

    pub(crate) fn retain(&mut self) {
        self.retained = true;
    }
}

impl Drop for PendingOffer {
    fn drop(&mut self) {
        if !self.retained {
            self.registry
                .take_current_ringing_offer(&self.id, self.token);
        }
    }
}

/// Who acknowledges a `<call>` stanza on the wire.
///
/// Most call actions take the transport's generic `<ack>`. A few need a typed one (`type="video"`,
/// `type="raise_hand"`, ...) whose absence makes the sender assume failure and revert; an untyped
/// ack for those is just as wrong as none. The engine sends those itself, so a host that acks
/// every `<call>` must skip its own when this says [`AckOwnership::Engine`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AckOwnership {
    /// The host sends its usual generic `<ack>`.
    Host,
    /// The host must not send its own ack: ingress already acknowledged the stanza with the
    /// typed ack it needs (sent early, before a long epoch fan-out, for a rekey request),
    /// answered it with a receipt instead (an `<enc_rekey>`), or deliberately withheld the ack.
    Engine,
}

/// Outcome of applying an in-call `<video state>`.
pub(crate) struct VideoStateIngress {
    /// The transition committed and the stanza may be surfaced.
    pub(crate) dispatch: bool,
    pub(crate) ack: AckOwnership,
}

/// Whether a 1:1 `<video>` stanza comes from the peer of the current direct generation about the
/// call that peer is in. Participant metadata counts only inside this call's service envelope.
async fn direct_video_sender_authorized(
    host: &dyn DirectCallHost,
    call: &IncomingCall,
    generation: u64,
) -> bool {
    let call_id = call.action.call_id();
    let registry = host.call_registry();
    if registry.is_group_call_if_current(call_id, generation)
        || (call.participant.is_some() && !is_call_service_sender(&call.from, call_id))
    {
        return false;
    }
    let Some(session) = registry.snapshot_if_current(call_id, generation) else {
        return false;
    };
    canonical_call_identity(host, call.action.call_creator(), &session.call_creator)
        .await
        .is_some()
        && canonical_call_identity(host, &routed_call_sender(call), &session.peer_jid)
            .await
            .is_some()
        && registry.is_current(call_id, generation)
}

/// Apply in-call `<video state>` signaling: send the TYPED ack (`type="video"`) — an untyped ack
/// makes the upgrade requester assume failure and revert after ~5s — then expose the state only
/// after that ack commits it. Event publication is serialized on the call's video transition lane.
/// `epoch` and `check_connection` are the ingress liveness fence: a host that went away while the
/// typed ACK was on the wire must not commit the transition or start further signaling.
pub(crate) async fn apply_video_state(
    host: &dyn DirectCallHost,
    call: &IncomingCall,
    nr: &NodeRef<'_>,
    epoch: u64,
    check_connection: bool,
) -> VideoStateIngress {
    use wacore::stanza::call::build_call_video_ack;
    use wacore::voip_control::control::VideoControl;
    use wacore::voip_control::registry::PeerVideoTransition;

    let mut outcome = VideoStateIngress {
        dispatch: false,
        ack: AckOwnership::Host,
    };
    let live = || {
        host.call_state().ensure_epoch(epoch).is_ok() && (!check_connection || host.is_connected())
    };
    let CallAction::VideoState {
        state, orientation, ..
    } = &call.action
    else {
        return outcome;
    };
    let call_id = call.action.call_id();
    let registry = host.call_registry();
    let Some((generation, transition_lock)) = registry.current_video_transition(call_id) else {
        warn!("call: video state has no active call; leaving the transition unacknowledged");
        return outcome;
    };
    let _transition_guard = transition_lock.lock().await;
    let group_sender = if registry
        .group_state_if_current(call_id, generation)
        .is_some()
    {
        let sender = routed_call_sender(call);
        if registry
            .canonical_group_participant_if_current(
                call_id,
                generation,
                call.action.call_creator(),
                &sender,
            )
            .is_none()
        {
            warn!("call: rejected video state from unauthorized group sender for {call_id}");
            return outcome;
        }
        Some(sender)
    } else {
        None
    };
    if group_sender.is_none() && !direct_video_sender_authorized(host, call, generation).await {
        // A forged stanza must not draw the typed ack or move the call's video state. The
        // generic ack stays with the host, as for any other stanza nobody applied.
        warn!("call: rejected video state from a sender outside the direct call {call_id}");
        return outcome;
    }
    // From here the call is live and the sender is its peer: any ack this stanza gets must be
    // the typed one, so a missing event slot withholds it rather than handing it to the host.
    outcome.ack = AckOwnership::Engine;
    let event_permit = group_sender
        .is_none()
        .then(|| {
            registry
                .is_current(call_id, generation)
                .then(|| registry.reserve_call_event(call_id))
                .flatten()
                .filter(|permit| permit.generation() == generation)
        })
        .flatten();
    if group_sender.is_none() && event_permit.is_none() {
        warn!(
            "call: video state event queue is unavailable; leaving the transition unacknowledged"
        );
    }
    let acked = if group_sender.is_some() || event_permit.is_some() {
        match build_call_video_ack(call, nr) {
            Some(ack) => {
                // A failed write stays engine-owned: a generic ack would be read as a refusal,
                // which is worse than the sender's own retry on silence.
                match host.send_node(ack).await {
                    Ok(()) => true,
                    Err(e) => {
                        warn!("call: failed to send typed video ack: {e}");
                        false
                    }
                }
            }
            None => {
                warn!("call: video stanza has no id; cannot send the typed ack");
                false
            }
        }
    } else {
        false
    };
    if let Some(sender) = group_sender {
        // Sending the ACK crosses a transport await. Reauthorize the sender
        // against the current roster before publishing participant-scoped state, and only while
        // the host that received the stanza is still the live one.
        let participant = (acked && live())
            .then(|| {
                registry.canonical_group_participant_if_current(
                    call_id,
                    generation,
                    call.action.call_creator(),
                    &sender,
                )
            })
            .flatten();
        outcome.dispatch = participant.is_some();
        if let (Some(participant), Some(orientation)) = (participant, orientation) {
            let orientation_key = (sender.device != 0)
                .then(|| {
                    registry.canonical_group_device_if_current(
                        call_id,
                        generation,
                        call.action.call_creator(),
                        &sender,
                    )
                })
                .flatten()
                .unwrap_or(participant);
            // Through the registry rather than straight down
            // the channel: a rotation the peer states once
            // has to survive the plane it was stated to.
            registry.set_peer_video_orientation(
                call_id,
                generation,
                &orientation_key,
                *orientation,
            );
        }
        // A group participant's `<video>` state describes only that sender.
        // The authoritative roster owns group media mode; never feed this into
        // the 1:1 negotiation state machine or tear down the local plane.
        if outcome.dispatch {
            registry.send_call_event_if_current(
                call_id,
                generation,
                CallEvent::PeerVideoStateChanged {
                    source: sender,
                    call_creator: call.action.call_creator().clone(),
                    state: *state,
                    orientation: *orientation,
                    upgrade_token: None,
                },
            );
        }
        return outcome;
    }
    // Only a terminal state still applies locally (below) once the host is gone: it tears video
    // down and sends nothing.
    let mut transition_current = acked && live() && registry.is_current(call_id, generation);
    let transition = if transition_current
        || matches!(
            state,
            VideoState::UpgradeReject
                | VideoState::UpgradeRejectByTimeout
                | VideoState::UpgradeCancel
                | VideoState::UpgradeCancelByTimeout
                | VideoState::Disabled
                | VideoState::Error
        ) {
        registry.apply_peer_video_state(call_id, generation, *state)
    } else {
        PeerVideoTransition::Ignored
    };

    let mut upgrade_token = None;
    match transition {
        PeerVideoTransition::Ignored => {
            transition_current = false;
        }
        PeerVideoTransition::UpgradeRequested(token) => {
            upgrade_token = Some(token);
        }
        PeerVideoTransition::Applied(applied) => {
            let answer_upgrade = applied.answers_upgrade();
            if applied.tears_down_local() && !registry.run_video_teardown(call_id, generation) {
                registry.send_video_ctl(call_id, generation, VideoControl::Disable);
            }
            if transition_current && (answer_upgrade || *state == VideoState::UpgradeAccept) {
                // Armed across the writes: the registry already holds video enabled, so a
                // failed write or a host dropping this ingest mid-write rolls it back. Disarmed
                // only right before the gate opens, with no await in between.
                let mut rollback = super::call_ingress::PromotedVideoRollback {
                    registry: &registry,
                    call_id,
                    generation,
                    armed: true,
                };
                if answer_upgrade {
                    let accept = build_video_state(&VideoStateParams {
                        call_id,
                        to: &call.from,
                        id: &host.generate_request_id(),
                        call_creator: call.action.call_creator(),
                        state: VideoState::UpgradeAccept,
                        dec: Some("H264,AV1"),
                        // Ours, not the peer's: accepting an
                        // upgrade announces a direction, so it
                        // carries the rotation the app set.
                        device_orientation: Some(
                            registry
                                .local_video_orientation(call_id, generation)
                                .unwrap_or(0),
                        ),
                    });
                    if let Err(e) = host.send_node(accept).await {
                        warn!("call: failed to answer concurrent video upgrade: {e}");
                        transition_current = false;
                    }
                    // The write can outlast the host or the generation: stop signaling then.
                    transition_current &= live() && registry.is_current(call_id, generation);
                }
                if transition_current {
                    let enabled = build_video_state(&VideoStateParams {
                        call_id,
                        to: &call.from,
                        id: &host.generate_request_id(),
                        call_creator: call.action.call_creator(),
                        state: VideoState::Enabled,
                        dec: Some("H264"),
                        device_orientation: Some(
                            registry
                                .local_video_orientation(call_id, generation)
                                .unwrap_or(0),
                        ),
                    });
                    if let Err(e) = host.send_node(enabled).await {
                        warn!("call: failed to announce accepted video upgrade: {e}");
                        transition_current = false;
                    }
                    transition_current &= live() && registry.is_current(call_id, generation);
                }
                rollback.armed = !transition_current;
            }
            if applied.enables_plane() && transition_current {
                registry.send_video_ctl(call_id, generation, VideoControl::Enable);
            }
        }
        _ => {
            transition_current = false;
        }
    }

    transition_current &= registry.is_current(call_id, generation);
    if transition_current {
        if let Some(orientation) = orientation {
            registry.set_peer_video_orientation(
                call_id,
                generation,
                &routed_call_sender(call),
                *orientation,
            );
        }
        let event_delivered = event_permit.as_ref().is_some_and(|permit| {
            permit.send(CallEvent::PeerVideoStateChanged {
                source: routed_call_sender(call),
                call_creator: call.action.call_creator().clone(),
                state: *state,
                orientation: *orientation,
                upgrade_token,
            })
        });
        if !event_delivered {
            warn!("call: video state event receiver closed after typed ack");
        }
    }
    outcome.dispatch = transition_current;
    // Keep the transition serialized through every committed side effect.
    drop(event_permit);
    outcome
}

/// Apply a parsed 1:1 stanza for a host that always sends its own generic `<ack>`.
///
/// Kept for hosts written before [`ingest_call`]: stanzas whose ack the engine must own (typed
/// `<video>`, raise-hand, screen-share and waiting-room acks) and group stanzas are refused
/// unapplied, as they always were, so such a host never double-acks. Offline-replay and
/// ended-elsewhere notices are dropped. New hosts call [`ingest_call`] and honour its
/// [`AckOwnership`].
pub async fn ingest_direct_call(
    host: Arc<dyn DirectCallHost>,
    node: &NodeRef<'_>,
) -> Result<Option<IncomingCall>, CallError> {
    if !host.is_connected() {
        return Err(CallError::Connect("host is disconnected".into()));
    }
    if super::call_ingress::engine_owns_ack(node) {
        return Err(CallError::Media(
            "this stanza needs an engine-owned typed ack; use direct::ingest_call",
        ));
    }
    let Some(call) =
        parse_call_stanza(node).map_err(|error| CallError::Setup(error.to_string()))?
    else {
        return Ok(None);
    };
    if super::call_ingress::needs_group_host(&*host, &call) {
        return Err(CallError::Media(
            "external call control currently supports 1:1 calls only",
        ));
    }
    let ingested = super::call_ingress::ingest_stanza_observed(
        host,
        node,
        true,
        super::call_ingress::IdentityFailure::DropOffer,
        &mut |_| {},
    )
    .await;
    match ingested.identity_error {
        Some(error) => Err(error),
        None => Ok(ingested.call),
    }
}

/// Apply one `<call>` stanza received by the host. The returned [`Ingested::ack`] says whether
/// the host still owes the stanza its generic `<ack>`.
///
/// Group stanzas need a host whose [`DirectCallHost::as_group_host`] returns one; any other host
/// gets them refused unapplied, with the ack left to it.
pub async fn ingest_call(
    host: Arc<dyn DirectCallHost>,
    node: &NodeRef<'_>,
) -> Result<Ingested, CallError> {
    if !host.is_connected() {
        return Err(CallError::Connect("host is disconnected".into()));
    }
    if host.as_group_host().is_none()
        && let Ok(Some(call)) = parse_call_stanza(node)
        && super::call_ingress::needs_group_host(&*host, &call)
    {
        return Err(CallError::Media(
            "group call stanzas need a host implementing GroupCallHost",
        ));
    }
    Ok(super::call_ingress::ingest_stanza(host, node, true).await)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::voip::direct::{CallAckFuture, DirectCallKeys, DirectCallState};
    use async_trait::async_trait;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use wacore::message_processing::EncType;
    use wacore::runtime::Runtime;
    use wacore::voip_control::{CallSession, registry::CallRegistry};
    use wacore_binary::{Node, builder::NodeBuilder};

    struct Gate {
        entered: async_channel::Sender<()>,
        release: async_channel::Receiver<()>,
    }

    struct Host {
        state: DirectCallState,
        connected: AtomicBool,
        sent: Mutex<Vec<Node>>,
        aliases: Mutex<HashMap<Jid, Jid>>,
        learned: Mutex<
            Vec<(
                Jid,
                Jid,
                crate::voip::direct::IdentityLearning,
                crate::voip::direct::CallerUsername,
            )>,
        >,
        receipt_gate: Mutex<Option<Gate>>,
        alias_gate: Mutex<Option<Gate>>,
        learn_gate: Mutex<Option<Gate>>,
        fail_next_learn: AtomicBool,
        ack_transport: AtomicBool,
    }

    impl Host {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: DirectCallState::new(Arc::new(CallRegistry::new())),
                connected: AtomicBool::new(true),
                sent: Mutex::new(Vec::new()),
                aliases: Mutex::new(HashMap::new()),
                learned: Mutex::new(Vec::new()),
                receipt_gate: Mutex::new(None),
                alias_gate: Mutex::new(None),
                learn_gate: Mutex::new(None),
                fail_next_learn: AtomicBool::new(false),
                ack_transport: AtomicBool::new(false),
            })
        }
    }

    #[async_trait]
    impl DirectCallHost for Host {
        fn call_state(&self) -> &DirectCallState {
            &self.state
        }
        fn runtime(&self) -> Arc<dyn Runtime> {
            Arc::new(crate::TokioRuntime)
        }
        fn own_lid(&self) -> Option<Jid> {
            Some(own())
        }
        fn own_pn(&self) -> Option<Jid> {
            Some(Jid::pn("15550000001").with_device(1))
        }
        fn is_connected(&self) -> bool {
            self.connected.load(Ordering::Acquire)
        }
        fn generate_request_id(&self) -> String {
            "INGRESS-OUT".into()
        }
        async fn learn_identity(
            &self,
            lid: &Jid,
            pn: &Jid,
            learning: crate::voip::direct::IdentityLearning,
            username: crate::voip::direct::CallerUsername,
        ) -> Result<(), CallError> {
            let gate = self.learn_gate.lock().expect("gate").take();
            if let Some(gate) = gate {
                gate.entered.send(()).await.expect("observe learn");
                gate.release.recv().await.expect("release learn");
            }
            if self.fail_next_learn.swap(false, Ordering::AcqRel) {
                return Err(CallError::Setup("injected learn failure".into()));
            }
            self.learned.lock().expect("learned").push((
                lid.clone(),
                pn.clone(),
                learning,
                username,
            ));
            Ok(())
        }
        async fn namespace_alias(&self, jid: &Jid) -> Option<Jid> {
            let gate = self.alias_gate.lock().expect("gate").take();
            if let Some(gate) = gate {
                gate.entered.send(()).await.expect("observe lookup");
                gate.release.recv().await.expect("release lookup");
            }
            self.aliases.lock().expect("aliases").get(jid).cloned()
        }
        async fn resolve_peer(&self, _: &Jid) -> Result<Jid, CallError> {
            panic!("ingress must not discover peers")
        }
        async fn prepare_keys(&self, _: &Jid, _: &[u8]) -> Result<DirectCallKeys, CallError> {
            panic!("ingress must not encrypt offers")
        }
        async fn decrypt(&self, _: &Jid, _: EncType, _: &[u8]) -> Result<Vec<u8>, CallError> {
            panic!("acceptance must not mutate ratchets")
        }
        async fn read_token(
            &self,
            _: &Jid,
        ) -> Result<Option<wacore::types::byte_roles::TcToken>, CallError> {
            panic!("ingress must not read tokens")
        }
        async fn issue_token(&self, _: &Jid) {
            panic!("ingress must not issue tokens")
        }
        async fn send_node(&self, node: Node) -> Result<(), CallError> {
            self.sent.lock().expect("sent").push(node);
            let gate = self.receipt_gate.lock().expect("gate").take();
            if let Some(gate) = gate {
                gate.entered.send(()).await.expect("observe receipt");
                gate.release.recv().await.expect("release receipt");
            }
            Ok(())
        }
        fn watch_ack(&self, id: &str) -> Result<CallAckFuture, CallError> {
            assert!(self.ack_transport.swap(false, Ordering::SeqCst));
            let ack = NodeBuilder::new("ack")
                .attr("class", "call")
                .attr("type", "transport")
                .attr("id", id.to_string())
                .build();
            Ok(Box::pin(async move { Ok(ack) }))
        }
    }

    fn own() -> Jid {
        Jid::lid("100000000000001").with_device(1)
    }
    fn peer() -> Jid {
        Jid::lid("100000000000002")
    }

    fn stanza(tag: &'static str, from: Jid, creator: Jid, extra: &[(&'static str, &str)]) -> Node {
        let mut action = NodeBuilder::new(tag)
            .attr("call-id", "DIRECT-INGRESS")
            .attr("call-creator", creator);
        for (key, value) in extra {
            action = action.attr(key, *value);
        }
        NodeBuilder::new("call")
            .attr("id", "DIRECT-IN")
            .attr("from", from)
            .attr("t", "1766847151")
            .children([action.build()])
            .build()
    }

    fn register(host: &Host) -> u64 {
        host.call_registry()
            .insert(CallSession::new_outgoing("DIRECT-INGRESS", peer(), own()))
    }

    #[test]
    fn only_omitted_capability_inherits_the_same_devices_preaccept() {
        let host = Host::new();
        let id = register(&host);
        let registry = host.call_registry();
        let device = peer().with_device(4);
        registry.note_peer_capability("DIRECT-INGRESS", id, &device, CapabilityBit::Set);
        let resolve = |bit| registry.resolve_peer_capability("DIRECT-INGRESS", &device, bit);
        assert_eq!(resolve(announced_mlow_bit(None)), CapabilityBit::Set);
        for version in [None, Some("invalid"), Some("1")] {
            let mut node = NodeBuilder::new("capability");
            if let Some(v) = version {
                node = node.attr("ver", v);
            }
            if version != Some("1") {
                node = node.bytes(wacore::stanza::call::CAPABILITY_OFFER.to_vec());
            }
            let node = node.build();
            assert_eq!(
                resolve(announced_mlow_bit(Some(&node.as_node_ref()))),
                CapabilityBit::Clear
            );
        }
    }

    #[tokio::test]
    async fn unknown_namespace_preaccept_caches_only_with_a_trusted_creator() {
        for (valid_creator, opposite_namespace) in [(false, true), (true, true), (true, false)] {
            let host = Host::new();
            register(&host);
            let phone = if opposite_namespace {
                Jid::pn("15550000002")
            } else {
                Jid::new("100000000000099", Server::Lid)
            }
            .with_device(4);
            let node = NodeBuilder::new("call")
                .attr("id", "PENDING-CAPABILITY")
                .attr("from", phone.clone())
                .attr("t", "1766847151")
                .children([NodeBuilder::new("preaccept")
                    .attr("call-id", "DIRECT-INGRESS")
                    .attr("call-creator", if valid_creator { own() } else { peer() })
                    .children([NodeBuilder::new("capability")
                        .attr("ver", "1")
                        .bytes(wacore::stanza::call::CAPABILITY_STANDARD_OPUS_OFFER.to_vec())
                        .build()])
                    .build()])
                .build();
            assert!(
                ingest_direct_call(host.clone(), &node.as_node_ref())
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                host.call_registry().resolve_peer_capability(
                    "DIRECT-INGRESS",
                    &phone,
                    CapabilityBit::Unknown
                ),
                if valid_creator && opposite_namespace {
                    CapabilityBit::Clear
                } else {
                    CapabilityBit::Unknown
                }
            );
            assert!(host.sent.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn service_authority_is_limited_to_matching_unrouted_termination() {
        for (tag, service_id, creator, participant, accepted) in [
            ("terminate", "DIRECT-INGRESS", own(), None, true),
            ("terminate", "FOREIGN", own(), None, false),
            ("terminate", "DIRECT-INGRESS", peer(), None, false),
            (
                "terminate",
                "DIRECT-INGRESS",
                own(),
                Some(Jid::new("100000000000099", Server::Lid)),
                false,
            ),
            ("reject", "DIRECT-INGRESS", own(), None, false),
            ("preaccept", "DIRECT-INGRESS", own(), None, false),
        ] {
            let host = Host::new();
            let generation = register(&host);
            let mut node = stanza(tag, Jid::new(service_id, Server::Call), creator, &[]);
            if let Some(participant) = participant {
                node.attrs.insert("participant", participant);
            }
            let result = ingest_direct_call(host.clone(), &node.as_node_ref())
                .await
                .unwrap();
            assert_eq!(result.is_some(), accepted, "{tag}/{service_id}");
            assert_eq!(
                host.call_registry()
                    .is_current("DIRECT-INGRESS", generation),
                !accepted
            );
            assert!(host.sent.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn forged_terminal_and_preaccept_stanzas_cannot_publish_or_mutate() {
        for tag in ["reject", "terminate", "preaccept"] {
            for forged_creator in [false, true] {
                let host = Host::new();
                let generation = register(&host);
                let stranger = Jid::new("100000000000099", Server::Lid);
                let node = stanza(
                    tag,
                    if forged_creator {
                        peer().with_device(2)
                    } else {
                        stranger.clone()
                    },
                    if forged_creator { stranger } else { own() },
                    &[],
                );
                assert!(
                    ingest_direct_call(host.clone(), &node.as_node_ref())
                        .await
                        .unwrap()
                        .is_none()
                );
                assert!(
                    host.call_registry()
                        .is_current("DIRECT-INGRESS", generation)
                );
                assert!(host.sent.lock().unwrap().is_empty());
            }
        }
    }

    #[tokio::test]
    async fn codec_mismatch_termination_targets_the_service_envelope_participant() {
        let host = Host::new();
        let mut session = CallSession::new_outgoing("DIRECT-INGRESS", peer(), own());
        session.audio_format = Some(wacore::voip_control::MediaAudioFormat::OPUS_16KHZ_60MS);
        host.call_registry().insert(session);
        let participant = peer().with_device(2);
        let node = NodeBuilder::new("call")
            .attr("id", "ROUTED-MISMATCH")
            .attr("from", Jid::new("DIRECT-INGRESS", Server::Call))
            .attr("participant", participant.clone())
            .attr("t", "1766847151")
            .children([NodeBuilder::new("preaccept")
                .attr("call-id", "DIRECT-INGRESS")
                .attr("call-creator", own())
                .children([NodeBuilder::new("audio")
                    .attr("enc", "opus")
                    .attr("rate", "48000")
                    .build()])
                .build()])
            .build();
        assert!(
            ingest_direct_call(host.clone(), &node.as_node_ref())
                .await
                .unwrap()
                .is_none()
        );
        let sent = host.sent.lock().unwrap();
        assert!(sent.iter().any(|node| {
            node.as_node_ref().get_optional_child("terminate").is_some()
                && node
                    .as_node_ref()
                    .get_attr("to")
                    .map(|value| value.as_str().into_owned())
                    == Some(participant.to_string())
        }));
    }

    #[tokio::test]
    async fn rejects_accept_trusted_peer_aliases_and_our_linked_siblings() {
        for sibling in [false, true] {
            let host = Host::new();
            register(&host);
            let phone = Jid::pn(if sibling {
                "15550000001"
            } else {
                "15550000002"
            })
            .with_device(2);
            let expected = if sibling { own() } else { peer() }.with_device(2);
            host.aliases.lock().unwrap().insert(phone.clone(), expected);
            let node = stanza("reject", phone, own(), &[("reason", "decline")]);
            assert!(
                ingest_direct_call(host.clone(), &node.as_node_ref())
                    .await
                    .unwrap()
                    .is_some()
            );
            assert!(host.call_registry().snapshot("DIRECT-INGRESS").is_none());
        }
    }

    #[tokio::test]
    async fn offer_sends_one_distinct_receipt_and_leaves_generic_ack_with_host() {
        let host = Host::new();
        let node = stanza("offer", peer().with_device(2), peer(), &[]);
        let event = ingest_direct_call(host.clone(), &node.as_node_ref())
            .await
            .expect("offer")
            .expect("event");
        assert!(matches!(event.action, CallAction::Offer { .. }));
        assert!(host.call_registry().is_ringing("DIRECT-INGRESS"));
        let sent = host.sent.lock().expect("sent");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].tag.as_ref(), "receipt");
        assert_eq!(
            sent[0]
                .as_node_ref()
                .get_attr("id")
                .map(|v| v.as_str().into_owned()),
            Some("DIRECT-IN".to_owned())
        );
        assert!(sent[0].as_node_ref().get_optional_child("offer").is_some());
    }

    fn offline_offer(queued_secs: &str) -> Node {
        NodeBuilder::new("call")
            .attr("id", "OFFLINE")
            .attr("from", peer())
            .attr("offline", "1")
            .attr("t", "1766847151")
            .attr("e", queued_secs)
            .children([NodeBuilder::new("offer")
                .attr("call-id", "DIRECT-INGRESS")
                .attr("call-creator", peer())
                .attr("caller_pn", "15550000002@s.whatsapp.net")
                .build()])
            .build()
    }

    // A fresh offline offer can ring and be answered, and answering decrypts through the LID,
    // so its identity takes the full migration path. Only a stale replay stays cache-only.
    #[tokio::test]
    async fn only_a_stale_offline_offer_learns_identity_cache_only() {
        let phone = Jid::pn("15550000002");
        for (queued, learning) in [
            ("3", crate::voip::direct::IdentityLearning::Durable),
            ("45", crate::voip::direct::IdentityLearning::CacheOnly),
        ] {
            let host = Host::new();
            let node = offline_offer(queued);
            let call = parse_call_stanza(&node.as_node_ref())
                .expect("parse")
                .expect("call");
            learn_offer_identity(&*host, &call).await.expect("learn");
            assert_eq!(
                *host.learned.lock().expect("learned"),
                vec![(
                    peer(),
                    phone.clone(),
                    learning,
                    crate::voip::direct::CallerUsername::Absent
                )],
                "e={queued}"
            );
        }
    }

    #[tokio::test]
    async fn stale_offline_offer_never_rings_or_sends_a_receipt() {
        let host = Host::new();
        let node = offline_offer("45");
        assert!(
            ingest_direct_call(host.clone(), &node.as_node_ref())
                .await
                .expect("offline")
                .is_none()
        );
        assert!(!host.call_registry().is_ringing("DIRECT-INGRESS"));
        assert!(host.sent.lock().expect("sent").is_empty());
    }

    // WA Web rings an offline-flagged offer that waited under 30 s in the queue
    // (WAWebVoipIncomingOfferRoute.isFreshIncomingOffer reads `e`, not `offline`).
    #[tokio::test]
    async fn fresh_offline_offer_rings_and_sends_its_receipt() {
        let host = Host::new();
        let node = offline_offer("3");
        assert!(
            ingest_direct_call(host.clone(), &node.as_node_ref())
                .await
                .expect("offline")
                .is_some()
        );
        assert!(host.call_registry().is_ringing("DIRECT-INGRESS"));
        let sent = host.sent.lock().expect("sent");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].tag.as_ref(), "receipt");
        // It can be answered, so its identity takes the full path, not the cache-only one.
        assert_eq!(
            *host.learned.lock().expect("learned"),
            vec![(
                peer(),
                Jid::pn("15550000002"),
                crate::voip::direct::IdentityLearning::Durable,
                crate::voip::direct::CallerUsername::Absent
            )]
        );
    }

    #[tokio::test]
    async fn termination_during_receipt_send_suppresses_the_late_offer_event() {
        let host = Host::new();
        let (entered_tx, entered) = async_channel::bounded(1);
        let (release, release_rx) = async_channel::bounded(1);
        *host.receipt_gate.lock().expect("gate") = Some(Gate {
            entered: entered_tx,
            release: release_rx,
        });
        let node = stanza("offer", peer().with_device(2), peer(), &[]);
        let offer_host = host.clone();
        let offer =
            tokio::spawn(async move { ingest_direct_call(offer_host, &node.as_node_ref()).await });
        entered.recv().await.expect("receipt entered");
        let end = stanza("terminate", peer().with_device(2), peer(), &[]);
        assert!(
            ingest_direct_call(host.clone(), &end.as_node_ref())
                .await
                .expect("terminate")
                .is_some()
        );
        release.send(()).await.expect("release");
        assert!(offer.await.expect("task").expect("offer").is_none());
        assert!(!host.call_registry().is_ringing("DIRECT-INGRESS"));
    }

    #[tokio::test]
    async fn a_same_id_redelivery_supersedes_a_suspended_offer_without_stealing_its_marker() {
        let host = Host::new();
        let (entered_tx, entered) = async_channel::bounded(1);
        let (release, release_rx) = async_channel::bounded(1);
        *host.receipt_gate.lock().expect("gate") = Some(Gate {
            entered: entered_tx,
            release: release_rx,
        });
        let node = stanza("offer", peer().with_device(2), peer(), &[]);
        let first_host = host.clone();
        let first =
            tokio::spawn(async move { ingest_direct_call(first_host, &node.as_node_ref()).await });
        entered.recv().await.expect("first receipt entered");
        let newer = stanza("offer", peer().with_device(3), peer(), &[]);
        let accepted = ingest_direct_call(host.clone(), &newer.as_node_ref())
            .await
            .expect("new offer")
            .expect("new event");
        assert_eq!(accepted.from.device, 3);
        release.send(()).await.expect("release first");
        assert!(first.await.expect("task").expect("stale offer").is_none());
        assert!(host.call_registry().is_ringing("DIRECT-INGRESS"));
    }

    #[tokio::test]
    async fn cancelling_a_pending_offer_releases_only_its_own_ringing_marker() {
        let host = Host::new();
        let (entered_tx, entered) = async_channel::bounded(1);
        let (_release, release_rx) = async_channel::bounded(1);
        *host.receipt_gate.lock().expect("gate") = Some(Gate {
            entered: entered_tx,
            release: release_rx,
        });
        let node = stanza("offer", peer().with_device(2), peer(), &[]);
        let first_host = host.clone();
        let first =
            tokio::spawn(async move { ingest_direct_call(first_host, &node.as_node_ref()).await });
        entered.recv().await.expect("receipt entered");
        assert!(host.call_registry().is_ringing("DIRECT-INGRESS"));
        first.abort();
        assert!(first.await.expect_err("cancelled").is_cancelled());
        assert!(!host.call_registry().is_ringing("DIRECT-INGRESS"));
    }

    #[tokio::test]
    async fn full_offer_admission_never_sends_a_receipt_or_publishes_an_offer() {
        let host = Host::new();
        for index in 0..256 {
            assert!(
                host.call_registry()
                    .try_mark_incoming_ringing(&format!("RING-{index}"))
            );
        }
        let node = stanza("offer", peer().with_device(2), peer(), &[]);
        assert!(
            ingest_direct_call(host.clone(), &node.as_node_ref())
                .await
                .expect("overflow")
                .is_none()
        );
        assert!(!host.call_registry().is_ringing("DIRECT-INGRESS"));
        assert!(host.sent.lock().expect("sent").is_empty());
        assert!(host.learned.lock().expect("learned").is_empty());
    }

    #[tokio::test]
    async fn identity_candidate_comes_from_offer_sender_and_never_an_accept() {
        let host = Host::new();
        let phone = Jid::pn("15550000002").with_device(7);
        let sender = peer().with_device(2);
        let creator = Jid::lid("100000000000003");
        let node = stanza(
            "offer",
            sender.clone(),
            creator,
            &[
                ("caller_pn", &phone.to_string()),
                ("username", "synthetic-name"),
            ],
        );
        ingest_direct_call(host.clone(), &node.as_node_ref())
            .await
            .expect("offer");
        assert_eq!(
            *host.learned.lock().expect("learned"),
            vec![(
                sender,
                phone,
                crate::voip::direct::IdentityLearning::Durable,
                crate::voip::direct::CallerUsername::Present
            )]
        );
        let accepted = stanza(
            "accept",
            peer().with_device(2),
            own(),
            &[("caller_pn", "15550000003@s.whatsapp.net")],
        );
        ingest_direct_call(host.clone(), &accepted.as_node_ref())
            .await
            .expect("unmanaged accept");
        assert_eq!(host.learned.lock().expect("learned").len(), 1);
    }

    #[tokio::test]
    async fn disconnect_during_receipt_wait_does_not_publish_or_retain_an_offer() {
        let host = Host::new();
        let (entered_tx, entered) = async_channel::bounded(1);
        let (release, release_rx) = async_channel::bounded(1);
        *host.receipt_gate.lock().expect("gate") = Some(Gate {
            entered: entered_tx,
            release: release_rx,
        });
        let node = stanza("offer", peer().with_device(2), peer(), &[]);
        let first_host = host.clone();
        let first =
            tokio::spawn(async move { ingest_direct_call(first_host, &node.as_node_ref()).await });
        entered.recv().await.expect("receipt entered");
        host.connected.store(false, Ordering::Release);
        release.send(()).await.expect("release receipt");
        assert!(
            first
                .await
                .expect("task")
                .expect("disconnected offer")
                .is_none()
        );
        assert!(!host.call_registry().is_ringing("DIRECT-INGRESS"));
        let node = stanza("offer", peer(), peer(), &[]);
        assert!(matches!(
            ingest_direct_call(host.clone(), &node.as_node_ref()).await,
            Err(CallError::Connect(_))
        ));
        assert_eq!(host.sent.lock().expect("sent").len(), 1);
    }

    #[tokio::test]
    async fn late_sibling_timeout_preserves_the_answered_call() {
        let host = Host::new();
        let winner = peer().with_device(2);
        let sibling = peer().with_device(3);
        let mut outgoing = CallSession::new_outgoing("DIRECT-INGRESS", peer(), own());
        outgoing.ring_devices = vec![winner.clone(), sibling.clone()];
        let generation = host.call_registry().insert(outgoing);
        host.ack_transport.store(true, Ordering::SeqCst);
        let accept = stanza("accept", winner.clone(), own(), &[]);
        ingest_direct_call(host.clone(), &accept.as_node_ref())
            .await
            .unwrap()
            .expect("accepted");
        let answerer = || {
            host.call_registry()
                .answering_device_if_current("DIRECT-INGRESS", generation)
        };
        assert_eq!(answerer().as_ref(), Some(&winner));
        let timeout = |from| stanza("terminate", from, own(), &[("reason", "timeout")]);
        let mut routed = timeout(Jid::new("DIRECT-INGRESS", Server::Call));
        routed.attrs.insert("participant", sibling.clone());
        let phone = Jid::pn("15550000002").with_device(3);
        host.aliases
            .lock()
            .unwrap()
            .insert(phone.clone(), sibling.clone());
        for late in [timeout(sibling), routed, timeout(peer()), timeout(phone)] {
            let result = ingest_call(host.clone(), &late.as_node_ref())
                .await
                .unwrap();
            assert_eq!(answerer().as_ref(), Some(&winner));
            assert!(result.call.is_none());
            assert!(result.notices.is_empty());
            assert!(matches!(result.ack, AckOwnership::Host));
        }
        let end = timeout(winner);
        ingest_direct_call(host.clone(), &end.as_node_ref())
            .await
            .unwrap()
            .expect("winner can terminate");
        assert!(
            !host
                .call_registry()
                .is_current("DIRECT-INGRESS", generation)
        );
    }

    #[tokio::test]
    async fn sibling_timeout_rechecks_the_winner_after_waiting_for_the_transition() {
        let host = Host::new();
        let generation = register(&host);
        let registry = host.call_registry();
        let lock = registry
            .group_transition_lock("DIRECT-INGRESS", generation)
            .unwrap();
        let held = lock.lock().await;
        let late = stanza(
            "terminate",
            peer().with_device(3),
            own(),
            &[("reason", "timeout")],
        );
        let node = late.as_node_ref();
        let mut pending = std::pin::pin!(ingest_direct_call(host.clone(), &node));
        assert!(futures::poll!(pending.as_mut()).is_pending());
        registry.set_answering_device("DIRECT-INGRESS", peer().with_device(2));
        drop(held);
        assert!(pending.await.unwrap().is_none());
        assert!(registry.is_current("DIRECT-INGRESS", generation));
    }

    #[tokio::test]
    async fn sibling_timeout_guard_preserves_authoritative_terminations() {
        for (answered, from, reason) in [
            (false, peer().with_device(3), "timeout"),
            (true, Jid::new("DIRECT-INGRESS", Server::Call), "timeout"),
            (true, peer().with_device(3), "hangup"),
        ] {
            let host = Host::new();
            let generation = register(&host);
            if answered {
                host.call_registry()
                    .set_answering_device("DIRECT-INGRESS", peer().with_device(2));
            }
            let end = stanza("terminate", from, own(), &[("reason", reason)]);
            ingest_direct_call(host.clone(), &end.as_node_ref())
                .await
                .unwrap()
                .expect("terminal event");
            assert!(
                !host
                    .call_registry()
                    .is_current("DIRECT-INGRESS", generation)
            );
        }
    }

    #[tokio::test]
    async fn a_foreign_accept_cannot_choose_the_answering_device() {
        let host = Host::new();
        let generation = register(&host);
        let fake = Jid::lid("100000000000003").with_device(7);
        let node = stanza("accept", fake, own(), &[]);
        assert!(
            ingest_direct_call(host.clone(), &node.as_node_ref())
                .await
                .expect("refused")
                .is_none()
        );
        let session = host
            .call_registry()
            .snapshot_if_current("DIRECT-INGRESS", generation)
            .expect("same call");
        assert!(session.answering_device.is_none());
        assert!(host.sent.lock().expect("sent").is_empty());
    }

    #[tokio::test]
    async fn trusted_namespace_lookup_preserves_the_device_and_rechecks_generation() {
        let host = Host::new();
        register(&host);
        let phone = Jid::pn("15550000002").with_device(7);
        host.aliases
            .lock()
            .expect("aliases")
            .insert(phone.clone(), peer().with_device(7));
        let (entered_tx, entered) = async_channel::bounded(1);
        let (release, release_rx) = async_channel::bounded(1);
        *host.alias_gate.lock().expect("gate") = Some(Gate {
            entered: entered_tx,
            release: release_rx,
        });
        let node = stanza("accept", phone, own(), &[]);
        let accept_host = host.clone();
        let accepting =
            tokio::spawn(async move { ingest_direct_call(accept_host, &node.as_node_ref()).await });
        entered.recv().await.expect("identity lookup entered");
        let replacement = register(&host);
        release.send(()).await.expect("release lookup");
        assert!(
            accepting
                .await
                .expect("task")
                .expect("stale answer")
                .is_none()
        );
        let current = host
            .call_registry()
            .snapshot_if_current("DIRECT-INGRESS", replacement)
            .expect("replacement");
        assert!(current.answering_device.is_none());
        assert!(host.sent.lock().expect("sent").is_empty());
    }

    #[tokio::test]
    async fn namespace_lookup_from_a_previous_connection_cannot_publish_a_preaccept() {
        let host = Host::new();
        register(&host);
        let phone = Jid::pn("15550000002").with_device(2);
        host.aliases
            .lock()
            .expect("aliases")
            .insert(phone.clone(), peer().with_device(2));
        let (entered_tx, entered) = async_channel::bounded(1);
        let (release, release_rx) = async_channel::bounded(1);
        *host.alias_gate.lock().expect("gate") = Some(Gate {
            entered: entered_tx,
            release: release_rx,
        });
        let node = stanza("preaccept", phone, own(), &[]);
        let previous_host = host.clone();
        let previous =
            tokio::spawn(
                async move { ingest_direct_call(previous_host, &node.as_node_ref()).await },
            );
        entered.recv().await.expect("lookup entered");
        crate::voip::direct::disconnect(&*host);
        let replacement = register(&host);
        release.send(()).await.expect("release lookup");
        assert!(
            previous
                .await
                .expect("task")
                .expect("previous connection")
                .is_none()
        );
        assert!(
            host.call_registry()
                .is_current("DIRECT-INGRESS", replacement)
        );
        assert!(host.sent.lock().expect("sent").is_empty());
    }

    #[tokio::test]
    async fn sibling_dismiss_stops_before_a_second_write_after_reconnect() {
        let host = Host::new();
        let mut outgoing = CallSession::new_outgoing("DIRECT-INGRESS", peer(), own());
        outgoing.ring_devices = vec![peer(), peer().with_device(2), peer().with_device(3)];
        host.call_registry().insert(outgoing);
        let (entered_tx, entered) = async_channel::bounded(1);
        let (release, release_rx) = async_channel::bounded(1);
        *host.receipt_gate.lock().expect("gate") = Some(Gate {
            entered: entered_tx,
            release: release_rx,
        });
        let node = stanza("reject", peer(), own(), &[]);
        let previous_host = host.clone();
        let previous =
            tokio::spawn(
                async move { ingest_direct_call(previous_host, &node.as_node_ref()).await },
            );
        entered.recv().await.expect("first sibling write entered");
        crate::voip::direct::disconnect(&*host);
        let replacement = register(&host);
        release.send(()).await.expect("release sibling write");
        assert!(
            previous
                .await
                .expect("task")
                .expect("previous connection")
                .is_none()
        );
        assert_eq!(host.sent.lock().expect("sent").len(), 1);
        assert!(
            host.call_registry()
                .is_current("DIRECT-INGRESS", replacement)
        );
    }

    #[tokio::test]
    async fn device_busy_keeps_the_call_but_decline_retires_it() {
        let host = Host::new();
        let generation = register(&host);
        let busy = stanza(
            "reject",
            peer().with_device(2),
            own(),
            &[("reason", "busy")],
        );
        ingest_direct_call(host.clone(), &busy.as_node_ref())
            .await
            .expect("device busy");
        assert!(
            host.call_registry()
                .is_current("DIRECT-INGRESS", generation)
        );
        let declined = stanza("reject", peer().with_device(2), own(), &[]);
        ingest_direct_call(host.clone(), &declined.as_node_ref())
            .await
            .expect("decline");
        assert!(
            host.call_registry()
                .generation_of("DIRECT-INGRESS")
                .is_none()
        );
    }

    #[tokio::test]
    async fn sibling_timeout_after_answer_keeps_the_session_and_winner_timeout_ends_it() {
        use wacore::voip_control::CallPhase;

        let host = Host::new();
        let mut outgoing = CallSession::new_outgoing("DIRECT-INGRESS", peer(), own());
        outgoing.ring_devices = vec![peer().with_device(2), peer().with_device(3)];
        let _ = outgoing.transition_to(CallPhase::Calling);
        let generation = host.call_registry().insert(outgoing);
        host.call_registry()
            .set_answering_device("DIRECT-INGRESS", peer().with_device(2));
        assert!(
            host.call_registry()
                .transition("DIRECT-INGRESS", CallPhase::Connecting)
        );

        let sibling_timeout = stanza(
            "terminate",
            peer().with_device(3),
            own(),
            &[("reason", "timeout")],
        );
        assert!(
            ingest_direct_call(host.clone(), &sibling_timeout.as_node_ref())
                .await
                .expect("sibling timeout terminate")
                .is_none(),
            "a late sibling timeout must not surface as a terminal call event"
        );
        assert_eq!(
            host.call_registry()
                .answering_device_if_current("DIRECT-INGRESS", generation),
            Some(peer().with_device(2))
        );
        assert!(
            host.call_registry()
                .is_current("DIRECT-INGRESS", generation)
        );
        assert_eq!(
            host.call_registry()
                .snapshot("DIRECT-INGRESS")
                .expect("answered session")
                .ring_devices,
            vec![peer().with_device(2), peer().with_device(3)]
        );
        assert!(host.sent.lock().expect("sent").is_empty());

        let winner_timeout = stanza(
            "terminate",
            peer().with_device(2),
            own(),
            &[("reason", "timeout")],
        );
        assert!(
            ingest_direct_call(host.clone(), &winner_timeout.as_node_ref())
                .await
                .expect("winner timeout terminate")
                .is_some()
        );
        assert!(
            host.call_registry()
                .generation_of("DIRECT-INGRESS")
                .is_none()
        );
        assert!(host.sent.lock().expect("sent").is_empty());
    }

    #[tokio::test]
    async fn timeout_terminate_before_answer_dismisses_the_other_rung_device_and_ends_the_call() {
        use wacore::voip_control::CallPhase;

        let host = Host::new();
        let mut outgoing = CallSession::new_outgoing("DIRECT-INGRESS", peer(), own());
        outgoing.ring_devices = vec![peer().with_device(2), peer().with_device(3)];
        let _ = outgoing.transition_to(CallPhase::Calling);
        host.call_registry().insert(outgoing);

        let timeout = stanza(
            "terminate",
            peer().with_device(3),
            own(),
            &[("reason", "timeout")],
        );
        assert!(
            ingest_direct_call(host.clone(), &timeout.as_node_ref())
                .await
                .expect("timeout terminate")
                .is_some()
        );
        assert!(
            host.call_registry()
                .generation_of("DIRECT-INGRESS")
                .is_none()
        );

        let sent = host.sent.lock().expect("sent");
        assert_eq!(sent.len(), 1);
        let node = sent[0].as_node_ref();
        assert_eq!(
            node.get_attr("to").map(|value| value.as_str().into_owned()),
            Some(peer().with_device(2).to_string())
        );
        let terminate = node
            .get_optional_child("terminate")
            .expect("dismiss terminate");
        assert_eq!(
            terminate
                .get_attr("reason")
                .map(|value| value.as_str().into_owned()),
            Some("timeout".to_owned())
        );
        assert_eq!(
            terminate
                .get_attr("call-id")
                .map(|value| value.as_str().into_owned()),
            Some("DIRECT-INGRESS".to_owned())
        );
        assert_eq!(
            terminate
                .get_attr("call-creator")
                .map(|value| value.as_str().into_owned()),
            Some(own().to_string())
        );
    }

    async fn gated_timeout_dismissal(
        host: &Arc<Host>,
    ) -> (
        u64,
        Arc<AtomicBool>,
        tokio::task::JoinHandle<Result<Option<IncomingCall>, CallError>>,
    ) {
        use wacore::voip_control::CallPhase;

        let mut outgoing = CallSession::new_outgoing("DIRECT-INGRESS", peer(), own());
        outgoing.ring_devices = vec![peer().with_device(2), peer().with_device(3)];
        let _ = outgoing.transition_to(CallPhase::Calling);
        let generation = host.call_registry().insert(outgoing);
        let ended = Arc::new(AtomicBool::new(false));
        {
            let ended = ended.clone();
            host.call_registry()
                .set_ended_notify("DIRECT-INGRESS", generation, move || {
                    ended.store(true, Ordering::SeqCst);
                });
        }
        let (entered_tx, entered) = async_channel::bounded(1);
        let (_release, release_rx) = async_channel::bounded(1);
        *host.receipt_gate.lock().expect("gate") = Some(Gate {
            entered: entered_tx,
            release: release_rx,
        });
        let timeout = stanza(
            "terminate",
            peer().with_device(3),
            own(),
            &[("reason", "timeout")],
        );
        let ingesting_host = Arc::clone(host);
        let ingesting = tokio::spawn(async move {
            ingest_direct_call(ingesting_host, &timeout.as_node_ref()).await
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), entered.recv())
            .await
            .expect("dismiss checkpoint timed out")
            .expect("dismiss write entered");
        let sent = host.sent.lock().expect("sent");
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0]
                .as_node_ref()
                .get_attr("to")
                .map(|value| value.as_str().into_owned()),
            Some(peer().with_device(2).to_string()),
            "the gate must hold the sibling fanout write, not another callback"
        );
        drop(sent);
        (generation, ended, ingesting)
    }

    #[tokio::test]
    async fn cancelling_timeout_dismissal_retires_the_authorized_generation() {
        let host = Host::new();
        let (generation, ended, ingesting) = gated_timeout_dismissal(&host).await;
        ingesting.abort();
        assert!(ingesting.await.expect_err("cancelled").is_cancelled());
        assert!(
            host.call_registry()
                .generation_of("DIRECT-INGRESS")
                .is_none(),
            "without a replacement the cancelled dismissal must retire its generation"
        );
        assert!(
            !host
                .call_registry()
                .is_current("DIRECT-INGRESS", generation)
        );
        assert!(
            ended.load(Ordering::SeqCst),
            "cleanup must signal terminal completion for the authorized generation"
        );
    }

    #[tokio::test]
    async fn cancelling_timeout_dismissal_preserves_a_replacement_generation() {
        let host = Host::new();
        let (generation, _ended, ingesting) = gated_timeout_dismissal(&host).await;
        let replacement =
            host.call_registry()
                .insert(CallSession::new_outgoing("DIRECT-INGRESS", peer(), own()));
        ingesting.abort();
        assert!(ingesting.await.expect_err("cancelled").is_cancelled());
        assert_eq!(
            host.call_registry().generation_of("DIRECT-INGRESS"),
            Some(replacement),
            "cleanup for the authorized generation must not retire its replacement"
        );
        assert!(
            !host
                .call_registry()
                .is_current("DIRECT-INGRESS", generation)
        );
    }

    #[tokio::test]
    async fn terminate_after_answer_does_not_report_a_stale_marker_as_missed() {
        let host = Host::new();
        host.call_registry()
            .insert(CallSession::new_incoming("DIRECT-INGRESS", peer(), peer()));
        let stale = host
            .call_registry()
            .admit_incoming_offer("DIRECT-INGRESS")
            .expect("stale marker admitted");
        assert_ne!(
            Some(stale),
            host.call_registry().generation_of("DIRECT-INGRESS")
        );

        let terminate = stanza("terminate", peer().with_device(2), peer(), &[]);
        let ingested = ingest_call(host.clone(), &terminate.as_node_ref())
            .await
            .expect("terminate");
        assert!(ingested.notices.is_empty());
        assert!(!host.call_registry().is_ringing("DIRECT-INGRESS"));
        assert!(
            host.call_registry()
                .generation_of("DIRECT-INGRESS")
                .is_none()
        );
    }

    #[tokio::test]
    async fn timeout_terminate_scope_only_matches_direct_outgoing_generations() {
        let action = CallAction::Terminate {
            call_id: "DIRECT-INGRESS".to_owned(),
            call_creator: own(),
            reason: Some("timeout".to_owned()),
            duration: None,
            audio_duration: None,
        };
        let decide = |host: &Host, generation: u64, sender: &Jid| {
            timeout_terminate_scope(host, "DIRECT-INGRESS", generation, sender, &action)
        };
        let sibling = peer().with_device(3);

        let host = Host::new();
        let direct =
            host.call_registry()
                .insert(CallSession::new_outgoing("DIRECT-INGRESS", peer(), own()));
        assert_eq!(
            decide(&host, direct, &sibling),
            TimeoutTerminateScope::DirectOutgoingPending(direct)
        );
        host.call_registry()
            .set_answering_device("DIRECT-INGRESS", peer().with_device(2));
        assert_eq!(
            decide(&host, direct, &sibling),
            TimeoutTerminateScope::DirectOutgoingAnswered(direct)
        );
        assert_eq!(
            decide(&host, direct, &peer().with_device(2)),
            TimeoutTerminateScope::Other
        );
        assert_eq!(
            decide(&host, direct, &Jid::new("DIRECT-INGRESS", Server::Call)),
            TimeoutTerminateScope::Other
        );
        let replacement =
            host.call_registry()
                .insert(CallSession::new_outgoing("DIRECT-INGRESS", peer(), own()));
        assert_eq!(
            decide(&host, direct, &sibling),
            TimeoutTerminateScope::Other
        );
        assert_eq!(
            decide(&host, replacement, &sibling),
            TimeoutTerminateScope::DirectOutgoingPending(replacement)
        );

        let host = Host::new();
        let group_outgoing = host.call_registry().insert_group(CallSession::new_outgoing(
            "DIRECT-INGRESS",
            Jid::new("DIRECT-INGRESS", Server::Call),
            own(),
        ));
        host.call_registry()
            .set_answering_device("DIRECT-INGRESS", peer().with_device(2));
        assert_eq!(
            decide(&host, group_outgoing, &sibling),
            TimeoutTerminateScope::Other
        );

        let host = Host::new();
        let group_incoming = host.call_registry().insert_group(CallSession::new_incoming(
            "DIRECT-INGRESS",
            Jid::new("DIRECT-INGRESS", Server::Call),
            own(),
        ));
        host.call_registry()
            .set_answering_device("DIRECT-INGRESS", peer().with_device(2));
        assert_eq!(
            decide(&host, group_incoming, &sibling),
            TimeoutTerminateScope::Other
        );

        let host = Host::new();
        let direct_incoming =
            host.call_registry()
                .insert(CallSession::new_incoming("DIRECT-INGRESS", peer(), own()));
        host.call_registry()
            .set_answering_device("DIRECT-INGRESS", peer().with_device(2));
        assert_eq!(
            decide(&host, direct_incoming, &sibling),
            TimeoutTerminateScope::Other
        );
    }

    #[tokio::test]
    async fn sibling_reject_keeps_an_incoming_call_ringing() {
        let host = Host::new();
        let generation = host.call_registry().insert(CallSession::new_incoming(
            "DIRECT-INGRESS",
            peer().with_device(1),
            peer(),
        ));
        let sibling = Jid::lid("100000000000001").with_device(5);
        let declined = stanza("reject", sibling, peer(), &[("reason", "unavailable")]);
        ingest_direct_call(host.clone(), &declined.as_node_ref())
            .await
            .expect("sibling reject");
        assert!(
            host.call_registry()
                .is_current("DIRECT-INGRESS", generation),
            "another device's reject must not end an incoming call"
        );
    }

    #[tokio::test]
    async fn typed_video_and_group_offers_are_rejected_without_ack_or_state_mutation() {
        let host = Host::new();
        let generation = register(&host);
        let node = stanza(
            "video",
            peer().with_device(2),
            own(),
            &[("state", "11"), ("dec", "H264")],
        );
        let group = stanza(
            "offer",
            peer(),
            peer(),
            &[("group-jid", "100000000000001-100000000000002@g.us")],
        );
        for unsupported in [node, group] {
            assert!(matches!(
                ingest_direct_call(host.clone(), &unsupported.as_node_ref()).await,
                Err(CallError::Media(_))
            ));
        }
        assert!(
            host.call_registry()
                .is_current("DIRECT-INGRESS", generation)
        );
        assert!(host.sent.lock().expect("sent").is_empty());
    }

    #[tokio::test]
    async fn generic_ingest_reports_offline_and_elsewhere_outcomes_as_notices() {
        use crate::voip::call_ingress::CallNotice;
        let host = Host::new();
        let offline = NodeBuilder::new("call")
            .attr("id", "OFFLINE-NOTICE")
            .attr("from", peer())
            .attr("offline", "1")
            // A minute in the offline queue: stale, so it never rings.
            .attr("e", "60")
            .attr("t", "1766847151")
            .children([NodeBuilder::new("offer")
                .attr("call-id", "DIRECT-INGRESS")
                .attr("call-creator", peer())
                .build()])
            .build();
        let ingested = ingest_call(host.clone(), &offline.as_node_ref())
            .await
            .expect("offline offer");
        assert!(ingested.call.is_none());
        assert_eq!(ingested.ack, AckOwnership::Host);
        assert!(matches!(
            ingested.notices.as_slice(),
            [CallNotice::Missed(_)]
        ));

        let offer = stanza("offer", peer().with_device(2), peer(), &[]);
        assert!(
            ingest_call(host.clone(), &offer.as_node_ref())
                .await
                .expect("offer")
                .call
                .is_some()
        );
        let elsewhere = stanza(
            "terminate",
            peer().with_device(2),
            peer(),
            &[("reason", "accepted_elsewhere")],
        );
        let ingested = ingest_call(host.clone(), &elsewhere.as_node_ref())
            .await
            .expect("terminate");
        assert!(matches!(
            ingested.notices.as_slice(),
            [CallNotice::EndedElsewhere(_)]
        ));
        assert!(!host.call_registry().is_ringing("DIRECT-INGRESS"));
    }

    // WA Web dedups its stale missed log only by enc fingerprint, and only for a
    // nonempty direct `<enc>` child. A repeated encrypted stale offer surfaces one
    // notice per host; an enc-less redelivery surfaces every time. Learning stays
    // per delivery. The fingerprint set survives a reconnect, and a second host
    // (another account scope) makes its own claim.
    #[tokio::test]
    async fn duplicate_stale_offer_dedups_by_enc_fingerprint() {
        use crate::voip::call_ingress::CallNotice;

        let stale = |stanza_id: &str, enc: Option<&[u8]>| {
            let mut children = Vec::new();
            if let Some(enc) = enc {
                children.push(NodeBuilder::new("enc").bytes(enc.to_vec()).build());
            }
            NodeBuilder::new("call")
                .attr("id", stanza_id)
                .attr("from", peer())
                .attr("offline", "1")
                .attr("e", "45")
                .attr("t", "1766847151")
                .children([NodeBuilder::new("offer")
                    .attr("call-id", "DIRECT-STALE-DUP")
                    .attr("call-creator", peer())
                    .attr("caller_pn", "15550000002@s.whatsapp.net")
                    .children(children)
                    .build()])
                .build()
        };
        let enc_a = Some(&b"synthetic-enc-a"[..]);
        let host = Host::new();
        let mut missed = 0;
        for (stanza_id, enc) in [
            ("OFFLINE-DUP-1", enc_a),
            ("OFFLINE-DUP-1", enc_a),
            ("OFFLINE-DUP-2", enc_a),
            ("OFFLINE-DUP-3", Some(&b"synthetic-enc-b"[..])),
            ("OFFLINE-LESS-1", None),
            ("OFFLINE-LESS-2", None),
        ] {
            let ingested = ingest_call(host.clone(), &stale(stanza_id, enc).as_node_ref())
                .await
                .expect("stale offer");
            assert!(ingested.call.is_none());
            assert_eq!(
                ingested.ack,
                AckOwnership::Host,
                "each delivery keeps its own ack ownership"
            );
            missed += ingested
                .notices
                .iter()
                .filter(|notice| matches!(notice, CallNotice::Missed(_)))
                .count();
        }
        assert_eq!(
            missed, 4,
            "one notice per enc payload, plus every enc-less delivery"
        );
        assert_eq!(
            host.learned.lock().expect("learned").len(),
            6,
            "learning stays per delivery; only the notice dedups"
        );

        crate::voip::direct::disconnect(&*host);
        let ingested = ingest_call(host.clone(), &stale("OFFLINE-DUP-4", enc_a).as_node_ref())
            .await
            .expect("stale offer after reconnect");
        assert!(ingested.notices.is_empty());
        assert_eq!(host.learned.lock().expect("learned").len(), 7);

        let other_host = Host::new();
        let ingested = ingest_call(
            other_host.clone(),
            &stale("OFFLINE-DUP-1", enc_a).as_node_ref(),
        )
        .await
        .expect("stale offer on another host");
        assert!(matches!(
            ingested.notices.as_slice(),
            [CallNotice::Missed(_)]
        ));
    }

    // The claim lands after learning, with no await in between. A delivery
    // cancelled while learning claims nothing, so its redelivery surfaces. A
    // transient learn failure still surfaces and claims, and the next duplicate
    // learns again without surfacing a second notice.
    #[tokio::test]
    async fn stale_claim_survives_cancellation_during_learning() {
        use crate::voip::call_ingress::CallNotice;

        let stale = |stanza_id: &str| {
            NodeBuilder::new("call")
                .attr("id", stanza_id)
                .attr("from", peer())
                .attr("offline", "1")
                .attr("e", "45")
                .attr("t", "1766847151")
                .children([NodeBuilder::new("offer")
                    .attr("call-id", "DIRECT-STALE-CANCEL")
                    .attr("call-creator", peer())
                    .attr("caller_pn", "15550000002@s.whatsapp.net")
                    .children([NodeBuilder::new("enc")
                        .bytes(b"synthetic-enc-a".to_vec())
                        .build()])
                    .build()])
                .build()
        };
        let host = Host::new();
        let (entered_tx, entered) = async_channel::bounded(1);
        let (release, release_rx) = async_channel::bounded(1);
        *host.learn_gate.lock().expect("gate") = Some(Gate {
            entered: entered_tx,
            release: release_rx,
        });
        let cancelled_host = host.clone();
        let node = stale("OFFLINE-CANCEL-1");
        let task =
            tokio::spawn(async move { ingest_call(cancelled_host, &node.as_node_ref()).await });
        entered.recv().await.expect("learn entered");
        task.abort();
        assert!(task.await.is_err(), "delivery cancelled during learning");
        assert!(host.learned.lock().expect("learned").is_empty());

        host.fail_next_learn.store(true, Ordering::Release);
        let ingested = ingest_call(host.clone(), &stale("OFFLINE-CANCEL-2").as_node_ref())
            .await
            .expect("redelivery after cancellation");
        assert!(matches!(
            ingested.notices.as_slice(),
            [CallNotice::Missed(_)]
        ));
        assert!(
            host.learned.lock().expect("learned").is_empty(),
            "learn failed transiently on the redelivery"
        );

        let ingested = ingest_call(host.clone(), &stale("OFFLINE-CANCEL-3").as_node_ref())
            .await
            .expect("duplicate after failed learn");
        assert!(ingested.notices.is_empty());
        assert_eq!(
            host.learned.lock().expect("learned").len(),
            1,
            "the duplicate learns again and recovers the mapping"
        );
        drop(release);
    }

    #[tokio::test]
    async fn typed_controls_are_acked_by_the_engine_even_without_a_call() {
        let host = Host::new();
        let mut node = wacore::stanza::group_call::build_screen_share(
            "DIRECT-INGRESS",
            &own(),
            &peer(),
            "SHARE-IN",
            wacore::types::group_call::ScreenShareState::Started,
            None,
        )
        .expect("screen share");
        node.attrs.insert("from", peer().with_device(2));
        node.attrs.insert("t", "1766847151");
        let ingested = ingest_call(host.clone(), &node.as_node_ref())
            .await
            .expect("screen share");
        assert_eq!(ingested.ack, AckOwnership::Engine);
        assert!(ingested.call.is_none());
        let sent = host.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].tag.as_ref(), "ack");
        assert_eq!(
            sent[0]
                .as_node_ref()
                .get_attr("type")
                .map(|value| value.as_str().into_owned()),
            Some("screen_share".to_owned())
        );
    }

    #[tokio::test]
    async fn a_host_without_group_support_refuses_group_stanzas_unapplied() {
        let host = Host::new();
        let mut node = wacore::stanza::group_call::build_raise_hand(
            "DIRECT-INGRESS",
            &own(),
            &peer(),
            "HAND-IN",
            true,
        )
        .expect("raise hand");
        node.attrs
            .insert("from", Jid::new("DIRECT-INGRESS", Server::Call));
        node.attrs.insert("t", "1766847151");
        assert!(
            parse_call_stanza(&node.as_node_ref())
                .expect("parses")
                .is_some()
        );
        assert!(matches!(
            ingest_call(host.clone(), &node.as_node_ref()).await,
            Err(CallError::Media(_))
        ));
        assert!(host.sent.lock().unwrap().is_empty());
    }
}
