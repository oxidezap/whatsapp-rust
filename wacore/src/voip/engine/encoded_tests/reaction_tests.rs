use super::*;

#[test]
fn direct_reaction_uses_pt119_retransmits_receives_and_deduplicates() {
    let cfg = config();
    let self_lid = cfg.self_lid.clone();
    let peer_lid = cfg.peer_lid.clone();
    let peer_jid: Jid = peer_lid.parse().expect("peer jid");
    let call_key = cfg.call_key.clone();
    let call_id = cfg.call_id.clone();
    let mut engine = CallEngine::new(cfg, Box::new(SequentialTxIds::new())).expect("engine");
    engine.start(0, 1_700_000_000_000);
    let _ = drain(&mut engine);

    // Outgoing direct reaction sends PT 119 on slot-6 SSRC and retransmits 9 more times.
    engine.allocated = true;
    engine.send_group_reaction(10, "👍").unwrap();
    let first = drain(&mut engine)
        .into_iter()
        .find_map(|output| match output {
            Output::Transmit(packet) => Some(packet),
            _ => None,
        })
        .expect("initial direct reaction packet");
    let mut receiver = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: &peer_lid,
        peer_lid: &self_lid,
        ssrc: 1,
        samples_per_packet: 50,
        warp_mi_tag_len: 4,
    })
    .unwrap();
    let (header, payload) = receiver.unprotect_audio(&first).unwrap();
    assert_eq!(header.payload_type, RTP_PAYLOAD_TYPE_APP_DATA);
    assert_eq!(app_data::decode_reactions(&payload).unwrap()[0].emoji, "👍");
    for retransmit in 1..APP_DATA_RETRANSMIT_COUNT {
        engine.handle_input(
            10 + u64::from(retransmit) * APP_DATA_RETRANSMIT_MS,
            Input::Timeout,
        );
        assert_eq!(
            drain(&mut engine)
                .iter()
                .filter(|output| matches!(output, Output::Transmit(_)))
                .count(),
            1
        );
    }

    // Incoming direct reaction decodes, deduplicates retransmits, and supports removal.
    let peer_id = ssrc::format_e2e_srtp_participant_id(&peer_lid);
    let mut sender = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: &peer_lid,
        peer_lid: &self_lid,
        ssrc: ssrc::derive_wasm_participant_ssrc(&call_id, &peer_id, ssrc::APP_DATA_SSRC_SLOT_WORD),
        samples_per_packet: 50,
        warp_mi_tag_len: 4,
    })
    .unwrap();
    assert!(sender.set_audio_payload_type(RTP_PAYLOAD_TYPE_APP_DATA));
    sender.set_audio_mlow_profile(false);

    let inbound = sender.protect_audio(&app_data::encode_reaction(3, "😂").unwrap());
    engine.handle_input(600, Input::RelayPacket(&inbound));
    assert!(drain(&mut engine).iter().any(|output| matches!(
        output,
        Output::Event(CallEvent::Reaction {
            participant,
            device,
            pid: None,
            emoji,
            removed: false,
        }) if *participant == peer_jid.to_non_ad()
            && *device == peer_jid
            && emoji.as_deref() == Some("😂")
    )));

    // Duplicate retransmit with same transaction id is suppressed.
    let duplicate = sender.protect_audio(&app_data::encode_reaction(3, "😂").unwrap());
    engine.handle_input(650, Input::RelayPacket(&duplicate));
    assert!(
        drain(&mut engine)
            .iter()
            .all(|output| !matches!(output, Output::Event(CallEvent::Reaction { .. })))
    );

    // Empty emoji removes the reaction.
    let removal = sender.protect_audio(&app_data::encode_reaction(4, "").unwrap());
    engine.handle_input(700, Input::RelayPacket(&removal));
    assert!(drain(&mut engine).iter().any(|output| matches!(
        output,
        Output::Event(CallEvent::Reaction {
            participant,
            emoji: None,
            removed: true,
            ..
        }) if *participant == peer_jid.to_non_ad()
    )));

    // Standalone PT 119 reactions must not increment unexpected payload counters.
    assert_eq!(engine.media_stats().rtp_payload_type_unexpected, 0);

    // Companion-device rekey resets watermark and decodes fresh companion reactions (tx=1).
    let companion_lid = "222222222222222:7@lid";
    let companion_jid: Jid = companion_lid.parse().expect("companion jid");
    assert!(engine.rekey_recv(companion_lid));
    let companion_id = ssrc::format_e2e_srtp_participant_id(companion_lid);
    let mut companion_sender = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: companion_lid,
        peer_lid: &self_lid,
        ssrc: ssrc::derive_wasm_participant_ssrc(
            &call_id,
            &companion_id,
            ssrc::APP_DATA_SSRC_SLOT_WORD,
        ),
        samples_per_packet: 50,
        warp_mi_tag_len: 4,
    })
    .unwrap();
    assert!(companion_sender.set_audio_payload_type(RTP_PAYLOAD_TYPE_APP_DATA));
    companion_sender.set_audio_mlow_profile(false);
    let companion_pkt =
        companion_sender.protect_audio(&app_data::encode_reaction(1, "🎉").unwrap());
    engine.handle_input(750, Input::RelayPacket(&companion_pkt));
    assert_eq!(
        drain(&mut engine)
            .iter()
            .filter(|output| matches!(
                output,
                Output::Event(CallEvent::Reaction {
                    participant,
                    device,
                    emoji,
                    removed: false,
                    ..
                }) if *participant == companion_jid.to_non_ad()
                    && *device == companion_jid
                    && emoji.as_deref() == Some("🎉")
            ))
            .count(),
        1
    );
}

