use super::*;

#[test]
fn encoded_opus_round_trips_without_a_core_codec() {
    let cfg = config();
    let mut engine = CallEngine::new(cfg.clone(), TxIdSource::sequential()).expect("engine");
    engine.start(0, 1_700_000_000_000);
    let _ = drain(&mut engine);

    let mut peer = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&cfg.call_key).into(),
        self_lid: PEER_LID,
        peer_lid: SELF_LID,
        ssrc: cfg.ssrc,
        samples_per_packet: AudioFormat::OPUS_16KHZ_60MS.rtp_timestamp_step,
        warp_mi_tag_len: cfg.warp_mi_tag_len,
    })
    .expect("peer pipeline");
    assert!(peer.set_audio_payload_type(AudioFormat::OPUS_16KHZ_60MS.rtp_payload_type));

    let outbound = [0x08, 0x11, 0x22, 0x33];
    engine.handle_input(1, Input::EncodedAudio(&outbound));
    let protected = drain(&mut engine)
        .into_iter()
        .find_map(|output| match output {
            Output::Transmit(packet) => Some(packet),
            _ => None,
        })
        .expect("protected audio");
    let (header, recovered) = peer
        .unprotect_audio(&protected)
        .expect("peer decrypts outbound audio");
    assert_eq!(header.payload_type, 120);
    assert!(!header.marker);
    assert_eq!(recovered, outbound);

    let inbound = [0x08, 0x44, 0x55, 0x66];
    let protected = peer.protect_audio(&inbound);
    engine.handle_input(2, Input::RelayPacket(&protected));
    let frame = drain(&mut engine)
        .into_iter()
        .find_map(|output| match output {
            Output::EncodedAudio(frame) => Some(frame),
            _ => None,
        })
        .expect("encoded output");
    assert_eq!(frame.data.as_ref(), inbound);
    assert_eq!(frame.payload_type, 120);
    assert_eq!(frame.codec, AudioCodec::Opus);
    assert_eq!(frame.format, AudioFormat::OPUS_16KHZ_60MS);
}

// A source fixed to the escape keeps sending escape bytes after the call downgrades off it --
// it is immutable by contract. Compared on the codec alone both formats read `Opus`, so the
// guard passed and rewritten TOCs went to a peer that registered RFC Opus: the outbound half of
// #1105, from a fix meant to cure it. The engine restores the byte the escape rewrote.
#[test]
fn an_encoded_escape_source_is_translated_after_a_downgrade_to_native_opus() {
    let mut cfg = config();
    cfg.audio = AudioConfig::encoded(AudioFormat::OPUS_MLOW_16KHZ_60MS);
    let mut engine = CallEngine::new(cfg.clone(), TxIdSource::sequential()).expect("engine");
    engine.start(0, 1_700_000_000_000);
    let _ = drain(&mut engine);

    let mut peer = MediaPipeline::new(&MediaPipelineParams {
        key_material: (&cfg.call_key).into(),
        self_lid: PEER_LID,
        peer_lid: SELF_LID,
        ssrc: cfg.ssrc,
        samples_per_packet: AudioFormat::OPUS_16KHZ_60MS.rtp_timestamp_step,
        warp_mi_tag_len: cfg.warp_mi_tag_len,
    })
    .expect("peer pipeline");
    assert!(peer.set_audio_payload_type(AudioFormat::OPUS_16KHZ_60MS.rtp_payload_type));

    // The same packet in both spellings: TOC 0xDD is what the escape puts on the wire for the
    // RFC code-3 packet 0xEB, and only the first byte differs.
    let escaped = [0xDDu8, 0x03, 0x11, 0x22, 0x33];
    let mut rfc = escaped;
    depacketize_opus_from_mlow(&mut rfc).expect("the escape is translatable");
    assert_ne!(rfc[0], escaped[0]);

    engine
        .switch_audio_codec(AudioCodec::Opus, CodecDecisionSource::Negotiated)
        .expect("the peer cleared the capability");
    assert_eq!(engine.active_audio_codec(), Some(AudioCodec::Opus));

    engine.handle_input(2, Input::EncodedAudio(&escaped));
    let protected: Vec<_> = drain(&mut engine)
        .into_iter()
        .filter_map(|output| match output {
            Output::Transmit(packet) => Some(packet),
            _ => None,
        })
        .collect();
    assert_eq!(protected.len(), 1, "the frame still goes out");
    let (_, payload) = peer
        .unprotect_audio(&protected[0])
        .expect("peer decrypts outbound audio");
    assert_eq!(
        payload, rfc,
        "and carries the RFC TOC the peer's decoder expects"
    );
    assert_eq!(engine.media_stats().outbound_frames_without_encoder, 0);

    // The escape's SID token has no RFC spelling. Dropped rather than sent as garbage, and
    // counted so a source stuck in DTX is visible.
    engine.handle_input(3, Input::EncodedAudio(&[0x90]));
    assert!(
        drain(&mut engine)
            .iter()
            .all(|output| !matches!(output, Output::Transmit(_)))
    );
    assert_eq!(engine.media_stats().outbound_frames_without_encoder, 1);
}

