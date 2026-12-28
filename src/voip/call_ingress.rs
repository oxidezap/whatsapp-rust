//! Host-generic `<call>` ingress: the one place a received call stanza is authenticated, applied
//! to the registry and turned into what the host must surface.
//!
//! The native stanza handler and an external host (whose socket and Signal store live elsewhere)
//! both enter here, so a protocol fix lands once. What stays with each host is only what it owns:
//! its event bus, its own offer bookkeeping and its generic transport `<ack>`, which it sends
//! unless [`Ingested::ack`] hands that stanza to the engine.

use std::sync::Arc;

use log::{debug, warn};
use wacore::message_processing::EncType;
use wacore::messages::MessageUtils;
use wacore::stanza::call::{
    TERMINATE_REASON_GROUP_CALL_ENDED, TERMINATE_REASON_TIMEOUT, VideoStateParams,
    build_video_state, elsewhere_outcome, parse_call_stanza,
};
use wacore::stanza::group_call::build_call_control_ack;
use wacore::types::call::VideoState;
use wacore::types::call::{
    CallAction, CallActionTag, CallEndedElsewhere, IncomingCall, MissedCall, MissedReason,
};
use wacore::types::group_call::{GroupCallEncRekey, ScreenShareState, WaitingRoom};
use wacore::voip_control::CallEvent;
use wacore::voip_control::control::VideoControl;
use wacore::voip_control::group::GroupStateApply;
use wacore_binary::{Jid, NodeRef, Server};
use zeroize::Zeroizing;

use super::direct::DirectCallHost;
use super::direct_control::DirectTeardown;
use super::direct_ingress::{
    AckOwnership, AnswerAuthorization, PendingOffer, TimeoutTerminateScope, apply_answer,
    apply_video_state, authorize_answer, canonical_call_identity, is_call_service_sender,
    is_late_sibling_timeout_sender, learn_offer_identity, reject_is_device_busy,
    routed_call_sender, send_offer_receipt, timeout_terminate_scope,
};
use crate::client::CallError;
use crate::handlers::call::pending_offers::{
    stale_claim_key, stale_notice_outcome, stale_offer_enc_bytes,
};

/// A call outcome the host surfaces next to (and before) the stanza's own call event.
#[derive(Debug)]
#[non_exhaustive]
pub enum CallNotice {
    /// An offer replayed from the offline queue, or a ringing call the peer ended unanswered.
    Missed(MissedCall),
    /// A ringing call another of this account's devices answered or declined.
    EndedElsewhere(CallEndedElsewhere),
}

/// What one ingested `<call>` stanza produced.
#[derive(Debug)]
#[non_exhaustive]
pub struct Ingested {
    /// Outcomes to surface before [`call`](Self::call).
    pub notices: Vec<CallNotice>,
    /// The authenticated, committed call event to surface, if any.
    pub call: Option<IncomingCall>,
    /// Group controls that arrived before their offer and were applied once it did. Surface them
    /// after [`call`](Self::call), in order.
    pub controls: Vec<IncomingCall>,
    /// Whether the host still owes the stanza its generic `<ack>`.
    pub ack: AckOwnership,
    /// Why a live offer was dropped under [`IdentityFailure::DropOffer`].
    pub(crate) identity_error: Option<CallError>,
}

impl Ingested {
    fn new(ack: AckOwnership) -> Self {
        Self {
            notices: Vec::new(),
            call: None,
            controls: Vec::new(),
            ack,
            identity_error: None,
        }
    }
}

/// What a live offer does when the host fails to learn its caller's LID-PN mapping.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdentityFailure {
    /// Log it and ring anyway, as the native handler always has.
    Ring,
    /// Drop the offer (and its ringing token) and report the error: the legacy `direct::ingest`
    /// contract, whose callers may rely on the mapping being in place before they answer.
    DropOffer,
}

/// Stanzas whose handling commits group state or needs [`GroupCallHost`](super::direct::GroupCallHost)
/// capabilities (the early ack and epoch fan-out of a rekey request).
pub(crate) fn needs_group_host(host: &dyn DirectCallHost, call: &IncomingCall) -> bool {
    call.group.is_some()
        || matches!(
            &call.action,
            CallAction::Offer {
                group_jid: Some(_),
                ..
            } | CallAction::OfferNotice { is_group: true, .. }
                | CallAction::GroupUpdate { .. }
                | CallAction::EncRekey { .. }
                | CallAction::WaitingRoomUpdate { .. }
                | CallAction::RaiseHand { .. }
        )
        || host.call_registry().is_group_call(call.action.call_id())
}

/// The action the parser dispatches: the first child with a recognized action tag, skipping
/// unknown children before it.
fn dispatched_action<'a>(nr: &'a NodeRef<'_>) -> Option<(&'a str, CallActionTag)> {
    nr.children()?.iter().find_map(|child| {
        CallActionTag::try_from(child.tag.as_ref())
            .ok()
            .map(|tag| (child.tag.as_ref(), tag))
    })
}

/// The action child whose ack must be typed, if the dispatched action is one. A typed child
/// trailing some other action is never applied, so it must not decide the ack either.
fn typed_control_type<'a>(nr: &'a NodeRef<'_>) -> Option<&'a str> {
    dispatched_action(nr)
        .filter(|(_, tag)| {
            matches!(
                tag,
                CallActionTag::WaitingRoomUpdate
                    | CallActionTag::RaiseHand
                    | CallActionTag::ScreenShare
                    | CallActionTag::GroupUpdate
            )
        })
        .map(|(name, _)| name)
}

/// Whether the stanza is an `<enc_rekey>`. It is receipt-bearing: WA Web never acks it, and
/// answers with a receipt (or an `enc_rekey_retry` receipt) once it has tried to decrypt the
/// epoch (`WAWebHandleVoipCall` ENC_REKEY branch returns NO_ACK). One that fails to parse gets
/// nothing at all, as its `parseCallNode` failure also returns NO_ACK.
fn is_enc_rekey(nr: &NodeRef<'_>) -> bool {
    dispatched_action(nr).is_some_and(|(_, tag)| tag == CallActionTag::EncRekey)
}

/// Whether the engine, not the host, acknowledges this stanza whatever it turns out to contain.
pub(crate) fn engine_owns_ack(nr: &NodeRef<'_>) -> bool {
    typed_control_type(nr).is_some()
        || is_enc_rekey(nr)
        || dispatched_action(nr).is_some_and(|(_, tag)| tag == CallActionTag::VideoState)
}

/// Apply one received `<call>` stanza.
///
/// `check_connection` fences the host's own liveness across the awaits: an external host can go
/// away mid-stanza without a reconnect bumping the call epoch. The native handler only runs on a
/// live read loop and passes `false`.
pub(crate) async fn ingest_stanza(
    host: Arc<dyn DirectCallHost>,
    nr: &NodeRef<'_>,
    check_connection: bool,
) -> Ingested {
    ingest_stanza_observed(
        host,
        nr,
        check_connection,
        IdentityFailure::Ring,
        &mut |_| {},
    )
    .await
}

