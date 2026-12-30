use super::*;

const OPUS: &[u8] = &[0x58, 1, 2];

#[test]
fn padding_sharing_the_next_timestamp_does_not_hide_speech_cadence() {
    for step in [0, 320, SAMPLES] {
        let mut eng = opus_engine();
        let mut seq = u16::MAX - 3;
        for i in 0..4u32 {
            let timestamp = (u32::MAX - 480).wrapping_add(i * step);
            for payload in [&[][..], OPUS] {
                let header = crate::voip::rtp::RtpHeader {
                    ssrc: 1,
                    sequence_number: seq,
                    timestamp,
                    payload_type: 120,
                    marker: false,
                    extension_word: None,
                    video_extension: None,
                };
                assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
                eng.on_audio_rtp(u64::from(i) * 60, header, payload.to_vec());
                seq = seq.wrapping_add(1);
            }
        }
        assert_eq!(
            eng.active_audio_codec() == Some(AudioCodec::Opus),
            step == SAMPLES
        );
    }
}

#[test]
fn new_receive_keys_require_a_fresh_cadence_streak() {
    let mut eng = opus_engine();
    for (source, next) in [(1, "222222222222222:2@lid"), (2, PEER_LID)] {
        for seq in 1..=3 {
            receive(
                &mut eng,
                u64::from(source) * 200 + u64::from(seq) * 60,
                source,
                seq,
                OPUS,
            );
            assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
        }
        assert!(eng.rekey_recv(next));
    }
    for seq in 1..=4 {
        assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
        receive(&mut eng, 600 + u64::from(seq) * 60, 2, seq, OPUS);
    }
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
}

#[test]
fn failed_opus_sframe_conceals_once_without_credited_audio() {
    let mut cfg = config(true);
    cfg.enable_sframe = true;
    let mut peer = SframeSession::new(&cfg.call_key, PEER_LID, SELF_LID).unwrap();
    let mut eng = CallEngine::new(cfg, TxIdSource::sequential())
        .unwrap()
        .with_foreign_audio_codec(Box::new(StubForeignCodec { samples: 960 }));
    eng.switch_audio_codec(AudioCodec::Opus, CodecDecisionSource::Negotiated)
        .unwrap();
    for i in 0..2u16 {
        let seq = 10 + 3 * i;
        let now = u64::from(i) * 180;
        receive(&mut eng, now, 1, seq, &peer.encrypt(OPUS));
        let mut bad = peer.encrypt(OPUS);
        bad[0] ^= 1;
        receive(&mut eng, now + 60, 1, seq + 1, &bad);
        receive(&mut eng, now + 120, 1, seq + 2, &[]);
        assert_eq!(eng.media_stats().audio_frames_concealed, u32::from(i) + 1);
        assert_eq!(eng.media_stats().audio_produced(), u32::from(i) + 1);
        assert_eq!(eng.media_stats().sframe_decrypt_failed, u32::from(i) + 1);
        let pcm = eng.media.as_ref().unwrap().pcm.as_ref().unwrap();
        assert_eq!(pcm.jitter.len(), (usize::from(i) + 1) * 1920);
        assert!(pcm.jitter.iter().rev().take(960).all(|&s| s == 0));
    }
}

#[test]
fn a_failed_frame_cannot_establish_the_next_stream_or_rewind_audio() {
    let mut cfg = config(true);
    cfg.enable_sframe = true;
    cfg.audio = AudioConfig::OPUS_PCM;
    let mut peer = SframeSession::new(&cfg.call_key, PEER_LID, SELF_LID).unwrap();
    let mut eng = CallEngine::new(cfg, TxIdSource::sequential())
        .unwrap()
        .with_foreign_audio_codec(Box::new(StubForeignCodec { samples: 320 }));
    let twenty_ms = &[0x48, 1, 2];
    receive(&mut eng, 0, 1, 1, &peer.encrypt(twenty_ms));
    assert!(eng.rekey_recv(PEER_LID));
    let failed_frame = |peer: &mut SframeSession| {
        let mut failed = peer.encrypt(twenty_ms);
        failed[0] ^= 1;
        failed
    };
    receive(&mut eng, 10, 1, 20, &failed_frame(&mut peer));
    receive(&mut eng, 20, 1, 10, &peer.encrypt(twenty_ms));
    receive(&mut eng, 30, 2, 12, &failed_frame(&mut peer));
    receive(&mut eng, 40, 1, 9, &failed_frame(&mut peer));
    receive(&mut eng, 50, 1, 11, &failed_frame(&mut peer));
    assert_eq!(eng.media_stats().foreign_frames_decoded, 2);
    assert_eq!(eng.media_stats().audio_frames_concealed, 1);
    assert_eq!(eng.jitter_len(), 3 * 320);
}

#[test]
fn a_new_device_cannot_borrow_an_encoded_interval_from_the_same_ssrc() {
    let mut cfg = config(true);
    cfg.audio = AudioConfig::encoded(AudioFormat::MLOW_16KHZ_60MS);
    let mut eng = CallEngine::new(cfg, TxIdSource::sequential()).unwrap();
    for seq in 1..=7 {
        if seq == 4 {
            assert!(eng.rekey_recv("222222222222222:2@lid"));
        }
        assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
        receive(&mut eng, u64::from(seq) * 60, 1, seq, OPUS);
    }
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
}

#[test]
fn long_padding_runs_expire_missing_slots_across_sequence_wrap() {
    let frames = mlow_tone_frames(3);
    let mut eng = allocated_engine();
    let mut seq = 0u16;
    receive(&mut eng, 0, 1, seq, &frames[0]);
    for frame in &frames[1..] {
        for step in 2..=32768 {
            receive(&mut eng, 1, 1, seq.wrapping_add(step), &[]);
        }
        seq = seq.wrapping_add(32769);
        receive(&mut eng, 1, 1, seq, frame);
    }
    assert_eq!(eng.media_stats().audio_frames_decoded, 9);
    assert_eq!(eng.media_stats().audio_reorder_dropped, 0);
}

#[test]
fn a_window_jump_releases_held_speech_and_preserves_the_last_recoverable_slot() {
    let frames = mlow_tone_frames(4);
    for edge in [64u16, 65] {
        let mut eng = allocated_engine();
        receive(&mut eng, 0, 1, 0, &frames[0]);
        for seq in 2..=edge {
            receive(&mut eng, 1, 1, seq, &[]);
        }
        if edge == 64 {
            receive(&mut eng, 2, 1, 1, &frames[1]);
        }
        receive(&mut eng, 3, 1, edge + 1, &frames[2]);
        let count = if edge == 64 { 9 } else { 6 };
        assert_eq!(eng.media_stats().audio_frames_decoded, count);
        receive(&mut eng, 4, 1, edge + 3, &frames[3]);
        receive(&mut eng, 5, 1, edge + 100, &[]);
        assert_eq!(eng.media_stats().audio_frames_decoded, count + 3);
    }
}
