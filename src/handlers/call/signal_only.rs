use super::*;

/// Without the call registry only offer receipts, identity learning and offline missed calls
/// remain.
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
            let event = Event::IncomingCall(Box::new(call));
            if announcement && let Some(offer) = pending_offer.as_ref() {
                *cancelled |= !offer.dispatch_announcement(&client, event);
            } else if pending_offer.as_ref().is_none_or(|offer| offer.is_alive()) {
                client.core.event_bus.dispatch(event);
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

#[cfg(test)]
mod tests {
    use super::super::identity_tests::{deliver, identity_offer_for, identity_terminate};
    use super::*;
    use crate::test_utils::create_test_client;
    use crate::test_utils::{
        create_iq_test_client, decrypt_wire_frames, node_to_owned_ref, wait_for_outbound_tasks,
    };
    use wacore::types::events::{ChannelEventHandler, Connected, EventInterest, EventKind};
    use wacore_binary::{Jid, builder::NodeBuilder};

    #[tokio::test]
    async fn overflow_does_not_let_an_overlapping_replay_ack_an_undelivered_announcement() {
        let (client, transport) = create_iq_test_client().await;
        let peer = Jid::lid("100000000000001");
        let node = NodeBuilder::new("call")
            .attr("from", &peer)
            .attr("id", "ANNOUNCEMENT")
            .attr("t", "1766847151")
            .children([NodeBuilder::new("offer")
                .attr("call-id", "CALL")
                .attr("call-creator", &peer)
                .attr("lightweight", "1")
                .children([NodeBuilder::new("silence")
                    .attr("reason", "vc_init")
                    .build()])
                .build()])
            .build();
        let call = parse_call_stanza(&node.as_node_ref()).unwrap().unwrap();
        // A copy still awaiting identity learning keeps the delivery alive across replays.
        let parked = client.pending_call_offers.register_announcement(&call);
        let bus = &client.core.event_bus;
        let (blocked, mailbox) = ChannelEventHandler::with_capacity(1);
        let subscription = client.subscribe(
            EventInterest::of(&[EventKind::Connected, EventKind::IncomingCall]),
            blocked.clone(),
        );
        let (fast, alerts) = ChannelEventHandler::new();
        let _fast = client.subscribe(EventInterest::of(&[EventKind::IncomingCall]), fast);
        let fill = bus.begin_guaranteed_section();
        for _ in 0..4096 {
            bus.dispatch(Event::Connected(Connected::builder().build()));
            if blocked.stats().dropped_full > 0 {
                break;
            }
        }
        assert_eq!(blocked.stats().dropped_full, 1);
        drop(fill);
        let ack_count = || {
            decrypt_wire_frames(&transport.sent(), &[0; 32])
                .iter()
                .filter(|frame| {
                    let unpacked = wacore_binary::util::unpack(frame).unwrap();
                    let sent = OwnedNodeRef::new(unpacked.into_owned()).unwrap();
                    sent.get().tag == "ack"
                        && sent.get().attrs().optional_string("id").as_deref()
                            == Some("ANNOUNCEMENT")
                })
                .count()
        };
        let replay = || async {
            client
                .process_decrypted_node(Arc::try_unwrap(node_to_owned_ref(&node)).unwrap())
                .await;
            client
                .outbound_flush
                .flush(&*client.runtime, std::time::Duration::from_secs(5))
                .await;
            wait_for_outbound_tasks(&client).await;
        };
        replay().await;
        assert_eq!(blocked.stats().dropped_full, 1, "rejected before fan-out");
        assert_eq!(ack_count(), 0);
        replay().await;
        assert_eq!(
            ack_count(),
            0,
            "overflow must not turn a replay into an empty success"
        );

        assert!(
            alerts.is_empty(),
            "an overflow retry must not partially deliver"
        );
        drop((subscription, mailbox));
        drop(parked);
        crate::test_utils::poll_until("abandoned queue drains after unsubscribe", || {
            bus.captured_pending() == 0
        })
        .await;
        // A retained event is still owed to the full mailbox. An overlapping
        // copy must neither dispatch again nor ACK ahead of the original.
        let (live, events) = ChannelEventHandler::with_capacity(1);
        let _subscription = client.subscribe(
            EventInterest::of(&[EventKind::Connected, EventKind::IncomingCall]),
            live,
        );
        bus.dispatch(Event::Connected(Connected::builder().build()));
        let mut queued = Box::pin(replay());
        tokio::select! {
            () = &mut queued => panic!("delivery completed before the mailbox had space"),
            () = crate::test_utils::poll_until("one retained announcement", || bus.captured_pending() == 1) => {}
        }
        assert_eq!(bus.captured_pending(), 1);
        client.pending_call_offers.terminate("CALL");
        tokio::time::timeout(std::time::Duration::from_secs(5), replay())
            .await
            .expect("duplicate must not queue a second event");
        assert_eq!(ack_count(), 0);
        assert_eq!(bus.captured_pending(), 1);
        assert!(matches!(
            events.try_recv().as_deref(),
            Ok(Event::Connected(_))
        ));
        let parked = client.pending_call_offers.register_announcement(&call);
        queued.await;
        assert!(matches!(
            events.try_recv().as_deref(),
            Ok(Event::IncomingCall(_))
        ));
        assert_eq!(ack_count(), 1);
        replay().await;
        assert!(events.is_empty());
        assert_eq!(ack_count(), 2);
        assert!(matches!(
            alerts.try_recv().as_deref(),
            Ok(Event::IncomingCall(_))
        ));
        assert!(alerts.is_empty());
        drop(parked);
        assert_eq!(client.pending_call_offers.len(), 0);
        replay().await;
        assert!(events.is_empty() && alerts.is_empty());
        assert_eq!(ack_count(), 3);
    }

    #[tokio::test]
    async fn overlapping_signal_offers_dispatch_once_per_delivery() {
        for (first, second, second_id, terminate, expected) in [
            ("vc_init", "vc_init", "A", false, vec!["vc_init"]),
            ("vc_wave", "vc_wave", "A", false, vec!["vc_wave"]),
            ("invite", "invite", "A", false, vec!["invite"]),
            ("vc_init", "vc_wave", "A", false, vec!["vc_init", "vc_wave"]),
            ("vc_wave", "vc_wave", "B", false, vec!["vc_wave", "vc_wave"]),
            ("vc_init", "vc_wave", "B", true, vec!["vc_wave"]),
            ("vc_wave", "vc_wave", "A", true, vec!["vc_wave"]),
            ("vc_wave", "invite", "A", false, vec!["vc_wave", "invite"]),
            ("invite", "vc_wave", "A", false, vec!["invite", "vc_wave"]),
        ] {
            let client = create_test_client().await;
            let (handler, events) = ChannelEventHandler::new();
            let _subscription = client.subscribe_handler(handler);
            let guard = client.lid_pn_cache.lock_mutation().await;
            let mut first_ack = false;
            let mut second_ack = false;
            let mut one = Box::pin(CallHandler.handle(
                client.clone(),
                identity_offer_for(Some(first), "A"),
                &mut first_ack,
            ));
            assert!(futures::poll!(one.as_mut()).is_pending());
            if terminate {
                deliver(&client, &identity_terminate()).await;
                assert!(
                    matches!(events.try_recv().as_deref(), Ok(Event::IncomingCall(call)) if matches!(call.action, CallAction::Terminate { .. }))
                );
            }
            let mut two = Box::pin(CallHandler.handle(
                client.clone(),
                identity_offer_for(Some(second), second_id),
                &mut second_ack,
            ));
            assert!(futures::poll!(two.as_mut()).is_pending());
            drop(guard);
            assert!(one.await && two.await);
            assert!(!first_ack && !second_ack);
            let delivered: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
                .map(|event| {
                    let Event::IncomingCall(call) = &*event else {
                        panic!("expected an offer")
                    };
                    if call.is_voice_chat_announcement() {
                        call.silence_reason.clone().unwrap()
                    } else {
                        "invite".to_owned()
                    }
                })
                .collect();
            assert_eq!(
                delivered, expected,
                "{first} then {second} ({second_id}), terminate={terminate}"
            );
            assert_eq!(client.pending_call_offers.len(), 0);
        }
    }
}