/// [`ingest_stanza`], telling `on_accepted` about a live stanza once it parsed and passed sender
/// authorization (and, for an offer, once the registry admitted it), before the first receipt or
/// identity-learning await. A host's own offer bookkeeping belongs there: a malformed, forged or
/// refused stanza with the same call id must not touch it.
pub(crate) async fn ingest_stanza_observed(
    host: Arc<dyn DirectCallHost>,
    nr: &NodeRef<'_>,
    check_connection: bool,
    identity_failure: IdentityFailure,
    on_accepted: &mut (dyn FnMut(&IncomingCall) + Send),
) -> Ingested {
    let epoch = host.call_state().epoch();
    let live = || {
        host.call_state().ensure_epoch(epoch).is_ok() && (!check_connection || host.is_connected())
    };
    let typed_control_type = typed_control_type(nr);
    // WA Web acks every non-receipt call action with `type=<action tag>`
    // (WAWebHandleVoipCall, ack builder fed `payloadTag`).
    let mut typed_control_ack =
        typed_control_type.and_then(|action_type| build_call_control_ack(nr, action_type));
    let mut typed_control_acked = false;
    let mut out = Ingested::new(if typed_control_type.is_some() || is_enc_rekey(nr) {
        // These actions require a typed ACK, or (an enc_rekey) a receipt and no ACK. Never let
        // the host send its generic ACK, including when parsing fails or the typed send itself
        // fails.
        AckOwnership::Engine
    } else {
        AckOwnership::Host
    });
    let mut call = match parse_call_stanza(nr) {
        Ok(Some(call)) => call,
        Ok(None) => {
            if let Some(ack) = typed_control_ack.take()
                && let Err(error) = host.send_node(ack).await
            {
                warn!("call: failed to acknowledge unrecognized typed control: {error}");
            }
            debug!("call: ignoring unrecognized action (forward-compat)");
            return out;
        }
        Err(e) => {
            if let Some(ack) = typed_control_ack.take()
                && let Err(error) = host.send_node(ack).await
            {
                warn!("call: failed to acknowledge malformed typed control: {error}");
            }
            warn!("call: failed to parse stanza: {e}");
            return out;
        }
    };
    let (direct_accept, direct_accept_alias) = match authorize_answer(&*host, &mut call, nr).await {
        AnswerAuthorization::Continue { answer, alias } => (answer, alias),
        AnswerAuthorization::Observe => {
            out.call = Some(call);
            return out;
        }
        AnswerAuthorization::Ignore => return out,
    };
    if !live() {
        return out;
    }
    // Name the generation this stanza was received for before any await: a call that ends
    // while the early ack below is on the wire can be replaced under the same id, and the
    // stale check further down must compare against the call the sender meant.
    let is_terminate = matches!(&call.action, CallAction::Terminate { .. });
    let is_group_transition = matches!(
        &call.action,
        CallAction::GroupUpdate { .. }
            | CallAction::EncRekey { .. }
            | CallAction::WaitingRoomUpdate { .. }
            | CallAction::RaiseHand { .. }
            | CallAction::ScreenShare { .. }
            | CallAction::MuteV2 { .. }
    ) || is_terminate;
    let group_transition = if is_group_transition {
        host.call_registry()
            .current_group_transition(call.action.call_id())
    } else {
        None
    };
    if matches!(
        &call.action,
        CallAction::GroupUpdate { update } if update.rekey_requested
    ) {
        // This is a transport receipt, independent of whether the authoritative transition later
        // commits. Send it before Signal fanout can block for every participant. Without a
        // routable id there is no ACK to send, and the typed-ACK guard below leaves the update
        // uncommitted.
        if let Some(ack) = typed_control_ack.take() {
            typed_control_acked = true;
            if let Err(error) = host.send_node(ack).await {
                warn!("call: failed to acknowledge group update before epoch fanout: {error}");
            }
        }
    }
    let group_transition_generation = group_transition.as_ref().map(|(generation, _)| *generation);
    let _group_transition_guard = if let Some((_, lock)) = group_transition.as_ref() {
        Some(lock.lock().await)
    } else {
        None
    };
    if let Some(action_type) = typed_control_type
        && !typed_control_acked
    {
        let Some(ack) = typed_control_ack.take() else {
            warn!("call: {action_type} stanza has no routable id; leaving it uncommitted");
            return out;
        };
        if let Err(error) = host.send_node(ack).await {
            warn!("call: failed to send typed {action_type} ack: {error}");
            return out;
        }
    }
    if let Some(generation) = group_transition_generation
        && !host
            .call_registry()
            .is_current(call.action.call_id(), generation)
    {
        debug!(
            "call: discarded stale {} after call generation changed for {}",
            call.action.wire_tag(),
            call.action.call_id()
        );
        answer_undecrypted_enc_rekey(&*host, &call).await;
        return out;
    }
    let is_group_terminate = is_terminate
        && group_transition_generation.is_some_and(|generation| {
            host.call_registry()
                .is_group_call_if_current(call.action.call_id(), generation)
        });
    // Read the winner under the same transition lock as accept_direct_if_current:
    // a sibling's ringing deadline can race the answer while ingress awaits the lock.
    // Suppress dispatch as well as teardown. A service-only termination is authoritative.
    if !is_group_terminate
        && let CallAction::Terminate {
            call_id, reason, ..
        } = &call.action
        && reason.as_deref() == Some(TERMINATE_REASON_TIMEOUT)
        && let Some((generation, _, sender)) = &direct_accept
        && Some(*generation) == group_transition_generation
        && host.call_registry().is_outgoing_call(call_id)
        && let Some(winner) = host
            .call_registry()
            .answering_device_if_current(call_id, *generation)
        && is_late_sibling_timeout_sender(sender, &winner)
    {
        return out;
    }
    if is_group_terminate
        && !group_transition_generation.is_some_and(|generation| {
            host.call_registry().group_creator_authorized_if_current(
                call.action.call_id(),
                generation,
                call.action.call_creator(),
                &routed_call_sender(&call),
            )
        })
        && !is_call_service_sender(&routed_call_sender(&call), call.action.call_id())
    {
        warn!(
            "call: rejected group terminate from non-creator sender for {}",
            call.action.call_id()
        );
        return out;
    }
    // Diagnostic: every recognized <call> action we receive (offer/accept/reject/
    // terminate/transport/relaylatency...). Lets us see whether the caller actually gets a
    // peer device's <accept> (which drives the sibling dismiss).
    debug!(
        "call: received {} for {} from {}",
        call.action.wire_tag(),
        call.action.call_id(),
        call.from.observe()
    );
    let is_offer = matches!(call.action, CallAction::Offer { .. });
    // Bypass both stale missed-call accounting and the ringing registry. A wave may
    // arrive on either side of a joinable invite with exactly the same call id.
    if call.is_voice_chat_announcement() {
        // WAWebHandleVoipCall routes offers through its receipt handler before
        // deciding whether to ring. The receipt owns the acknowledgement.
        out.ack = AckOwnership::Engine;
        if let Err(error) = send_offer_receipt(&*host, &call).await {
            warn!("call: failed to send voice chat receipt: {error}");
        }
        if !call.is_stale_offer() && live() {
            out.call = Some(call);
        }
        return out;
    }
    let is_offer_notice = matches!(call.action, CallAction::OfferNotice { .. });
    // An offer is stale when the server marked it `is_call_ended`, or once it waited 30 s or more
    // in the offline queue (`e`); the `offline` flag alone does not decide it, so a fresh replay
    // still rings (WAWebVoipIncomingOfferRoute.isFreshIncomingOffer). offer_notice keeps the
    // offline-flag rule.
    if (is_offer && call.is_stale_offer()) || (is_offer_notice && call.offline) {
        learn_identity(&*host, &call).await;
        // WA Web dedups its stale missed log only by enc fingerprint (nonempty
        // direct `<enc>` child). Claim the digest synchronously after learning,
        // with no await before the notice below. Cancellation during
        // learning claims nothing. Enc-less deliveries have no
        // key and always surface, as in WA Web. No timestamp means no notice
        // and no claim. `out.ack` is untouched either way.
        let duplicate = call.timestamp.is_some()
            && stale_claim_key(
                call.action.call_creator(),
                call.action.call_id(),
                stale_offer_enc_bytes(nr),
                stale_notice_outcome(&call.offer_state),
            )
            .is_some_and(|key| !host.call_state().claim_stale_offer_notice(key));
        // Stale offer or offline-replayed offer_notice: the call is dead (no relay, not
        // connectable). Don't ack or ring it -- surface a non-ringing outcome so a consumer
        // can't auto-accept it (WA Web drops the stale notice rather than ringing; its
        // cancel_call + missed_call for offerReceivedWhileOffline). An ended offer whose
        // terminate_reason says another device answered or declined is that device's outcome,
        // not a missed call -- the same routing the live <terminate> form gets below.
        if !duplicate && let Some(timestamp) = call.timestamp {
            let from = call.from.clone();
            let call_id = call.action.call_id().to_string();
            out.notices
                .push(match elsewhere_outcome(call.terminate_reason()) {
                    Some(outcome) if call.is_call_ended() => CallNotice::EndedElsewhere(
                        CallEndedElsewhere::new(from, call_id, timestamp, outcome),
                    ),
                    _ => CallNotice::Missed(MissedCall::new(
                        from,
                        call_id,
                        timestamp,
                        if call.is_call_ended() {
                            MissedReason::Ended
                        } else {
                            MissedReason::Offline
                        },
                    )),
                });
        }
        return out;
    }
    // An offer reaches the host's bookkeeping only once the registry admitted it: a redelivery
    // the registry refuses must not invalidate the offer that is still in flight.
    if !is_offer {
        on_accepted(&call);
    }
    // Track an incoming offer as ringing so only an UNANSWERED <terminate> later
    // surfaces a missed call; an answered, outgoing, or duplicate terminate must not.
    // Mirrors WA Web's _ringingCalls. The offline branch above already surfaced its
    // own missed-offline, so it is intentionally not marked here. Mark BEFORE the
    // identity-learning and offer-ack awaits: <call> stanzas are processed
    // concurrently, so a fast <terminate> racing the await must see the
    // ringing flag (else its missed-call is lost and we'd set a stale flag
    // after the call already ended).
    let mut pending_direct_offer = None;
    let mut duplicate_active_group_offer = false;
    let mut group_offer_attempt: Option<GroupOfferAttempt> = None;
    if is_offer {
        if let Some(group) = call.group.as_deref() {
            let mut session = wacore::voip_control::CallSession::new_incoming(
                call.action.call_id(),
                call.from.clone(),
                call.action.call_creator().clone(),
            );
            session.media = wacore::types::call::CallMedia::from_is_video(matches!(
                &call.action,
                CallAction::Offer { is_video: true, .. }
            ));
            session.peer_video_orientation = call
                .video_orientation
                .map(|orientation| (routed_call_sender(&call), orientation));
            session.group = Some(group.clone());
            duplicate_active_group_offer = match host
                .call_registry()
                .admit_ringing_group_offer(session)
            {
                Ok(Some(admission)) => {
                    let generation = admission.generation;
                    call.set_ringing_generation(generation);
                    // Owns this delivery's claim on the ringing generation from here on: a
                    // delivery that never presents the offer (cancelled, or the host went away)
                    // releases it unless another delivery did or still may.
                    let mut attempt = GroupOfferAttempt::new(&host, &call, generation);
                    // A redelivery joining a delivery still in flight leaves that delivery's
                    // host bookkeeping alone: replacing it would let the delivery that
                    // finishes replay be dropped as stale, and no delivery present the offer.
                    if !admission.joined_in_flight {
                        on_accepted(&call);
                    }
                    // Marked before draining, so a concurrent redelivery of the same generation
                    // never sees an empty buffer and an idle replay at once.
                    attempt.drain_for_replay();
                    answer_discarded_initial_rekeys(&*host, std::mem::take(&mut attempt.discarded))
                        .await;
                    group_offer_attempt = Some(attempt);
                    false
                }
                Ok(None) => true,
                Err(reason) => {
                    warn!(
                        "call: rejected invalid initial group snapshot for {}: {reason:?}",
                        call.action.call_id()
                    );
                    true
                }
            };
        } else {
            // A redelivery for a call that is already registered active must not ring
            // again. Admission decides this synchronously under the registry locks,
            // so the marker is visible to a racing terminate with no wait before it.
            let Some(token) = host
                .call_registry()
                .admit_incoming_offer_if_inactive(call.action.call_id())
            else {
                return out;
            };
            call.set_ringing_generation(token);
            on_accepted(&call);
            pending_direct_offer = Some(PendingOffer::new(
                host.call_registry(),
                call.action.call_id(),
                token,
            ));
        }
    }
    if is_offer && let Err(e) = send_offer_receipt(&*host, &call).await {
        warn!("call: failed to send offer ack receipt: {e}");
    }
    if let Err(error) = learn_offer_identity(&*host, &call).await {
        warn!("call: failed to persist/migrate caller LID-PN mapping: {error}");
        if identity_failure == IdentityFailure::DropOffer {
            // Returning drops the unretained ringing token with the offer.
            out.identity_error = Some(error);
            return out;
        }
    }
    if !live() {
        return out;
    }
    // The generation a decline is authorized against, read before `apply_answer` checks it: a
    // same-id call installed after that check must not be retired by this decline.
    let answered_generation = host.call_registry().generation_of(call.action.call_id());
    let timeout_scope =
        direct_accept
            .as_ref()
            .map_or(TimeoutTerminateScope::Other, |(generation, _, sender)| {
                timeout_terminate_scope(
                    &*host,
                    call.action.call_id(),
                    *generation,
                    sender,
                    &call.action,
                )
            });
    if matches!(
        timeout_scope,
        TimeoutTerminateScope::DirectOutgoingAnswered(_)
    ) {
        debug!(
            "call: ignoring timeout terminate for already answered call {}",
            call.action.call_id()
        );
    }
    // Arm local completion for the authorized generation before the dismissal
    // writes. It stays armed through the liveness check after `apply_answer`
    // and is disarmed only by the teardown below, so cancellation, a failed
    // liveness check or an early return still retires that generation.
    let mut timeout_cleanup = None;
    if let TimeoutTerminateScope::DirectOutgoingPending(generation) = timeout_scope {
        timeout_cleanup = Some(DirectTeardown::new(
            &*host,
            call.action.call_id(),
            generation,
        ));
    }
    if !apply_answer(
        &host,
        &call,
        nr,
        direct_accept.as_ref(),
        direct_accept_alias.as_ref(),
        timeout_scope,
    )
    .await
        || !live()
    {
        return out;
    }
    // A <terminate> for a call that was still ringing (an incoming offer we never
    // answered) gets a terminal outcome. We mirror WA Web's
    // ActionWebHandleIncomingSignalingMessage, which maps it from the `reason`:
    // timeout / group_call_ended / absent -> missed; accepted_elsewhere /
    // rejected_elsewhere -> answered/declined on another of our devices (NOT missed);
    // any other reason -> no outcome. take_ringing is one-shot and false for an
    // answered, outgoing, or already-terminated call, so we never misfire for our own
    // outgoing call or a duplicate terminate; it still consumes the flag on any reason.
    // Decided BEFORE the teardown below.
    // The offer this terminate ends is the one ringing when it got here: a same-id offer that
    // starts ringing while the call-link lane below is held is not its to consume.
    let ringing_token = matches!(call.action, CallAction::Terminate { .. })
        .then(|| host.call_registry().ringing_token(call.action.call_id()))
        .flatten();
    if let CallAction::Terminate {
        call_id,
        call_creator,
        ..
    } = &call.action
        && group_transition_generation.is_none()
    {
        // The ACK can reveal a call-link id before its join task publishes the
        // generation. Share its registration lane: either retain the terminal
        // control first, or claim and remove the generation registration won.
        let sender = routed_call_sender(&call);
        let _ = host
            .call_state()
            .retain_or_apply_pending_call_link_terminate(call_id, call_creator, &sender, epoch)
            .await;
        // The lane may have been held across a reconnect: a same-id offer ringing on the new
        // connection must keep its ringing marker.
        if !live() {
            return out;
        }
    }
    // A marker left by a same-ID redelivery of an already answered call is not the
    // offer this terminate ends. Consume it without reporting the answered call as
    // missed. This is scoped to a direct terminate for the current generation: a
    // group ringing marker carries its entry generation, so it is exempt.
    if matches!(call.action, CallAction::Terminate { .. })
        && let Some(token) = ringing_token
        && let Some(generation) = group_transition_generation
        && generation != token
        && host.call_registry().generation_of(call.action.call_id()) == Some(generation)
        && !host
            .call_registry()
            .is_group_call_if_current(call.action.call_id(), generation)
    {
        let _ = host
            .call_registry()
            .take_current_ringing_offer(call.action.call_id(), token);
    }
    if let CallAction::Terminate { reason, .. } = &call.action
        && ringing_token.is_some_and(|token| {
            host.call_registry()
                .take_current_ringing_offer(call.action.call_id(), token)
        })
        && let Some(ts) = call.timestamp
    {
        // Shared provenance for whichever outcome this reason maps to.
        let from = call.from.clone();
        let cid = call.action.call_id().to_string();
        let outcome = match reason.as_deref() {
            None | Some(TERMINATE_REASON_TIMEOUT) | Some(TERMINATE_REASON_GROUP_CALL_ENDED) => {
                Some(CallNotice::Missed(MissedCall::new(
                    from,
                    cid,
                    ts,
                    MissedReason::Remote,
                )))
            }
            reason => elsewhere_outcome(reason).map(|outcome| {
                CallNotice::EndedElsewhere(CallEndedElsewhere::new(from, cid, ts, outcome))
            }),
        };
        out.notices.extend(outcome);
    }
    // A per-device reject (`reject_is_device_busy`) speaks for one device, and a group
    // reject speaks for one invited participant. Neither tears down the registered
    // call; authoritative timeout/terminate or the group roster owns the
    // corresponding final state. On an incoming call a reject comes from another
    // device of our own account declining for itself; WA Web keeps ringing, and the
    // caller's <terminate reason="rejected_elsewhere"> ends the call, so only a
    // decline of a call we placed tears it down here.
    if let CallAction::Terminate { .. } = &call.action
        && !matches!(
            timeout_scope,
            TimeoutTerminateScope::DirectOutgoingAnswered(_)
        )
        && let Some(generation) = group_transition_generation
    {
        super::facade::terminate_direct_local(&*host, call.action.call_id(), generation);
        if let Some(cleanup) = timeout_cleanup.as_mut() {
            cleanup.disarm();
        }
    } else if matches!(&call.action, CallAction::Reject { .. }
            if !reject_is_device_busy(&call.action)
                && !host.call_registry().is_group_call(call.action.call_id())
                && host.call_registry().is_outgoing_call(call.action.call_id()))
        && let Some(generation) = answered_generation
    {
        super::facade::terminate_direct_local(&*host, call.action.call_id(), generation);
    }
    drop(timeout_cleanup);
    let mut dispatch_call = !duplicate_active_group_offer
        && !matches!(
            timeout_scope,
            TimeoutTerminateScope::DirectOutgoingAnswered(_)
        );
    match &call.action {
        CallAction::GroupUpdate { update }
            if host
                .call_state()
                .buffer_pending_call_link_update(update, &routed_call_sender(&call))
                .suppresses_dispatch() =>
        {
            // A call-link admission can overtake the join task after its ACK wakes.
            // Registration consumes it atomically, or rejects a saturated join.
            dispatch_call = false;
        }
        CallAction::EncRekey { rekey }
            if group_transition_generation.is_none()
                && host.call_state().pending_call_link_control_candidate(
                    &rekey.call_id,
                    &rekey.call_creator,
                    &routed_call_sender(&call),
                ) =>
        {
            let sender = routed_call_sender(&call);
            let (decrypted, answer) =
                decrypt_group_epoch_with_answer(&*host, &call, rekey, &sender).await;
            // Decrypt can outlast the connection the rekey arrived on. Past a reconnect the
            // staging buffer may be a newer join's and the receipt would go out on the new
            // connection, so nothing more happens for this stanza. Staging rechecks the epoch
            // under its own lock, and the fallback after its lane wait.
            if !live() {
                return out;
            }
            dispatch_call = match decrypted {
                Ok(raw_epoch) => {
                    let Some(buffered) = host.call_state().buffer_pending_call_link_epoch_in_epoch(
                        &rekey.call_id,
                        &rekey.call_creator,
                        &sender,
                        rekey.transaction_id,
                        &raw_epoch,
                        Some(epoch),
                    ) else {
                        return out;
                    };
                    if !buffered.suppresses_dispatch() {
                        apply_current_decrypted_group_epoch_in_epoch(
                            &*host,
                            rekey,
                            &sender,
                            &raw_epoch,
                            Some(epoch),
                        )
                        .await;
                    }
                    false
                }
                Err(error) => {
                    warn!(
                        "call: rejected encrypted group epoch for {}: {error}",
                        rekey.call_id
                    );
                    false
                }
            };
            if !live() {
                return out;
            }
            send_enc_rekey_answer(&*host, rekey, answer).await;
        }
        CallAction::GroupUpdate { .. } | CallAction::EncRekey { .. }
            if group_transition_generation.is_none() =>
        {
            let registry = host.call_registry();
            let runtime = host.runtime();
            let (buffered, discarded) = registry
                .buffer_initial_group_control_reporting_discards(call.clone(), || {
                    runtime.monotonic_time()
                });
            answer_discarded_initial_rekeys(&*host, discarded).await;
            if buffered && matches!(&call.action, CallAction::EncRekey { .. }) {
                schedule_initial_rekey_sweep(&host);
            }
            dispatch_call = if buffered {
                false
            } else {
                apply_current_group_control(&host, &call).await
            };
        }
        CallAction::GroupUpdate { .. } | CallAction::EncRekey { .. } => {
            if let Some(generation) = group_transition_generation {
                dispatch_call = apply_group_control(&host, &call, generation).await;
            }
        }
        CallAction::WaitingRoomUpdate { room }
            if host
                .call_state()
                .buffer_pending_call_link_waiting_room(room, &routed_call_sender(&call))
                .suppresses_dispatch() =>
        {
            // The ACK can wake the join task before it publishes its generation.
            // Registration replays it in order, or rejects a saturated join.
            dispatch_call = false;
        }
        CallAction::WaitingRoomUpdate { room } if group_transition_generation.is_none() => {
            dispatch_call = apply_current_waiting_room_update(&*host, room, &call).await;
        }
        CallAction::WaitingRoomUpdate { room } => {
            if let Some(generation) = group_transition_generation {
                dispatch_call = apply_waiting_room_update(&*host, room, &call, generation);
            }
        }
        CallAction::RaiseHand {
            call_id,
            call_creator,
            raised,
        } => {
            let sender = routed_call_sender(&call);
            if let Some((generation, participant)) =
                group_transition_generation.and_then(|generation| {
                    host.call_registry()
                        .canonical_group_participant_if_current(
                            call_id,
                            generation,
                            call_creator,
                            &sender,
                        )
                        .map(|participant| (generation, participant))
                })
            {
                host.call_registry().set_raised_hand_if_current(
                    call_id,
                    generation,
                    &participant,
                    *raised,
                );
                host.call_registry().send_call_event_if_current(
                    call_id,
                    generation,
                    CallEvent::HandRaised {
                        participant,
                        raised: *raised,
                    },
                );
            } else {
                warn!("call: rejected hand state from unauthorized sender for {call_id}");
                dispatch_call = false;
            }
        }
        CallAction::MuteV2 {
            call_id,
            call_creator,
            muted,
        } => {
            let sender = routed_call_sender(&call);
            let group_participant = group_transition_generation.and_then(|generation| {
                host.call_registry()
                    .canonical_group_participant_if_current(
                        call_id,
                        generation,
                        call_creator,
                        &sender,
                    )
                    .map(|participant| (generation, participant))
            });
            let source = match group_participant {
                Some(found) => Some(found),
                None => {
                    direct_call_peer(
                        &*host,
                        &call,
                        call_creator,
                        group_transition_generation,
                        true,
                    )
                    .await
                }
            };
            if let Some((generation, participant)) = source {
                host.call_registry().send_call_event_if_current(
                    call_id,
                    generation,
                    CallEvent::PeerMuteChanged {
                        participant: participant.to_non_ad(),
                        muted: *muted,
                    },
                );
            } else {
                warn!("call: rejected mute state from unauthorized sender for {call_id}");
                dispatch_call = false;
            }
        }
        CallAction::ScreenShare {
            call_id,
            call_creator,
            screen_share,
        } => {
            let sender = routed_call_sender(&call);
            if let Some((generation, participant)) =
                group_transition_generation.and_then(|generation| {
                    host.call_registry()
                        .canonical_group_participant_if_current(
                            call_id,
                            generation,
                            call_creator,
                            &sender,
                        )
                        .map(|participant| (generation, participant))
                })
            {
                let registry = host.call_registry();
                let media_allows_share = screen_share.state != ScreenShareState::Started
                    || registry
                        .group_state_if_current(call_id, generation)
                        .and_then(|state| {
                            state.snapshot().map(|snapshot| snapshot.media == "video")
                        })
                        .unwrap_or(false);
                if !media_allows_share {
                    warn!("call: rejected screen-share start for audio-only group {call_id}");
                    dispatch_call = false;
                } else if registry.set_screen_share_if_current(
                    call_id,
                    generation,
                    &participant,
                    screen_share.clone(),
                ) {
                    registry.send_call_event_if_current(
                        call_id,
                        generation,
                        CallEvent::ScreenShareChanged {
                            participant,
                            screen_share: screen_share.clone(),
                        },
                    );
                } else {
                    dispatch_call = false;
                }
            } else if let Some((generation, peer)) = direct_screen_share_peer(
                &*host,
                &call,
                call_creator,
                screen_share.state,
                group_transition_generation,
            )
            .await
            {
                // A 1:1 peer shares its screen as its ordinary video
                // plane, announcing it with the same stanza a group
                // participant sends. Nothing in group state changes;
                // the event lets the app show the whole picture.
                host.call_registry().send_call_event_if_current(
                    call_id,
                    generation,
                    CallEvent::ScreenShareChanged {
                        participant: peer.to_non_ad(),
                        screen_share: screen_share.clone(),
                    },
                );
            } else {
                warn!("call: rejected screen-share state from unauthorized sender for {call_id}");
                dispatch_call = false;
            }
        }
        _ => {}
    }
    if matches!(&call.action, CallAction::VideoState { .. }) {
        let video = apply_video_state(&*host, &call, nr, epoch, check_connection).await;
        if video.ack == AckOwnership::Engine {
            out.ack = AckOwnership::Engine;
        }
        dispatch_call = video.dispatch;
    }
    if is_offer && !host.call_registry().is_ringing(call.action.call_id()) {
        dispatch_call = false;
    }
    let current_direct_offer = pending_direct_offer
        .as_ref()
        .is_none_or(PendingOffer::is_current);
    if dispatch_call && current_direct_offer && (!check_connection || live()) {
        if let Some(offer) = &mut pending_direct_offer {
            offer.retain();
        }
        out.call = Some(call);
    }
    let mut replayed = false;
    if let Some(attempt) = group_offer_attempt.as_mut() {
        // What this delivery drained at admission, then anything a cancelled delivery of the same
        // generation put back meanwhile.
        loop {
            if !attempt.replaying {
                attempt.drain_for_replay();
                answer_discarded_initial_rekeys(&*host, std::mem::take(&mut attempt.discarded))
                    .await;
            }
            if !attempt.replaying {
                break;
            }
            replayed = true;
            out.controls
                .extend(replay_initial_group_controls(&host, attempt).await);
            attempt.end_replay();
            if !host
                .call_registry()
                .is_current(&attempt.call_id, attempt.generation)
            {
                break;
            }
        }
    }
    // A group offer rings only while its own generation does: `is_ringing` above reads the
    // call-id marker, which a same-id replacement may own by now. Replay can also end the call it
    // just registered (a buffered rekey whose fan-out fails tears the generation down), or the
    // host can go away during it. Neither the offer nor its controls may then reach the app. While
    // another delivery of the same generation is still replaying, that delivery presents the
    // offer once its replay settles; this one stays quiet.
    let offer_survived = out.call.as_ref().is_none_or(|offer| {
        offer.group.is_none()
            || offer.ringing_generation().is_some_and(|generation| {
                host.call_registry().ringing_group_offer_presentable(
                    offer.action.call_id(),
                    offer.action.call_creator(),
                    generation,
                )
            })
    });
    if !offer_survived || (replayed && check_connection && !live()) {
        out.call = None;
        out.controls.clear();
    }
    if let Some(attempt) = group_offer_attempt.as_mut() {
        attempt.presented = out.call.is_some();
    }
    out
}