#[test]
fn direct_reaction_state_carries_across_group_promotion() {
    let mut update = group_update();
    let mut cfg = config();
    let self_lid = cfg.self_lid.clone();
    let self_id = ssrc::format_e2e_srtp_participant_id(&self_lid);
    cfg.ssrc = ssrc::derive_wasm_relay_stream_ssrcs(&cfg.call_id, &self_id)[0];
    let peer_lid = cfg.peer_lid.clone();
    let call_key = cfg.call_key.clone();
    let call_id = cfg.call_id.clone();
    update.call_id = call_id.clone();
    update.rekey_requested = false;
    let self_jid: Jid = self_lid.parse().expect("self jid");
    let peer_jid: Jid = peer_lid.parse().expect("peer jid");
    update.participants[0].jid = self_jid.to_non_ad();
    update.participants[0].devices[0].jid = self_jid.clone();
    update.participants[1].jid = peer_jid.to_non_ad();
    update.participants[1].devices[0].jid = peer_jid.clone();
    update.participants[1].devices[0].pid = Some(2);

    let mut engine = CallEngine::new(cfg, Box::new(SequentialTxIds::new())).expect("engine");
    engine.start(0, 1_700_000_000_000);
    let _ = drain(&mut engine);

    engine.allocated = true;
    // Send and receive one reaction before promotion.
    engine.send_group_reaction(10, "👍").unwrap();
    let first_tx = drain(&mut engine)
        .into_iter()
        .find_map(|output| match output {
            Output::Transmit(p) => Some(p),
            _ => None,
        })
        .expect("first direct packet");
    let first_header = parse_rtp_header(&first_tx).expect("first header");

    let peer_id = ssrc::format_e2e_srtp_participant_id(&peer_lid);
    let mut peer_sender = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&call_key).into(),
        self_lid: &peer_lid,
        peer_lid: &self_lid,
        ssrc: ssrc::derive_wasm_participant_ssrc(&call_id, &peer_id, ssrc::APP_DATA_SSRC_SLOT_WORD),
        samples_per_packet: 50,
        warp_mi_tag_len: 4,
    })
    .unwrap();
    assert!(peer_sender.set_audio_payload_type(RTP_PAYLOAD_TYPE_APP_DATA));
    peer_sender.set_audio_mlow_profile(false);
    let inbound = peer_sender.protect_audio(&app_data::encode_reaction(3, "🔥").unwrap());
    engine.handle_input(20, Input::RelayPacket(&inbound));
    let _ = drain(&mut engine);

    // Promote without rotating epoch; sequence, tx counter, retries, and watermark must carry over.
    engine.apply_group_update(30, &update).expect("promotion");
    let _ = drain(&mut engine);
    let group = engine.group.as_ref().expect("group state");
    assert_eq!(group.reaction_transaction, 1);
    assert_eq!(group.pending_reactions.len(), 1);
    assert_eq!(
        group
            .reaction_last_seen
            .get(&peer_id)
            .map(|w| (w.pid, w.transaction_id)),
        Some((Some(2), 3))
    );

    engine.send_group_reaction(40, "👏").unwrap();
    let second_tx = drain(&mut engine)
        .into_iter()
        .find_map(|output| match output {
            Output::Transmit(p) => Some(p),
            _ => None,
        })
        .expect("post-promotion packet");
    let second_header = parse_rtp_header(&second_tx).expect("second header");
    assert!(second_header.sequence_number > first_header.sequence_number);
}

