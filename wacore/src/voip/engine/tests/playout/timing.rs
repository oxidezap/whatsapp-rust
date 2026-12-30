use super::*;

const OPUS: &[u8] = &[0x58, 1, 2];

fn receive_at(
    eng: &mut CallEngine,
    now: Millis,
    sequence_number: u16,
    timestamp: u32,
    payload: &[u8],
) {
    let header = crate::voip::rtp::RtpHeader {
        ssrc: 1,
        sequence_number,
        timestamp,
        payload_type: 120,
        marker: false,
        extension_word: None,
        video_extension: None,
    };
    eng.on_audio_rtp(now, header, payload.to_vec());
}

#[test]
fn padding_sharing_the_next_timestamp_does_not_hide_speech_cadence() {
    for step in [0, 320, SAMPLES] {
        let mut eng = opus_engine();
        let mut seq = u16::MAX - 3;
        for i in 0..4u32 {
            let timestamp = (u32::MAX - 480).wrapping_add(i * step);
            for payload in [&[][..], OPUS] {
                assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
                receive_at(&mut eng, u64::from(i) * 60, seq, timestamp, payload);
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

fn protected_opus_call() -> (CallEngine, SframeSession) {
    let mut cfg = config(true);
    cfg.audio = AudioConfig::OPUS_PCM;
    cfg.enable_sframe = true;
    let peer = SframeSession::new(&cfg.call_key, PEER_LID, SELF_LID).unwrap();
    let mut eng = CallEngine::new(cfg, TxIdSource::sequential())
        .unwrap()
        .with_foreign_audio_codec(Box::new(StubForeignCodec { samples: 960 }));
    eng.start(0, 0);
    let _ = drain(&mut eng);
    allocate(&mut eng);
    (eng, peer)
}

fn failed_opus(peer: &mut SframeSession) -> Vec<u8> {
    let mut bad = peer.encrypt(OPUS);
    bad[0] ^= 1;
    bad
}

#[test]
fn a_failed_opus_frame_leaves_earlier_speech_open_for_delivery_and_repair() {
    let (mut eng, mut peer) = protected_opus_call();
    let mut tx = direct_peer_audio(&config(true).call_key);
    for (i, repair) in [false, true].into_iter().enumerate() {
        let now = i as Millis * 10;
        let first = tx.protect_audio(&peer.encrypt(OPUS));
        let middle = peer.encrypt(OPUS);
        let delayed = tx.protect_audio(&middle);
        let last = tx.protect_audio(&failed_opus(&mut peer));
        eng.handle_input(now, Input::RelayPacket(&first));
        eng.handle_input(now + 1, Input::RelayPacket(&last));
        assert_eq!(eng.media_stats().audio_frames_concealed, i as u32);
        if repair {
            let header = parse_rtp_header(&delayed).unwrap();
            let mut rebuilt = crate::voip::rtp::encode_rtp_header(&header);
            rebuilt.extend_from_slice(&middle);
            eng.on_recovered_audio(now + 2, &rebuilt);
        }
        eng.handle_input(now + 3, Input::RelayPacket(&delayed));
        let stats = eng.media_stats();
        assert_eq!(stats.foreign_frames_decoded, 2 * (i as u32 + 1));
        assert_eq!(stats.audio_frames_concealed, i as u32 + 1);
        assert_eq!(stats.audio_reorder_dropped, 0);
        let pcm = eng.media.as_ref().unwrap().pcm.as_ref().unwrap();
        assert_eq!(pcm.jitter.len(), (i + 1) * 2880);
        assert!(
            pcm.jitter
                .iter()
                .skip(i * 2880)
                .take(1920)
                .all(|&v| v == 1234)
        );
        assert!(pcm.jitter.iter().rev().take(960).all(|&v| v == 0));
    }
    assert_eq!(eng.media_stats().piggybacked_audio_received, 1);
}

#[test]
fn a_missing_predecessor_bounds_the_wait_for_opus_concealment() {
    let (mut eng, mut peer) = protected_opus_call();
    receive(&mut eng, 0, 1, u16::MAX - 1, &peer.encrypt(OPUS));
    receive(&mut eng, 0, 1, 0, &failed_opus(&mut peer));
    eng.handle_input(20, Input::Timeout);
    assert_eq!(eng.media_stats().audio_frames_concealed, 0);
    eng.handle_input(40, Input::Timeout);
    assert_eq!(eng.media_stats().audio_frames_concealed, 1);
    receive(&mut eng, 41, 1, u16::MAX, &peer.encrypt(OPUS));
    receive(&mut eng, 42, 1, 1, &peer.encrypt(OPUS));
    assert_eq!(eng.media_stats().foreign_frames_decoded, 2);
    assert_eq!(eng.media_stats().audio_reorder_dropped, 1);
    assert_eq!(eng.media_stats().audio_frames_concealed, 1);
}

#[test]
fn a_later_opus_frame_releases_only_losses_before_it() {
    let (mut eng, mut peer) = protected_opus_call();
    receive(&mut eng, 0, 1, 10, &peer.encrypt(OPUS));
    for seq in [12, 15] {
        receive(&mut eng, 1, 1, seq, &failed_opus(&mut peer));
    }
    receive(&mut eng, 2, 1, 13, &peer.encrypt(OPUS));
    assert_eq!(eng.media_stats().foreign_frames_decoded, 2);
    assert_eq!(eng.media_stats().audio_frames_concealed, 1);
    receive(&mut eng, 3, 1, 14, &peer.encrypt(OPUS));
    assert_eq!(eng.media_stats().foreign_frames_decoded, 3);
    assert_eq!(eng.media_stats().audio_frames_concealed, 2);
}

#[test]
fn a_burst_of_failed_opus_frames_cannot_force_out_earlier_speech() {
    let (mut eng, mut peer) = protected_opus_call();
    receive(&mut eng, 0, 1, 10, &peer.encrypt(OPUS));
    let delayed = peer.encrypt(OPUS);
    for seq in 12..=19 {
        receive(&mut eng, 1, 1, seq, &failed_opus(&mut peer));
    }
    assert_eq!(eng.media_stats().audio_frames_concealed, 0);
    receive(&mut eng, 2, 1, 11, &delayed);
    receive(&mut eng, 3, 1, 20, &peer.encrypt(OPUS));
    let stats = eng.media_stats();
    assert_eq!(stats.foreign_frames_decoded, 3);
    assert_eq!(stats.audio_frames_concealed, 8);
    assert_eq!(stats.audio_reorder_dropped, 0);
    assert_eq!(
        eng.jitter_len() + stats.playout_trimmed_samples as usize,
        11 * 960
    );
    let pcm = eng.media.as_ref().unwrap().pcm.as_ref().unwrap();
    assert!(pcm.jitter.iter().take(1920).all(|&s| s == 1234));
    assert!(pcm.jitter.iter().rev().take(960).all(|&s| s == 1234));
    for tick in 1..=6 {
        eng.handle_input(tick * PLAYOUT_MS, Input::Timeout);
        assert!(
            drain(&mut eng)
                .0
                .iter()
                .any(|o| matches!(o, Output::Playout(block) if block.iter().all(|&s| s == 1234)))
        );
    }
}

#[test]
fn a_deferred_opus_loss_does_not_cross_a_negotiated_switch() {
    let (mut eng, mut peer) = protected_opus_call();
    receive(&mut eng, 0, 1, 10, &peer.encrypt(OPUS));
    receive(&mut eng, 1, 1, 12, &failed_opus(&mut peer));
    eng.switch_audio_codec(AudioCodec::Mlow, CodecDecisionSource::Negotiated)
        .unwrap();
    let frames = mlow_tone_frames(2);
    receive(&mut eng, 2, 1, 11, &peer.encrypt(&frames[0]));
    receive(&mut eng, 3, 1, 13, &peer.encrypt(&frames[1]));
    assert_eq!(eng.media_stats().audio_frames_decoded, 6);
    assert_eq!(eng.media_stats().audio_frames_concealed, 0);
    assert_eq!(eng.media_stats().audio_reorder_dropped, 1);
}

#[test]
fn opus_correction_at_the_deadline_releases_the_remaining_speech() {
    let mut eng = opus_engine();
    for seq in 1..=3 {
        receive(&mut eng, 0, 1, seq, OPUS);
    }
    receive_at(&mut eng, 0, 5, 4 * SAMPLES, OPUS);
    receive(&mut eng, 30, 1, 7, OPUS);
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
    eng.handle_input(40, Input::Timeout);
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
    assert_eq!(eng.media_stats().foreign_frames_decoded, 1);
}

#[test]
fn a_packet_between_ticks_is_released_before_the_second_drain() {
    let frames = mlow_tone_frames(3);
    for (arrival, first_tick) in [(0, 20), (1, 20), (19, 20), (1, 39)] {
        let mut eng = allocated_engine();
        receive(&mut eng, 0, 1, 10, &frames[0]);
        let pcm = eng.media.as_mut().unwrap().pcm.as_mut().unwrap();
        pcm.jitter.truncate(PLAYOUT_DRAIN);
        pcm.jitter.make_contiguous().fill(0);
        pcm.playout = PlayoutState::Playing;
        receive(&mut eng, arrival, 1, 12, &frames[2]);
        eng.handle_input(first_tick, Input::Timeout);
        assert_eq!(eng.media_stats().audio_frames_decoded, 3);
        assert_eq!(eng.jitter_len(), 0);
        eng.handle_input(40, Input::Timeout);
        assert_eq!(
            eng.media_stats().audio_frames_decoded,
            6,
            "arrival {arrival}, first tick {first_tick}"
        );
        assert_eq!(eng.jitter_len(), 960 - PLAYOUT_DRAIN);
        assert!(eng.media.as_ref().unwrap().pcm.as_ref().unwrap().playout == PlayoutState::Playing);
    }
}

#[test]
fn buffered_pcm_keeps_the_repair_window_open_between_ticks() {
    let frames = mlow_tone_frames(3);
    for repair in [false, true] {
        let mut eng = allocated_engine();
        let source = peer_audio_ssrc();
        receive(&mut eng, 0, source, 10, &frames[0]);
        eng.media.as_mut().unwrap().pcm.as_mut().unwrap().playout = PlayoutState::Playing;
        receive(&mut eng, 19, source, 12, &frames[2]);
        eng.handle_input(20, Input::Timeout);
        eng.handle_input(40, Input::Timeout);
        assert_eq!(eng.media_stats().audio_frames_decoded, 3);
        assert_eq!(eng.jitter_len(), PLAYOUT_DRAIN);
        if repair {
            eng.on_recovered_audio(45, &plain_peer_audio(120, 11, &frames[1]));
        } else {
            receive(&mut eng, 45, source, 11, &frames[1]);
        }
        assert_eq!(eng.media_stats().audio_frames_decoded, 9);
        assert_eq!(eng.media_stats().audio_reorder_dropped, 0);
        assert_eq!(eng.jitter_len(), PLAYOUT_DRAIN + 2 * 960);
    }
}

#[test]
fn delayed_opus_losses_preserve_every_interval_in_the_replay_window() {
    for count in [4u16, 63] {
        let (mut eng, mut peer) = protected_opus_call();
        let start = u16::MAX - 2;
        receive(&mut eng, 0, 1, start, &peer.encrypt(OPUS));
        let delayed = peer.encrypt(OPUS);
        for offset in (2..=count + 1).rev() {
            receive(
                &mut eng,
                1,
                1,
                start.wrapping_add(offset),
                &failed_opus(&mut peer),
            );
        }
        assert_eq!(eng.media_stats().audio_frames_concealed, 0);
        receive(&mut eng, 2, 1, start.wrapping_add(1), &delayed);
        let stats = eng.media_stats();
        assert_eq!(stats.foreign_frames_decoded, 2);
        assert_eq!(stats.audio_frames_concealed, u32::from(count));
        assert_eq!(stats.audio_reorder_dropped, 0);
        assert_eq!(
            eng.jitter_len() + stats.playout_trimmed_samples as usize,
            (usize::from(count) + 2) * 960
        );
        let pcm = eng.media.as_ref().unwrap().pcm.as_ref().unwrap();
        assert!(pcm.jitter.iter().take(1920).all(|&s| s == 1234));
        assert!(pcm.jitter.iter().skip(1920).all(|&s| s == 0));
        receive(
            &mut eng,
            3,
            1,
            start.wrapping_add(count + 2),
            &peer.encrypt(OPUS),
        );
        assert_eq!(eng.media_stats().foreign_frames_decoded, 3);
        assert_eq!(eng.media_stats().audio_frames_concealed, u32::from(count));
    }
}

#[test]
fn one_early_release_can_cover_the_drain_and_preserve_the_next_gap() {
    let frames = mlow_tone_frames(5);
    let mut eng = allocated_engine();
    receive(&mut eng, 0, 1, 10, &frames[0]);
    let pcm = eng.media.as_mut().unwrap().pcm.as_mut().unwrap();
    pcm.jitter.truncate(PLAYOUT_DRAIN);
    pcm.playout = PlayoutState::Playing;
    receive(&mut eng, 18, 1, 14, &frames[4]);
    receive(&mut eng, 19, 1, 12, &frames[2]);
    eng.handle_input(20, Input::Timeout);
    eng.handle_input(40, Input::Timeout);
    assert_eq!(eng.media_stats().audio_frames_decoded, 6);
    assert_eq!(eng.jitter_len(), 960 - PLAYOUT_DRAIN);
    receive(&mut eng, 45, 1, 13, &frames[3]);
    assert_eq!(eng.media_stats().audio_frames_decoded, 12);
    assert_eq!(eng.media_stats().audio_reorder_dropped, 0);
}

#[test]
fn cadence_uses_padding_crossed_when_a_gap_expires() {
    for share_timestamp in [false, true] {
        let mut eng = opus_engine();
        let mut seq = u16::MAX - 2;
        let mut timestamp = u32::MAX - 2 * SAMPLES;
        receive_at(&mut eng, 0, seq, timestamp, OPUS);
        for i in 0..3 {
            let now = i * 60;
            assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
            seq = seq.wrapping_add(3);
            timestamp = timestamp.wrapping_add(if share_timestamp {
                SAMPLES
            } else {
                3 * SAMPLES
            });
            let pad = if share_timestamp {
                timestamp
            } else {
                timestamp.wrapping_sub(SAMPLES)
            };
            receive_at(&mut eng, now, seq.wrapping_sub(1), pad, &[]);
            receive_at(&mut eng, now, seq, timestamp, OPUS);
            eng.handle_input(now + 40, Input::Timeout);
        }
        assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
        assert_eq!(eng.media_stats().codec_switches, 1);
    }
}

fn carried_padding(sequence: u16, padding: &[u8]) -> Vec<u8> {
    let mut packet = plain_peer_audio(RTP_PAYLOAD_TYPE_MLOW_SEPARATE, sequence, padding);
    packet[0] |= 0x20;
    packet
}

#[test]
fn carried_padding_closes_only_its_slot_and_shares_replay_with_standalone_audio() {
    let frames = mlow_tone_frames(3);
    for kind in [RTP_PAYLOAD_TYPE_H264, 98] {
        let mut eng = allocated_video_engine(CallDirection::Incoming);
        for (i, late) in [false, true].into_iter().enumerate() {
            let seq = 10 + 3 * i as u16;
            let now = 2 + 5 * i as Millis;
            let speech = |n: u16| peer_audio_at_roc(seq + n, 0, &frames[usize::from(n)]);
            let padding = carried_padding(seq + 1, &[0, 0, 3]);
            let carrier = |outer| {
                peer_packet_carrying_audio(
                    kind,
                    peer_video_ssrc(),
                    outer,
                    &[0x65, 1, 2, 3],
                    &padding,
                )
            };
            eng.handle_input(now, Input::RelayPacket(&speech(0)));
            if late {
                eng.handle_input(now + 1, Input::RelayPacket(&speech(2)));
            }
            eng.handle_input(now + 2, Input::RelayPacket(&carrier(seq)));
            if !late {
                eng.handle_input(now + 3, Input::RelayPacket(&speech(2)));
            }
            assert_eq!(eng.media_stats().audio_frames_decoded, 6 * (i as u32 + 1));
            eng.handle_input(now + 4, Input::RelayPacket(&carrier(seq + 1)));
            eng.handle_input(now + 4, Input::RelayPacket(&speech(1)));
            let stats = eng.media_stats();
            assert_eq!(stats.piggybacked_audio_received, i as u32 + 1);
            assert_eq!(stats.rtp_received, 3 * (i as u32 + 1));
            assert_eq!(stats.audio_frames_decoded, 6 * (i as u32 + 1));
            assert_eq!(stats.audio_frames_concealed, 0);
            assert_eq!(stats.audio_reorder_dropped, 0);
        }
    }
}

#[test]
fn recovered_padding_can_share_a_speech_timestamp() {
    let frames = mlow_tone_frames(2);
    let mut eng = allocated_engine();
    eng.on_piggybacked_audio(0, &plain_peer_audio(120, 10, &frames[0]));
    eng.on_piggybacked_audio(1, &plain_peer_audio(120, 12, &frames[1]));
    assert_eq!(eng.media_stats().audio_frames_decoded, 3);
    let mut padding = carried_padding(11, &[1]);
    padding[4..8].copy_from_slice(&(10 * SAMPLES).to_be_bytes());
    eng.on_recovered_audio(2, &padding);
    assert_eq!(eng.media_stats().audio_frames_decoded, 6);
    assert_eq!(eng.media_stats().piggybacked_audio_received, 3);
    assert_eq!(eng.jitter_len(), 1920);
}

#[test]
fn invalid_carried_padding_never_claims_a_speech_slot() {
    let frames = mlow_tone_frames(2);
    let mut eng = allocated_engine();
    eng.on_piggybacked_audio(0, &plain_peer_audio(120, 10, &frames[0]));
    for malformed in [
        plain_peer_audio(120, 11, &[]),
        carried_padding(11, &[]),
        carried_padding(11, &[0]),
        carried_padding(11, &[0, 3]),
    ] {
        eng.on_piggybacked_audio(1, &malformed);
    }
    assert_eq!(eng.media_stats().rtp_received, 1);
    eng.on_piggybacked_audio(2, &plain_peer_audio(120, 11, &frames[1]));
    assert_eq!(eng.media_stats().audio_frames_decoded, 6);
    assert_eq!(eng.media_stats().piggybacked_audio_received, 2);
}

#[test]
fn repeated_padding_carriers_do_not_report_silent_speech() {
    let mut eng = allocated_video_engine(CallDirection::Incoming);
    let padding = carried_padding(11, &[1]);
    for seq in 1..=35u16 {
        let packet = peer_packet_carrying_audio(
            RTP_PAYLOAD_TYPE_H264,
            peer_video_ssrc(),
            seq,
            &[0x65, 1, 2, 3],
            &padding,
        );
        eng.handle_input(u64::from(seq) * 60, Input::RelayPacket(&packet));
    }
    assert_eq!(eng.health.poll(2100, &eng.media_stats), None);
    assert_eq!(eng.media_stats().audio_produced(), 0);
    assert_eq!(eng.media_stats().piggybacked_audio_received, 1);
}

#[test]
fn recovered_padding_cannot_discount_unrelated_media_arrivals() {
    let mut eng = allocated_video_engine(CallDirection::Incoming);
    eng.health.media_started(1);
    for seq in 1..=12 {
        eng.health.on_rtp(2000);
        eng.on_recovered_audio(2000, &carried_padding(seq, &[1]));
    }
    assert_eq!(eng.media_stats().piggybacked_audio_received, 12);
    assert!(matches!(
        eng.health.poll(2100, &eng.media_stats),
        Some(AudioHealthAlarm::Silent { .. })
    ));
}

#[test]
fn a_shared_padding_timestamp_keeps_the_previous_distinct_step() {
    for gap in [false, true] {
        let mut eng = opus_engine();
        let mut seq = u16::MAX - 2;
        let mut ts = u32::MAX - 100;
        receive_at(&mut eng, 0, seq, ts, OPUS);
        for cycle in 0..3 {
            assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
            let now = cycle * 60;
            ts = ts.wrapping_add(SAMPLES);
            seq = seq.wrapping_add(1);
            receive_at(&mut eng, now, seq, ts, &[]);
            if gap {
                seq = seq.wrapping_add(1);
            }
            ts = ts.wrapping_add(SAMPLES);
            for bytes in [&[][..], &[], OPUS] {
                seq = seq.wrapping_add(1);
                receive_at(&mut eng, now, seq, ts, bytes);
            }
            eng.handle_input(now + 40, Input::Timeout);
        }
        assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
    }
}

#[test]
fn a_held_packet_can_finish_priming_before_the_second_tick() {
    let frames = mlow_tone_frames(3);
    let mut eng = allocated_engine();
    receive(&mut eng, 0, 1, 10, &frames[0]);
    receive(&mut eng, 19, 1, 12, &frames[2]);
    eng.handle_input(20, Input::Timeout);
    assert_eq!(eng.jitter_len(), 960);
    eng.handle_input(40, Input::Timeout);
    assert_eq!(eng.jitter_len(), 1920 - PLAYOUT_DRAIN);
    assert!(eng.media.as_ref().unwrap().pcm.as_ref().unwrap().playout == PlayoutState::Playing);
}

#[test]
fn interleaved_opus_losses_yield_to_speech_across_partial_drains() {
    let (mut eng, mut peer) = protected_opus_call();
    for seq in 1..=8 {
        let packet = if seq % 2 == 1 {
            peer.encrypt(OPUS)
        } else {
            failed_opus(&mut peer)
        };
        receive(&mut eng, 1, 1, seq, &packet);
    }
    eng.handle_input(20, Input::Timeout);
    assert!(
        drain(&mut eng)
            .0
            .iter()
            .any(|o| matches!(o, Output::Playout(block) if block.iter().all(|&s| s == 1234)))
    );
    receive(&mut eng, 21, 1, 9, &peer.encrypt(OPUS));
    let pcm = eng.media.as_ref().unwrap().pcm.as_ref().unwrap();
    assert_eq!(
        pcm.jitter.iter().filter(|&&s| s == 1234).count(),
        5 * 960 - PLAYOUT_DRAIN
    );
    assert!(eng.jitter_len() <= PLAYOUT_CAP);
}

#[test]
fn correcting_the_codec_keeps_speech_queued_before_concealment() {
    let mut eng = opus_engine();
    let tone = mlow_tone_frames(1);
    receive(&mut eng, 0, 1, 10, &tone[0]);
    let speech = eng
        .media
        .as_ref()
        .unwrap()
        .pcm
        .as_ref()
        .unwrap()
        .jitter
        .clone();
    assert_eq!(speech.len(), 960);
    for seq in 11..=13 {
        receive(&mut eng, 1, 1, seq, OPUS);
    }
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
    assert_eq!(
        eng.media.as_ref().unwrap().pcm.as_ref().unwrap().jitter,
        speech
    );
}

#[test]
fn intermediate_padding_cannot_split_a_negotiated_speech_interval() {
    for shared in [false, true] {
        let mut eng = opus_engine();
        let mut seq = u16::MAX - 1;
        let mut timestamp = u32::MAX - 600;
        for i in 0..4 {
            assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
            receive_at(&mut eng, i * 60, seq, timestamp, OPUS);
            seq = seq.wrapping_add(1);
            timestamp = timestamp.wrapping_add(SAMPLES);
            receive_at(&mut eng, i * 60 + 30, seq, timestamp.wrapping_sub(480), &[]);
            seq = seq.wrapping_add(1);
            if shared {
                receive_at(&mut eng, i * 60 + 59, seq, timestamp, &[]);
                seq = seq.wrapping_add(1);
            }
        }
        assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
    }
}

#[test]
fn a_short_packet_that_cannot_finish_priming_keeps_its_repair_window() {
    let mut eng = allocated_engine();
    let short = &[0x48, 0xaa, 0xbb, 0xcc];
    receive(&mut eng, 0, 1, 10, short);
    receive(&mut eng, 19, 1, 12, short);
    eng.handle_input(20, Input::Timeout);
    eng.handle_input(40, Input::Timeout);
    assert_eq!(eng.jitter_len(), 320);
    receive(&mut eng, 45, 1, 11, short);
    assert_eq!(eng.media_stats().audio_reorder_dropped, 0);
    assert_eq!(eng.jitter_len(), 960);
}

#[test]
fn a_timed_out_prime_still_needs_a_full_playout_block() {
    let (mut eng, mut peer) = protected_opus_call();
    let short = &[0x40, 1, 2];
    eng = eng.with_foreign_audio_codec(Box::new(StubForeignCodec { samples: 160 }));
    receive(&mut eng, 0, 1, 10, &peer.encrypt(short));
    for tick in 1..=9 {
        eng.handle_input(tick * PLAYOUT_MS, Input::Timeout);
    }
    receive(&mut eng, 199, 1, 12, &failed_opus(&mut peer));
    eng.handle_input(200, Input::Timeout);
    assert_eq!(eng.jitter_len(), 160);
    eng.handle_input(220, Input::Timeout);
    assert_eq!(eng.media_stats().audio_frames_concealed, 1);
    assert!(eng.media.as_ref().unwrap().pcm.as_ref().unwrap().playout == PlayoutState::Playing);
}

#[test]
fn overflow_discards_the_oldest_replacements_before_later_ones() {
    let mut eng = opus_engine();
    let pcm = eng.media.as_mut().unwrap().pcm.as_mut().unwrap();
    pcm.jitter.extend([1; 960]);
    pcm.mark_concealed(0);
    pcm.jitter.extend([2; 960]);
    pcm.jitter.extend([3; 960]);
    pcm.mark_concealed(1920);
    pcm.discard_samples(320);
    assert_eq!(pcm.jitter[640], 2);
    assert_eq!(pcm.concealment, [0..640, 1600..2560]);
    pcm.discard_samples(960);
    assert_eq!(pcm.jitter[0], 2);
    assert_eq!(pcm.jitter[960], 3);
}

#[test]
fn priming_counts_the_contiguous_speech_after_held_padding() {
    let mut eng = allocated_engine();
    let short = &[0x48, 0xaa, 0xbb, 0xcc];
    for seq in 1..=4 {
        receive(&mut eng, 0, 1, seq, short);
    }
    receive(&mut eng, 19, 1, 6, short);
    eng.handle_input(20, Input::Timeout);
    receive(&mut eng, 21, 1, 7, &[]);
    receive(&mut eng, 22, 1, 8, short);
    eng.handle_input(40, Input::Timeout);
    assert_eq!(eng.jitter_len(), 1920 - PLAYOUT_DRAIN);
    assert!(eng.media.as_ref().unwrap().pcm.as_ref().unwrap().playout == PlayoutState::Playing);
}

#[test]
fn consecutive_replacements_keep_the_most_recent_samples() {
    let mut eng = opus_engine();
    let pcm = eng.media.as_mut().unwrap().pcm.as_mut().unwrap();
    pcm.jitter.extend([1; 320]);
    pcm.jitter.extend([2; 320]);
    pcm.mark_concealed(320);
    pcm.jitter.extend([3; 320]);
    pcm.mark_concealed(640);
    pcm.discard_samples(320);
    assert_eq!(pcm.jitter[0], 1);
    assert_eq!(pcm.jitter[320], 3);
    assert_eq!(pcm.concealment.len(), 1);
    assert_eq!(pcm.concealment[0], 320..640);
}

#[test]
fn malformed_packets_count_their_replacement_during_priming() {
    for (pt, payload) in [
        (RTP_PAYLOAD_TYPE_MLOW_RED, &[0x80][..]),
        (120, &[0x82, 0x02, 10]),
    ] {
        let mut eng = allocated_engine();
        let first = mlow_tone_frames(1);
        receive(&mut eng, 0, 1, 10, &first[0]);
        let header = crate::voip::rtp::RtpHeader {
            ssrc: 1,
            sequence_number: 12,
            timestamp: 12 * SAMPLES,
            marker: false,
            payload_type: pt,
            extension_word: None,
            video_extension: None,
        };
        eng.on_audio_rtp(19, header, payload.to_vec());
        receive(&mut eng, 19, 1, 13, &[0x48, 0xaa, 0xbb, 0xcc]);
        eng.handle_input(20, Input::Timeout);
        assert_eq!(eng.jitter_len(), 960);
        eng.handle_input(40, Input::Timeout);
        assert_eq!(eng.jitter_len(), 960 + 960 + 320 - PLAYOUT_DRAIN);
        assert!(eng.media.as_ref().unwrap().pcm.as_ref().unwrap().playout == PlayoutState::Playing);
    }
}