/// One delivery's claim on the ringing group generation it was admitted to (see
/// [`wacore::voip_control::registry::CallRegistry::admit_ringing_group_offer`]). Dropping it, on any return or on cancellation,
/// finishes the delivery, so an offer no delivery presented does not keep holding ringing capacity.
pub(super) struct GroupOfferAttempt {
    /// Weak: only a handback that returns a rekey needs it, to keep the expiry sweep running.
    host: std::sync::Weak<dyn DirectCallHost>,
    registry: Arc<wacore::voip_control::registry::CallRegistry>,
    runtime: Arc<dyn wacore::runtime::Runtime>,
    call_id: String,
    call_creator: Jid,
    generation: u64,
    replaying: bool,
    presented: bool,
    /// Controls this delivery drained and has not finished applying. A cancelled delivery puts
    /// them back for the next delivery of the same generation, each with its buffer deadline.
    controls: std::collections::VecDeque<(IncomingCall, wacore::time::Instant)>,
    /// Buffered `<enc_rekey>` controls that expired before this drain took them. Each still owes
    /// its sender a receipt.
    discarded: Vec<IncomingCall>,
}

impl GroupOfferAttempt {
    pub(super) fn new(
        host: &Arc<dyn DirectCallHost>,
        call: &IncomingCall,
        generation: u64,
    ) -> Self {
        Self {
            host: Arc::downgrade(host),
            registry: host.call_registry(),
            runtime: host.runtime(),
            call_id: call.action.call_id().to_owned(),
            call_creator: call.action.call_creator().clone(),
            generation,
            replaying: false,
            presented: false,
            controls: std::collections::VecDeque::new(),
            discarded: Vec::new(),
        }
    }