#[test]
fn group_reaction_uses_pt119_retransmits_and_deduplicates_per_sender() {
    let epoch = crate::types::byte_roles::GroupEpochKey::from_vec(vec![0x42; 32]);
    let update = group_update();
    let self_jid = update.participants[0].devices[0].jid.clone();
    let peer_jid = update.participants[1].devices[0].jid.clone();
    let mut engine = CallEngine::new(config(), Box::new(SequentialTxIds::new())).expect("engine");
    engine
        .configure_group(GroupEngineConfig {
            call_creator: update.call_creator.clone(),
            self_jid: self_jid.clone(),
            initial_update: update,
            direct_peer: None,
        })
        .unwrap();
    engine.apply_group_raw_epoch(7, epoch.as_slice()).unwrap();
    engine.start(0, 1_700_000_000_000);
    engine.allocated = true;
    let _ = drain(&mut engine);

    engine.send_group_reaction(10, "👍").unwrap();
    let first = drain(&mut engine)
        .into_iter()
        .find_map(|output| match output {
            Output::Transmit(packet) => Some(packet),
            _ => None,
        })
        .expect("initial reaction packet");
    let mut receiver = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&epoch).into(),
        self_lid: &peer_jid.to_string(),
        peer_lid: &self_jid.to_string(),
        ssrc: 1,
        samples_per_packet: 50,
        warp_mi_tag_len: 4,
    })
    .unwrap();
    let (header, payload) = receiver.unprotect_audio(&first).unwrap();
    assert_eq!(header.payload_type, RTP_PAYLOAD_TYPE_APP_DATA);
    assert_eq!(app_data::decode_reactions(&payload).unwrap()[0].emoji, "👍");
    for retransmit in 1..APP_DATA_RETRANSMIT_COUNT {
        engine.handle_input(
            10 + u64::from(retransmit) * APP_DATA_RETRANSMIT_MS,
            Input::Timeout,
        );
        assert_eq!(
            drain(&mut engine)
                .iter()
                .filter(|output| matches!(output, Output::Transmit(_)))
                .count(),
            1
        );
    }

    let peer_id = ssrc::format_e2e_srtp_participant_id(&peer_jid.to_string());
    let mut sender = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&epoch).into(),
        self_lid: &peer_jid.to_string(),
        peer_lid: &self_jid.to_string(),
        ssrc: ssrc::derive_wasm_participant_ssrc(
            "ENCODED-AUDIO-TEST",
            &peer_id,
            ssrc::APP_DATA_SSRC_SLOT_WORD,
        ),
        samples_per_packet: 50,
        warp_mi_tag_len: 4,
    })
    .unwrap();
    assert!(sender.set_audio_payload_type(RTP_PAYLOAD_TYPE_APP_DATA));
    sender.set_audio_mlow_profile(false);
    let inbound = sender.protect_audio(&app_data::encode_reaction(9, "👏").unwrap());
    engine.handle_input(500, Input::RelayPacket(&inbound));
    assert!(drain(&mut engine).iter().any(|output| matches!(
        output,
        Output::Event(CallEvent::Reaction {
            participant,
            emoji,
            removed: false,
            ..
        }) if *participant == peer_jid.to_non_ad() && emoji.as_deref() == Some("👏")
    )));
    engine.handle_input(501, Input::RelayPacket(&inbound));
    assert!(
        !drain(&mut engine)
            .iter()
            .any(|output| matches!(output, Output::Event(CallEvent::Reaction { .. })))
    );
    let removal = sender.protect_audio(&app_data::encode_reaction(10, "").unwrap());
    engine.handle_input(502, Input::RelayPacket(&removal));
    assert!(drain(&mut engine).iter().any(|output| matches!(
        output,
        Output::Event(CallEvent::Reaction {
            participant,
            emoji: None,
            removed: true,
            ..
        }) if *participant == peer_jid.to_non_ad()
    )));

    let mut migrated = group_update();
    migrated.transaction_id = 8;

    migrated.participants[1].devices[0].pid = Some(9);
    engine
        .apply_group_update(1, &migrated)
        .expect("replace the participant media session");
    let restarted = sender.protect_audio(&app_data::encode_reaction(1, "🔄").unwrap());
    engine.handle_input(503, Input::RelayPacket(&restarted));
    assert!(drain(&mut engine).iter().any(|output| matches!(
        output,
        Output::Event(CallEvent::Reaction {
            participant,
            pid: Some(9),
            emoji,
            removed: false,
            ..
        }) if *participant == peer_jid.to_non_ad() && emoji.as_deref() == Some("🔄")
    )));

    let mut departed = group_update();
    departed.transaction_id = 9;
    departed.participants.truncate(1);
    engine
        .apply_group_update(2, &departed)
        .expect("remove participant");
    let mut rejoined = group_update();
    rejoined.transaction_id = 10;
    engine
        .apply_group_update(3, &rejoined)
        .expect("rejoin participant");
    let restarted = sender.protect_audio(&app_data::encode_reaction(1, "✅").unwrap());
    engine.handle_input(504, Input::RelayPacket(&restarted));
    assert!(drain(&mut engine).iter().any(|output| matches!(
        output,
        Output::Event(CallEvent::Reaction {
            participant,
            emoji,
            removed: false,
            ..
        }) if *participant == peer_jid.to_non_ad() && emoji.as_deref() == Some("✅")
    )));
}

