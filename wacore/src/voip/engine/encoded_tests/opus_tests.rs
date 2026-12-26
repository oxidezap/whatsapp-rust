use super::*;

#[test]
fn encoded_opus_round_trips_without_a_core_codec() {
    let cfg = config();
    let mut engine =
        CallEngine::new(cfg.clone(), Box::new(SequentialTxIds::new())).expect("engine");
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
    let mut engine =
        CallEngine::new(cfg.clone(), Box::new(SequentialTxIds::new())).expect("engine");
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