    /// Mark a replay pending, then drain the controls buffered ahead of this generation. The
    /// mark stays only when there is something to replay.
    fn drain_for_replay(&mut self) {
        self.replaying = self
            .registry
            .begin_ringing_group_offer_replay(&self.call_id, self.generation);
        if !self.replaying {
            return;
        }
        let runtime = self.runtime.clone();
        let (controls, discarded) = self.registry.take_initial_group_controls_with_deadlines(
            &self.call_id,
            &self.call_creator,
            || runtime.monotonic_time(),
        );
        self.controls.extend(controls);
        self.discarded.extend(discarded);
        if self.controls.is_empty() {
            self.end_replay();
        }
    }

    fn end_replay(&mut self) {
        if std::mem::take(&mut self.replaying) {
            self.registry
                .end_ringing_group_offer_replay(&self.call_id, self.generation);
        }
    }
}

impl Drop for GroupOfferAttempt {
    fn drop(&mut self) {
        if !self.controls.is_empty() {
            let returns_rekey = self
                .controls
                .iter()
                .any(|(call, _)| matches!(call.action, CallAction::EncRekey { .. }));
            let restored = self.registry.restore_initial_group_controls_if_current(
                &self.call_id,
                self.generation,
                std::mem::take(&mut self.controls).into(),
            );
            // The sweeper may have exited while this delivery held the only buffered rekey;
            // without it a returned one would outlive its deadline with no receipt sent.
            if restored
                && returns_rekey
                && let Some(host) = self.host.upgrade()
            {
                schedule_initial_rekey_sweep(&host);
            }
        }
        self.end_replay();
        self.registry
            .finish_ringing_group_offer(&self.call_id, self.generation, self.presented);
    }
}

