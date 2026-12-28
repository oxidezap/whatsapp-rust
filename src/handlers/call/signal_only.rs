use super::*;

/// Without the call registry only offer receipts, identity learning and offline missed calls
/// remain.
#[cfg(not(feature = "voip-control"))]
pub(super) async fn handle_signal_only(
    client: Arc<Client>,
    nr: &wacore_binary::NodeRef<'_>,
    cancelled: &mut bool,
) -> bool {
    // Typed only when the action the parser dispatches is typed; a trailing typed child after
    // another action is never applied.
    let typed_control_type = nr
        .children()
        .and_then(|children| {
            children
                .iter()
                .find(|child| CallActionTag::try_from(child.tag.as_ref()).is_ok())
        })
        .filter(|child| {
            matches!(
                CallActionTag::try_from(child.tag.as_ref()),
                Ok(CallActionTag::WaitingRoomUpdate)
                    | Ok(CallActionTag::RaiseHand)
                    | Ok(CallActionTag::ScreenShare)
                    | Ok(CallActionTag::GroupUpdate)
            )
        })
        .map(|child| child.tag.as_ref());
    // WA Web acks every non-receipt call action with `type=<action tag>`
    // (WAWebHandleVoipCall, ack builder fed `payloadTag`).
    let typed_control_ack =
        typed_control_type.and_then(|action_type| build_call_control_ack(nr, action_type));
    if typed_control_type.is_some() {
        // These actions require a typed ACK. Never let the router send its generic ACK,
        // including when parsing fails or the typed send itself fails.
        *cancelled = true;
    }
    match parse_call_stanza(nr) {
        Ok(Some(call)) => {
            if let Some(action_type) = typed_control_type {
                let Some(ack) = typed_control_ack else {
                    warn!("call: {action_type} stanza has no routable id; leaving it uncommitted");
                    return true;
                };
                if let Err(error) = client.send_node(ack).await {
                    warn!("call: failed to send typed {action_type} ack: {error}");
                    return true;
                }
            }
            debug!(
                "call: received {} for {} from {}",
                call.action.wire_tag(),
                call.action.call_id(),
                call.from.observe()
            );
            let is_offer = matches!(call.action, CallAction::Offer { .. });
            let announcement = call.is_voice_chat_announcement();
            if announcement && call.is_stale_offer() {
                learn_offer_identity(&client, &call).await;
                return true;
            }
            let is_offer_notice = matches!(call.action, CallAction::OfferNotice { .. });
            // An offer is stale when the server marked it `is_call_ended`, or once it waited
            // 30 s or more in the offline queue (`e`); the `offline` flag alone does not decide
            // it, so a fresh replay still rings (WAWebVoipIncomingOfferRoute.isFreshIncomingOffer).
            // offer_notice keeps the offline-flag rule.
            if (is_offer && call.is_stale_offer()) || (is_offer_notice && call.offline) {
                learn_offer_identity(&client, &call).await;
                // WA Web dedups its stale missed log only by enc fingerprint
                // (nonempty direct `<enc>` child). Claim the digest synchronously
                // after learning, with no await before the notice below, so a
                // delivery cancelled during learning claims nothing.
                // Enc-less deliveries have no key and always surface, as in
                // WA Web. No timestamp means no notice and no claim. The router
                // generic ack is untouched either way.
                let duplicate = call.timestamp.is_some()
                    && pending_offers::stale_claim_key(
                        call.action.call_creator(),
                        call.action.call_id(),
                        pending_offers::stale_offer_enc_bytes(nr),
                        pending_offers::stale_notice_outcome(&call.offer_state),
                    )
                    .is_some_and(|key| !client.pending_call_offers.claim_stale_offer_notice(key));
                // The call is dead. Don't ack or ring it; surface a non-ringing outcome so a
                // consumer can't auto-accept it. An ended offer whose terminate_reason says
                // another device answered or declined is that device's outcome, not a missed
                // call -- mirroring the voip-control ingress.
                if !duplicate && let Some(timestamp) = call.timestamp {
                    let from = call.from.clone();
                    let call_id = call.action.call_id().to_string();
                    let event = match elsewhere_outcome(call.terminate_reason()) {
                        Some(outcome) if call.is_call_ended() => Event::CallEndedElsewhere(
                            CallEndedElsewhere::new(from, call_id, timestamp, outcome),
                        ),
                        _ => Event::MissedCall(MissedCall::new(
                            from,
                            call_id,
                            timestamp,
                            if call.is_call_ended() {
                                MissedReason::Ended
                            } else {
                                MissedReason::Offline
                            },
                        )),
                    };
                    client.core.event_bus.dispatch(event);
                }
                return true;
            }
            // Keep the offer's liveness through the receipt and identity-learning awaits. The
            // guard also removes an offer if its handler is cancelled.
            let pending_offer = is_offer.then(|| {
                if announcement {
                    client.pending_call_offers.register_announcement(&call)
                } else {
                    client.pending_call_offers.register(call.action.call_id())
                }
            });
            if matches!(call.action, CallAction::Terminate { .. }) {
                client.pending_call_offers.terminate(call.action.call_id());
            }
            if is_offer && let Err(e) = send_offer_ack_receipt(&client, &call).await {
                warn!("call: failed to send offer ack receipt: {e}");
            }
            learn_offer_identity(&client, &call).await;
            if pending_offer
                .as_ref()
                .is_none_or(|offer| offer.claim_dispatch())
            {
                client
                    .core
                    .event_bus
                    .dispatch(Event::IncomingCall(Box::new(call)));
            }
        }
        Ok(None) => {
            if let Some(ack) = typed_control_ack
                && let Err(error) = client.send_node(ack).await
            {
                warn!("call: failed to acknowledge unrecognized typed control: {error}");
            }
            debug!("call: ignoring unrecognized action (forward-compat)");
        }
        Err(e) => {
            if let Some(ack) = typed_control_ack
                && let Err(error) = client.send_node(ack).await
            {
                warn!("call: failed to acknowledge malformed typed control: {error}");
            }
            warn!("call: failed to parse stanza: {e}");
        }
    }
    true
}