fn carried(seq: u16, timestamp: u32, ssrc: u32, data: &[u8]) -> Vec<u8> {
    let mut packet = crate::voip::rtp::encode_rtp_header(&crate::voip::rtp::RtpHeader {
        marker: false,
        payload_type: 120,
        sequence_number: seq,
        timestamp,
        ssrc,
        extension_word: None,
        video_extension: None,
    });
    if data.is_empty() {
        packet[0] |= 0x20;
        packet.push(1);
    } else {
        packet.extend_from_slice(data);
    }
    packet
}

fn repair_across_padding(mut eng: CallEngine) {
    let speech = &[0x58, 1, 2];
    for (i, other) in [1, 2].into_iter().enumerate() {
        let seq = 10 + 4 * i as u16;
        let packet = |n: u16| carried(n, u32::from(n) * 960, 1, speech);
        eng.on_piggybacked_audio(0, &packet(seq));
        eng.on_piggybacked_audio(1, &carried(seq + 2, u32::from(seq + 2) * 960, other, &[]));
        eng.on_recovered_audio(2, &packet(seq + 1));
        eng.on_recovered_audio(3, &packet(seq - 1));
        assert_eq!(eng.media_stats().audio_produced(), 2 * (i as u32 + 1));
        eng.on_recovered_audio(4, &packet(seq + 1));
        assert_eq!(eng.media_stats().audio_produced(), 2 * (i as u32 + 1));
    }
}

#[test]
fn encoded_repair_uses_delivered_speech_instead_of_padding() {
    repair_across_padding(CallEngine::new(config(), TxIdSource::sequential()).unwrap());
}

#[cfg(not(feature = "voip-mlow"))]
#[test]
fn native_pcm_repair_uses_decoded_speech_instead_of_padding() {
    let mut cfg = config();
    cfg.audio = AudioConfig::OPUS_PCM;
    repair_across_padding(
        CallEngine::new(cfg, TxIdSource::sequential())
            .unwrap()
            .with_foreign_audio_codec(Box::new(DecodeToConstant(1234))),
    );
}

#[test]
fn encoded_cadence_survives_padding_with_a_shared_timestamp() {
    let mut cfg = config();
    cfg.audio = AudioConfig::encoded(AudioFormat::MLOW_16KHZ_60MS);
    let mut eng = CallEngine::new(cfg, TxIdSource::sequential()).unwrap();
    for i in 0..4u16 {
        let ts = u32::from(i) * 960;
        eng.on_piggybacked_audio(0, &carried(3 * i, ts.wrapping_sub(480), 1, &[]));
        eng.on_piggybacked_audio(0, &carried(3 * i + 1, ts, 1, &[]));
        eng.on_piggybacked_audio(0, &carried(3 * i + 2, ts, 1, &[0x58, 1, 2]));
    }
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
}

#[test]
fn recovered_audio_cannot_rewind_output_across_wrap_or_reordered_originals() {
    let mut eng = CallEngine::new(config(), TxIdSource::sequential()).unwrap();
    let audio = |seq, ts, source| carried(seq, ts, source, &[0x58, 1, 2]);
    eng.on_piggybacked_audio(0, &audio(65535, u32::MAX - 959, 1));
    eng.on_recovered_audio(1, &audio(0, 0, 1));
    eng.on_piggybacked_audio(2, &audio(65534, u32::MAX - 1919, 1));
    let delivered = eng.media_stats().audio_frames_delivered;
    assert_eq!(delivered, 3);
    eng.on_recovered_audio(3, &audio(65533, u32::MAX - 959, 1));
    eng.on_recovered_audio(4, &audio(1, 0, 1));
    assert_eq!(eng.media_stats().audio_frames_delivered, delivered);
    eng.on_recovered_audio(5, &audio(1, 960, 1));
    eng.on_recovered_audio(6, &audio(2, 99, 2));
    assert_eq!(eng.media_stats().audio_frames_delivered, delivered + 2);
}

#[test]
fn early_padding_survives_delayed_speech_and_repairs_in_encoded_calls() {
    for repair in [false, true] {
        for lookahead in [1u16, 3] {
            let mut cfg = config();
            cfg.audio = AudioConfig::encoded(AudioFormat::MLOW_16KHZ_60MS);
            let mut eng = CallEngine::new(cfg, TxIdSource::sequential()).unwrap();
            let packet = |i: u16, payload: &[u8]| {
                carried(
                    (u16::MAX - 2).wrapping_add(i),
                    (u32::MAX - 1600).wrapping_add(u32::from(i) * 960),
                    1,
                    payload,
                )
            };
            let opus = &[0x58, 1, 2];
            eng.on_piggybacked_audio(0, &packet(0, opus));
            for i in 1..=3 {
                assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
                for n in 0..lookahead {
                    eng.on_piggybacked_audio(2 * i, &packet(2 * i as u16 + 2 * n, &[]));
                }
                let speech = packet(2 * i as u16 - 1, opus);
                if repair {
                    eng.on_recovered_audio(2 * i + 1, &speech);
                } else {
                    eng.on_piggybacked_audio(2 * i + 1, &speech);
                }
            }
            assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
            assert_eq!(eng.media_stats().audio_frames_delivered, 4);
        }
    }
}