/// WAWebVoipLidUtils associates caller_pn with peer_jid (the outer `from`), independently of
/// call-creator. Learned before the offer is surfaced; the host owns persistence, migration and
/// conflict reconciliation.
async fn learn_identity(host: &dyn DirectCallHost, call: &IncomingCall) {
    if let Err(error) = learn_offer_identity(host, call).await {
        warn!("call: failed to persist/migrate caller LID-PN mapping: {error}");
    }
}

pub(crate) async fn apply_current_group_control(
    host: &Arc<dyn DirectCallHost>,
    call: &IncomingCall,
) -> bool {
    let registry = host.call_registry();
    let call_id = call.action.call_id();
    let Some((generation, lock)) = registry.current_group_transition(call_id) else {
        warn!(
            "call: rejected {} without a matching group offer for {call_id}",
            call.action.wire_tag()
        );
        answer_undecrypted_enc_rekey(&**host, call).await;
        return false;
    };
    let _guard = lock.lock().await;
    if !registry.is_current(call_id, generation) {
        answer_undecrypted_enc_rekey(&**host, call).await;
        return false;
    }
    apply_group_control(host, call, generation).await
}

#[cfg(test)]
pub(crate) async fn apply_current_decrypted_group_epoch(
    host: &dyn DirectCallHost,
    rekey: &GroupCallEncRekey,
    sender: &Jid,
    raw_epoch: &[u8],
) {
    apply_current_decrypted_group_epoch_in_epoch(host, rekey, sender, raw_epoch, None).await;
}

