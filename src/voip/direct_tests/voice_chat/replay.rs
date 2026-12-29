use super::*;

fn buffered_rekey() -> wacore::types::call::IncomingCall {
    let rekey = NodeBuilder::new("call")
        .attr("from", peer().with_device(1))
        .attr("id", "CANCELLED-REKEY")
        .children([NodeBuilder::new("enc_rekey")
            .attr("call-id", "GROUP-CALL")
            .attr("call-creator", peer())
            .attr("transaction-id", "2")
            .children([
                NodeBuilder::new("encopt").attr("keygen", "2").build(),
                NodeBuilder::new("enc")
                    .attr("type", "msg")
                    .attr("v", "2")
                    .bytes(vec![0x33; 48])
                    .build(),
            ])
            .build()])
        .build();
    parse_call_stanza(&rekey.as_node_ref()).unwrap().unwrap()
}

#[tokio::test]
async fn cancelling_replay_after_queuing_the_answer_never_repeats_a_receipt() {
    let host = Host::new();
    let registry = host.call_registry();
    assert!(registry.buffer_initial_group_control(buffered_rekey()));
    let call = parse_call_stanza(&voice_offer(true, false).as_node_ref())
        .unwrap()
        .unwrap();
    let mut session =
        wacore::voip_control::CallSession::new_incoming("GROUP-CALL", call.from.clone(), peer());
    session.group = call.group.as_deref().cloned();
    let generation = registry
        .admit_ringing_group_offer(session)
        .unwrap()
        .unwrap()
        .generation;
    let dyn_host: Arc<dyn DirectCallHost> = host.clone();
    host.gate_sends.store(true, Ordering::Relaxed);
    {
        let mut attempt = crate::voip::call_ingress::GroupOfferAttempt::new(
            &dyn_host,
            &call,
            generation,
            host.state.epoch(),
        );
        let mut controls = Vec::new();
        let mut replay = std::pin::pin!(attempt.replay_pending(&dyn_host, &mut controls));
        assert!(futures::poll!(replay.as_mut()).is_pending());
        assert_eq!(host.sent.lock().unwrap().len(), 1);
        assert!(registry.remove_if_current("GROUP-CALL", generation));
    }
    host.gate_sends.store(false, Ordering::Relaxed);
    tokio::task::yield_now().await;
    assert_eq!(host.sent.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn cancelled_delivery_answers_rekeys_only_on_the_original_connection() {
    for (disconnect, expired, during_cleanup) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (true, true, false),
        (false, false, true),
    ] {
        let host = Host::new();
        let registry = host.call_registry();
        let rekey = buffered_rekey();
        if expired {
            registry.restore_initial_group_controls(vec![(rekey, wacore::time::Instant::ZERO)]);
        } else {
            assert!(registry.buffer_initial_group_control(rekey));
        }
        let (release, gate) = oneshot::channel();
        *host.next_write.lock().unwrap() = Some(gate);
        let offer = voice_offer(true, false);
        let node = offer.as_node_ref();
        let mut invite = Box::pin(direct::ingest_call(host.clone(), &node));
        assert!(futures::poll!(invite.as_mut()).is_pending());
        let generation = registry.generation_of("GROUP-CALL").unwrap();
        assert!(!registry.has_pending_initial_rekeys());
        assert!(registry.remove_if_current("GROUP-CALL", generation));
        if disconnect {
            direct::disconnect(&*host);
        }
        let (started, observed) = oneshot::channel();
        if during_cleanup {
            let owner = host.clone();
            *host.during_connection_check.lock().unwrap() = Some(Box::new(move || {
                direct::disconnect(&*owner);
                started.send(()).unwrap();
            }));
        }
        drop(invite);
        let _ = release.send(());
        if during_cleanup {
            tokio::time::timeout(std::time::Duration::from_secs(2), observed)
                .await
                .unwrap()
                .unwrap();
        } else {
            tokio::task::yield_now().await;
        }
        let answers = host
            .sent
            .lock()
            .unwrap()
            .iter()
            .filter(|node| node.tag == "receipt" && node.get_optional_child("enc_rekey").is_some())
            .count();
        assert_eq!(answers, usize::from(!disconnect && !during_cleanup));
    }
}