#[test]
fn pending_group_reaction_retransmissions_are_bounded() {
    let epoch = crate::types::byte_roles::GroupEpochKey::from_vec(vec![0x42; 32]);
    let update = group_update();
    let self_jid = update.participants[0].devices[0].jid.clone();
    let mut engine = CallEngine::new(config(), Box::new(SequentialTxIds::new())).expect("engine");
    engine
        .configure_group(GroupEngineConfig {
            call_creator: update.call_creator.clone(),
            self_jid,
            initial_update: update,
            direct_peer: None,
        })
        .unwrap();
    engine.apply_group_raw_epoch(7, epoch.as_slice()).unwrap();
    engine.start(0, 1_700_000_000_000);
    let _ = drain(&mut engine);

    for index in 0..=MAX_PENDING_REACTIONS {
        engine
            .send_group_reaction(10, &format!("reaction-{index}"))
            .unwrap();
        let _ = drain(&mut engine);
    }

    let pending = &engine.group.as_ref().unwrap().pending_reactions;
    assert_eq!(pending.len(), MAX_PENDING_REACTIONS);
    assert_eq!(
        app_data::decode_reactions(&pending.front().unwrap().payload).unwrap()[0].transaction_id,
        2,
        "the newest bounded retry window must supersede the oldest pending reaction"
    );
}

#[test]
fn group_rekey_discards_reaction_retries_protected_with_the_old_epoch() {
    let epoch = crate::types::byte_roles::GroupEpochKey::from_vec(vec![0x42; 32]);
    let update = group_update();
    let self_jid = update.participants[0].devices[0].jid.clone();
    let mut engine = CallEngine::new(config(), Box::new(SequentialTxIds::new())).expect("engine");
    engine
        .configure_group(GroupEngineConfig {
            call_creator: update.call_creator.clone(),
            self_jid,
            initial_update: update,
            direct_peer: None,
        })
        .unwrap();
    engine.apply_group_raw_epoch(7, epoch.as_slice()).unwrap();
    engine.start(0, 1_700_000_000_000);
    let _ = drain(&mut engine);
    engine.send_group_reaction(10, "👍").unwrap();
    let _ = drain(&mut engine);

    let mut rekey = group_update();
    rekey.transaction_id = 8;
    rekey.rekey_requested = true;
    assert_eq!(
        engine.apply_group_update(20, &rekey).unwrap(),
        GroupRosterApply::Applied
    );
    assert!(
        engine
            .group
            .as_ref()
            .is_some_and(|group| group.pending_reactions.is_empty()),
        "retries protected with the old app-data key must not cross the epoch boundary"
    );
    let _ = drain(&mut engine);

    engine.handle_input(10 + APP_DATA_RETRANSMIT_MS, Input::Timeout);
    assert!(
        drain(&mut engine)
            .iter()
            .all(|output| !matches!(output, Output::Transmit(_))),
        "the due old-epoch retry must not be transmitted while rekey is pending"
    );
}