/// [`apply_current_decrypted_group_epoch`] for a rekey read on connection `epoch`: one whose
/// connection is gone by the time the call's lane is free applies to nothing.
pub(crate) async fn apply_current_decrypted_group_epoch_in_epoch(
    host: &dyn DirectCallHost,
    rekey: &GroupCallEncRekey,
    sender: &Jid,
    raw_epoch: &[u8],
    epoch: Option<u64>,
) {
    let registry = host.call_registry();
    let Some((generation, lock)) = registry.current_group_transition(&rekey.call_id) else {
        warn!(
            "call: rejected enc_rekey without a matching group offer for {}",
            rekey.call_id
        );
        return;
    };
    let _guard = lock.lock().await;
    if !registry.is_current(&rekey.call_id, generation)
        || epoch.is_some_and(|epoch| host.call_state().ensure_epoch(epoch).is_err())
    {
        return;
    }
    if !registry.group_sender_authorized_if_current(
        &rekey.call_id,
        generation,
        &rekey.call_creator,
        sender,
    ) {
        warn!(
            "call: rejected group epoch from unauthorized sender for {}",
            rekey.call_id
        );
        return;
    }
    commit_decrypted_group_epoch(host, rekey, generation, raw_epoch);
}

pub(crate) async fn apply_current_waiting_room_update(
    host: &dyn DirectCallHost,
    room: &WaitingRoom,
    call: &IncomingCall,
) -> bool {
    let registry = host.call_registry();
    let Some((generation, lock)) = registry.current_group_transition(&room.call_id) else {
        warn!(
            "call: rejected waiting-room snapshot without a matching link join for {}",
            room.call_id
        );
        return false;
    };
    let _guard = lock.lock().await;
    apply_waiting_room_update(host, room, call, generation)
}

fn apply_waiting_room_update(
    host: &dyn DirectCallHost,
    room: &WaitingRoom,
    call: &IncomingCall,
    generation: u64,
) -> bool {
    let registry = host.call_registry();
    if !registry.group_creator_authorized_if_current(
        &room.call_id,
        generation,
        &room.call_creator,
        &routed_call_sender(call),
    ) {
        warn!(
            "call: rejected waiting-room snapshot from unauthorized sender for {}",
            room.call_id
        );
        return false;
    }
    match registry.apply_waiting_room_if_current(room.clone(), generation) {
        GroupStateApply::Applied => {
            registry.send_call_event_if_current(
                &room.call_id,
                generation,
                CallEvent::WaitingRoomUpdated(Box::new(room.clone())),
            );
            true
        }
        GroupStateApply::Stale | GroupStateApply::UnknownCall => false,
        GroupStateApply::IdentityMismatch | GroupStateApply::InvalidSnapshot => {
            warn!(
                "call: rejected invalid waiting-room snapshot for {}",
                room.call_id
            );
            false
        }
        _ => false,
    }
}

/// Replay the controls one offer's admission drained, only onto that offer's own generation: a
/// same-id replacement registered meanwhile must not commit (or see) controls buffered for it.
async fn replay_initial_group_controls(
    host: &Arc<dyn DirectCallHost>,
    attempt: &mut GroupOfferAttempt,
) -> Vec<IncomingCall> {
    let registry = host.call_registry();
    let generation = attempt.generation;
    let mut applied = Vec::new();
    // Each control leaves the attempt only once applied, so a cancelled replay can hand the rest
    // back to the next delivery.
    while let Some((call, _)) = attempt.controls.front().cloned() {
        let call_id = call.action.call_id();
        let Some((current, lock)) = registry.current_group_transition(call_id) else {
            break;
        };
        if current != generation {
            break;
        }
        let _guard = lock.lock().await;
        if !registry.is_current(call_id, generation) {
            break;
        }
        let committed = apply_group_control(host, &call, generation).await;
        attempt.controls.pop_front();
        if committed {
            applied.push(call);
        }
    }
    // Whatever is left belongs to a generation that is no longer this call id's. Its rekeys are
    // still owed a receipt.
    answer_discarded_initial_rekeys(
        &**host,
        attempt.controls.drain(..).map(|(call, _)| call).collect(),
    )
    .await;
    applied
}

/// `roster` when every connected device in it has a PID, so a fan-out reaches all of them.
/// Otherwise the request is parked for this transaction: claiming now would key a roster that
/// skips a device and refuse the update that completes it.
fn ready_rekey_roster(
    registry: &wacore::voip_control::registry::CallRegistry,
    roster: wacore::types::group_call::GroupCallUpdate,
    generation: u64,
) -> Option<wacore::types::group_call::GroupCallUpdate> {
    if roster.connected_pids_complete() {
        Some(roster)
    } else {
        registry.defer_group_rekey_if_current(&roster.call_id, generation, roster.transaction_id);
        None
    }
}

/// Fan a fresh epoch out for the committed `roster` and hand it to this generation's media,
/// reporting `GroupRekeyFailed` on the call when either step fails. The caller has claimed the
/// roster's transaction.
async fn answer_group_rekey(
    host: &Arc<dyn DirectCallHost>,
    registry: &wacore::voip_control::registry::CallRegistry,
    roster: &wacore::types::group_call::GroupCallUpdate,
    generation: u64,
) {
    let call_id = roster.call_id.as_str();
    // Keyed to this generation: a same-id replacement registered while
    // earlier writes were on the wire must fail the fan-out.
    match super::facade::fanout_group_epoch_for_generation_host(
        host.clone(),
        roster,
        Some(generation),
    )
    .await
    {
        Ok(fanout) => {
            let fanout_generation = fanout.generation();
            if let Err(error) = fanout.commit(|epoch| {
                fanout_generation
                    .is_some_and(|generation| {
                        registry.send_group_epoch_if_current(
                            call_id,
                            generation,
                            roster.transaction_id,
                            epoch.to_vec(),
                        )
                    })
                    .then_some(())
                    .ok_or(CallError::Media("local group epoch consumer closed"))
            }) {
                warn!(
                    "call: failed to commit requested group epoch for {}: {error}",
                    call_id
                );
                registry.send_call_event_if_current(
                    call_id,
                    generation,
                    CallEvent::GroupRekeyFailed,
                );
            }
        }
        Err(error) => {
            warn!(
                "call: failed to distribute requested group epoch for {}: {error}",
                call_id
            );
            registry.send_call_event_if_current(call_id, generation, CallEvent::GroupRekeyFailed);
        }
    }
}

pub(crate) async fn apply_group_control(
    host: &Arc<dyn DirectCallHost>,
    call: &IncomingCall,
    generation: u64,
) -> bool {
    let registry = host.call_registry();
    let sender = routed_call_sender(call);
    match &call.action {
        CallAction::GroupUpdate { update } => {
            if !registry.group_creator_authorized_if_current(
                &update.call_id,
                generation,
                &update.call_creator,
                &sender,
            ) && !is_call_service_sender(&sender, &update.call_id)
            {
                warn!(
                    "call: rejected group snapshot from non-creator sender for {}",
                    update.call_id
                );
                return false;
            }
            let Some(video_lane) = registry.video_transition_lock(&update.call_id, generation)
            else {
                return false;
            };
            let video_guard = video_lane.lock().await;
            let had_local_request = registry
                .video_states(&update.call_id, generation)
                .is_some_and(|(local, _)| local.is_upgrade_request());
            let (applied, roster) = registry
                .apply_group_update_if_current_with_roster(update.as_ref().clone(), generation);
            match applied {
                GroupStateApply::Applied => {
                    // Media follows the committed snapshot, not the raw update: the committed one
                    // keeps the relay and the pids a roster-only update leaves out.
                    let Some(committed) = registry
                        .group_state_if_current(&update.call_id, generation)
                        .and_then(|group| group.snapshot().cloned())
                    else {
                        // A concurrently ended/replaced generation has no snapshot to publish.
                        // Never substitute the raw roster that omits inherited relay/PID state.
                        debug!(
                            "committed group snapshot no longer available for call generation {generation}"
                        );
                        return false;
                    };
                    if !registry.send_group_update_if_current(
                        &update.call_id,
                        generation,
                        committed,
                    ) {
                        warn!(
                            "call: terminating {} after its committed group snapshot could not reach media",
                            update.call_id
                        );
                        registry.remove_if_current(&update.call_id, generation);
                        return false;
                    }
                    if had_local_request
                        && registry
                            .video_states(&update.call_id, generation)
                            .is_some_and(|(local, _)| local == VideoState::Enabled)
                    {
                        let enabled = build_video_state(&VideoStateParams {
                            call_id: &update.call_id,
                            to: &Jid::new(&update.call_id, Server::Call),
                            id: &host.generate_request_id(),
                            call_creator: &update.call_creator,
                            state: VideoState::Enabled,
                            dec: Some("H264"),
                            device_orientation: registry
                                .local_video_orientation(&update.call_id, generation),
                        });
                        // Armed across the write: a failed or cancelled announcement rolls the
                        // promotion back, so the user can start video again.
                        let mut rollback = PromotedVideoRollback {
                            registry: &registry,
                            call_id: &update.call_id,
                            generation,
                            armed: true,
                        };
                        match host.send_node(enabled).await {
                            Err(error) => warn!(
                                "call: failed to announce promoted video for {}: {error}",
                                update.call_id
                            ),
                            Ok(()) => {
                                rollback.armed = false;
                                registry.send_video_ctl(
                                    &update.call_id,
                                    generation,
                                    VideoControl::Enable,
                                );
                            }
                        }
                        drop(rollback);
                    }
                    drop(video_guard);
                    // A fresh committed roster fans out a key with inherited PIDs included and its
                    // original transaction. A same-transaction update (a late relay) is not a new
                    // roster epoch, but it can still carry the rekey request for the roster it
                    // repeats: a call-link join's `group_update` does, right after the join ack
                    // committed that roster without the flag. Answer it from the committed
                    // snapshot. Each transaction is answered at most once.
                    let rekey_roster = match roster {
                        Some(roster) => {
                            // A transaction-zero ack could not name a fan-out transaction, so its
                            // request was parked at admission; this first fresh roster answers it,
                            // taken here whether or not the update itself repeats the flag, and
                            // never for a roster that did not advance.
                            let owed_rekey = registry
                                .take_group_rekey_request_if_current(&update.call_id, generation);
                            // A request parked until the PIDs were complete is answered by the
                            // first ready roster at or after its transaction.
                            let parked_rekey = registry.take_deferred_group_rekey_if_current(
                                &update.call_id,
                                generation,
                                roster.transaction_id,
                            );
                            (update.rekey_requested || owed_rekey || parked_rekey)
                                .then_some(roster)
                                .and_then(|roster| {
                                    ready_rekey_roster(&registry, roster, generation)
                                })
                        }
                        // A same-transaction update answers its own request once every connected
                        // device has a PID; until then the request is parked. One that this or a
                        // stale repeat parked is answered by the update that completes the PIDs.
                        None if update.rekey_requested => registry
                            .group_snapshot_at_transaction_if_current(
                                &update.call_id,
                                generation,
                                update.transaction_id,
                            )
                            .and_then(|roster| ready_rekey_roster(&registry, roster, generation)),
                        None if registry.take_deferred_group_rekey_if_current(
                            &update.call_id,
                            generation,
                            update.transaction_id,
                        ) =>
                        {
                            registry
                                .group_snapshot_at_transaction_if_current(
                                    &update.call_id,
                                    generation,
                                    update.transaction_id,
                                )
                                .and_then(|roster| {
                                    ready_rekey_roster(&registry, roster, generation)
                                })
                        }
                        None => None,
                    }
                    .filter(|roster| {
                        registry.claim_group_rekey_if_current(
                            &update.call_id,
                            generation,
                            roster.transaction_id,
                        )
                    });
                    if let Some(roster) = rekey_roster {
                        answer_group_rekey(host, &registry, &roster, generation).await;
                    }
                    if let Some(committed) = registry
                        .group_state_if_current(&update.call_id, generation)
                        .and_then(|group| group.snapshot().cloned())
                    {
                        registry.send_call_event_if_current(
                            &update.call_id,
                            generation,
                            CallEvent::GroupUpdated(Box::new(committed)),
                        );
                    }
                    true
                }
                GroupStateApply::Stale => {
                    // An earlier update in this transaction already committed everything this one
                    // carries, but not necessarily its rekey request. Answer it from the committed
                    // snapshot; the claim keeps each transaction to one key.
                    drop(video_guard);
                    if update.rekey_requested
                        && let Some(roster) = registry
                            .group_snapshot_at_transaction_if_current(
                                &update.call_id,
                                generation,
                                update.transaction_id,
                            )
                            .and_then(|roster| ready_rekey_roster(&registry, roster, generation))
                            .filter(|roster| {
                                registry.claim_group_rekey_if_current(
                                    &update.call_id,
                                    generation,
                                    roster.transaction_id,
                                )
                            })
                    {
                        answer_group_rekey(host, &registry, &roster, generation).await;
                    }
                    false
                }
                GroupStateApply::UnknownCall => false,
                GroupStateApply::IdentityMismatch | GroupStateApply::InvalidSnapshot => {
                    warn!(
                        "call: rejected invalid group snapshot for {}",
                        update.call_id
                    );
                    false
                }
                _ => false,
            }
        }
        CallAction::EncRekey { rekey } => {
            if !registry.group_sender_authorized_if_current(
                &rekey.call_id,
                generation,
                &rekey.call_creator,
                &sender,
            ) {
                warn!(
                    "call: rejected group epoch from unauthorized sender for {}",
                    rekey.call_id
                );
                answer_undecrypted_enc_rekey(&**host, call).await;
                return false;
            }
            let (decrypted, answer) =
                decrypt_group_epoch_with_answer(&**host, call, rekey, &sender).await;
            match decrypted {
                Ok(raw_epoch) => {
                    commit_decrypted_group_epoch(&**host, rekey, generation, &raw_epoch)
                }
                Err(error) => {
                    warn!(
                        "call: rejected encrypted group epoch for {}: {error}",
                        rekey.call_id
                    );
                }
            }
            send_enc_rekey_answer(&**host, rekey, answer).await;
            false
        }
        _ => false,
    }
}

/// Decrypt an `<enc_rekey>` epoch and build the answer WA Web gives its stanza
/// (`WAWebHandleVoipCall` ENC_REKEY branch, `WAWebVoipValidateAndDecryptEnc`): a receipt once it
/// decrypts, an `enc_rekey_retry` receipt when the Signal decrypt itself fails, and nothing for a
/// malformed payload. The caller commits or buffers the epoch first and sends the answer after,
/// as WA Web hands the key to its stack before the receipt, so media is not left on the old key
/// while the receipt write is pending.
async fn decrypt_group_epoch_with_answer(
    host: &dyn DirectCallHost,
    call: &IncomingCall,
    rekey: &GroupCallEncRekey,
    sender: &Jid,
) -> (
    Result<Zeroizing<Vec<u8>>, GroupEpochDecryptError>,
    Option<wacore_binary::Node>,
) {
    let result = decrypt_group_epoch(host, rekey, sender).await;
    let answer = match &result {
        Ok(_) => Some(wacore::stanza::group_call::build_enc_rekey_receipt(
            &call.from,
            &call.stanza_id,
            rekey,
        )),
        Err(GroupEpochDecryptError::Decrypt(CallError::SignalProtocol(_))) => host
            .as_group_host()
            .and_then(|group| group.registration_id())
            .map(|registration_id| {
                wacore::stanza::group_call::build_enc_rekey_retry_receipt(
                    &call.from,
                    &call.stanza_id,
                    rekey,
                    registration_id,
                )
            }),
        Err(_) => None,
    };
    (result, answer)
}

async fn send_enc_rekey_answer(
    host: &dyn DirectCallHost,
    rekey: &GroupCallEncRekey,
    answer: Option<wacore_binary::Node>,
) {
    if let Some(answer) = answer
        && let Err(error) = host.send_node(answer).await
    {
        warn!(
            "call: failed to answer enc_rekey for {}: {error}",
            rekey.call_id
        );
    }
}

/// Confirm an `<enc_rekey>` dropped before its decrypt (stale generation, no group, unauthorized
/// sender). WA Web decrypts every one it receives and confirms it, so the sender must not be left
/// waiting for a receipt.
async fn answer_undecrypted_enc_rekey(host: &dyn DirectCallHost, call: &IncomingCall) {
    let CallAction::EncRekey { rekey } = &call.action else {
        return;
    };
    let receipt =
        wacore::stanza::group_call::build_enc_rekey_receipt(&call.from, &call.stanza_id, rekey);
    send_enc_rekey_answer(host, rekey, Some(receipt)).await;
}

/// Confirm buffered `<enc_rekey>` controls dropped before their offer registered (or before
/// replay reached them), as for any other rekey dropped before its decrypt.
async fn answer_discarded_initial_rekeys(host: &dyn DirectCallHost, discarded: Vec<IncomingCall>) {
    for call in discarded {
        answer_undecrypted_enc_rekey(host, &call).await;
    }
}

/// Answer buffered pre-offer `<enc_rekey>` controls once they expire, even when no later stanza
/// touches the buffer. One sweeper runs at a time and exits once no rekey is buffered.
fn schedule_initial_rekey_sweep(host: &Arc<dyn DirectCallHost>) {
    if !host.call_registry().claim_initial_rekey_sweep() {
        return;
    }
    let weak = Arc::downgrade(host);
    let runtime = host.runtime();
    let sweeper_runtime = runtime.clone();
    runtime.spawn_detached(Box::pin(async move {
        loop {
            sweeper_runtime
                .sleep(wacore::voip_control::registry::PENDING_INITIAL_GROUP_CONTROL_TTL)
                .await;
            let Some(host) = weak.upgrade() else {
                return;
            };
            let registry = host.call_registry();
            let expired =
                registry.take_expired_initial_rekeys_with_now(|| sweeper_runtime.monotonic_time());
            answer_discarded_initial_rekeys(&*host, expired).await;
            if registry.has_pending_initial_rekeys() {
                continue;
            }
            registry.release_initial_rekey_sweep();
            // A rekey buffered between the check and the release found the sweeper still
            // claimed; take the claim back for it.
            if !registry.has_pending_initial_rekeys() || !registry.claim_initial_rekey_sweep() {
                return;
            }
        }
    }));
}

fn commit_decrypted_group_epoch(
    host: &dyn DirectCallHost,
    rekey: &GroupCallEncRekey,
    generation: u64,
    raw_epoch: &[u8],
) {
    if !host.call_registry().send_group_epoch_if_current(
        &rekey.call_id,
        generation,
        rekey.transaction_id,
        raw_epoch.to_vec(),
    ) {
        debug!(
            "call: group epoch for {} has no active media consumer",
            rekey.call_id
        );
    }
}

#[derive(thiserror::Error)]
pub(crate) enum GroupEpochDecryptError {
    #[error("unsupported Signal envelope type")]
    UnsupportedEnvelopeType,
    #[error("Signal decrypt failed: {0}")]
    Decrypt(CallError),
    #[error("unsupported padding version")]
    UnsupportedPaddingVersion,
    #[error("message unpad failed: {0}")]
    Unpad(#[from] wacore::messages::PaddingError),
    #[error("message decode failed: {0}")]
    Decode(#[from] waproto::protobuf::DecodeError),
    #[error("message has no call key")]
    MissingCallKey,
    #[error("call key must contain exactly 32 bytes")]
    InvalidCallKeyLength,
}

impl std::fmt::Debug for GroupEpochDecryptError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

async fn decrypt_group_epoch(
    host: &dyn DirectCallHost,
    rekey: &GroupCallEncRekey,
    sender: &Jid,
) -> Result<Zeroizing<Vec<u8>>, GroupEpochDecryptError> {
    let enc_type = EncType::from_wire(&rekey.encryption_type)
        .ok_or(GroupEpochDecryptError::UnsupportedEnvelopeType)?;
    let plaintext = Zeroizing::new(
        host.decrypt(sender, enc_type, &rekey.ciphertext)
            .await
            .map_err(GroupEpochDecryptError::Decrypt)?,
    );
    let version = u8::try_from(rekey.encryption_version)
        .map_err(|_| GroupEpochDecryptError::UnsupportedPaddingVersion)?;
    let unpadded = MessageUtils::unpad_message_ref(&plaintext, version)?;
    let decoded = waproto::codec::message_decode(unpadded)?;
    let raw_epoch = Zeroizing::new(
        decoded
            .call
            .into_option()
            .and_then(|call| call.call_key)
            .ok_or(GroupEpochDecryptError::MissingCallKey)?,
    );
    validate_group_epoch_key(&raw_epoch)?;
    Ok(raw_epoch)
}

pub(crate) fn validate_group_epoch_key(raw_epoch: &[u8]) -> Result<(), GroupEpochDecryptError> {
    if raw_epoch.len() != 32 {
        return Err(GroupEpochDecryptError::InvalidCallKeyLength);
    }
    Ok(())
}

/// The peer of a current 1:1 video call, when it sent this screen-share
/// stanza itself about a call it is in; `None` for anything else.
async fn direct_screen_share_peer(
    host: &dyn DirectCallHost,
    call: &IncomingCall,
    call_creator: &Jid,
    state: ScreenShareState,
    transition: Option<u64>,
) -> Option<(u64, Jid)> {
    let call_id = call.action.call_id();
    let registry = host.call_registry();
    let generation = transition.or_else(|| registry.generation_of(call_id))?;
    if state == ScreenShareState::Started
        && !registry
            .snapshot_if_current(call_id, generation)
            .is_some_and(|session| session.is_video())
    {
        return None;
    }
    direct_call_peer(host, call, call_creator, Some(generation), false).await
}

/// The peer of a current, answered 1:1 call, when it sent this stanza itself about a call it is
/// in; `None` for a group call, a relayed sender, or anyone else.
async fn direct_call_peer(
    host: &dyn DirectCallHost,
    call: &IncomingCall,
    call_creator: &Jid,
    transition: Option<u64>,
    before_answer: bool,
) -> Option<(u64, Jid)> {
    let call_id = call.action.call_id();
    let registry = host.call_registry();
    let generation = transition.or_else(|| registry.generation_of(call_id))?;
    if registry.is_group_call_if_current(call_id, generation)
        || registry
            .group_state_if_current(call_id, generation)
            .is_some()
        || is_call_service_sender(&call.from, call_id)
        // Direct peer envelopes cannot delegate sender identity through participant metadata.
        || call.participant.is_some()
    {
        return None;
    }
    let session = registry.snapshot_if_current(call_id, generation)?;
    // An answered call, before or after media connects. With `before_answer`, also one of our
    // outgoing calls still ringing: the answering device sends its initial `<mute_v2>` just
    // before its `<accept>`.
    let answered = matches!(
        session.phase(),
        wacore::voip_control::CallPhase::Connecting | wacore::voip_control::CallPhase::Active
    );
    let ringing_out = before_answer
        && session.direction == wacore::voip_control::CallDirection::Outgoing
        && matches!(
            session.phase(),
            wacore::voip_control::CallPhase::Calling | wacore::voip_control::CallPhase::Ringing
        );
    if !answered && !ringing_out {
        return None;
    }
    canonical_call_identity(host, call_creator, &session.call_creator).await?;
    let peer = canonical_call_identity(host, &call.from, &session.peer_jid).await?;
    Some((generation, peer))
}

/// Rolls back a video promotion whose `Enabled` announcement did not complete (failed, or the
/// ingress future was dropped during the write): video is torn down and its negotiation reset.
pub(super) struct PromotedVideoRollback<'a> {
    pub(super) registry: &'a wacore::voip_control::registry::CallRegistry,
    pub(super) call_id: &'a str,
    pub(super) generation: u64,
    pub(super) armed: bool,
}

impl Drop for PromotedVideoRollback<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if !self
            .registry
            .run_video_teardown(self.call_id, self.generation)
        {
            self.registry
                .send_video_ctl(self.call_id, self.generation, VideoControl::Disable);
        }
        self.registry.reset_video(self.call_id, self.generation);
    }
}
