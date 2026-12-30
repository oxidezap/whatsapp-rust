use super::*;

#[test]
fn invalid_multiframe_resets_the_prime_target_after_a_long_packet() {
    let frames = mlow_tone_frames(2);
    let mut long = vec![0x82 | (frames[0][0] & 0x39), 2, frames[0].len() as u8];
    long.extend_from_slice(&frames[0]);
    long.extend_from_slice(&frames[1]);

    for invalid in [&[0x82, 2, 10][..], &[0x82, 2, 1, 0x98, 0x98]] {
        let mut eng = allocated_engine();
        receive(&mut eng, 0, 1, 10, &long);
        assert_eq!(eng.media_stats().audio_frames_decoded, 6);
        assert_eq!(eng.jitter_len(), 1920);
        receive(&mut eng, 1, 1, 11, invalid);
        assert_eq!(eng.jitter_len(), 2880);
        let pcm = eng.media.as_ref().unwrap().pcm.as_ref().unwrap();
        assert_eq!(pcm.decoder.last_packet_samps(), 960);
        assert_eq!(pcm.packet_samps, 960);
        eng.handle_input(20, Input::Timeout);
        assert_eq!(eng.jitter_len(), 2880 - PLAYOUT_DRAIN);
        assert!(eng.media.as_ref().unwrap().pcm.as_ref().unwrap().playout == PlayoutState::Playing);
    }
}

#[test]
fn an_opus_verdict_cannot_prime_with_the_concealment_it_will_discard() {
    let mut eng = opus_engine();
    let ambiguous = &[0x9b, 3, 1, 2, 3];
    let celt = &[0xdb, 3, 1, 2, 3];
    for seq in 1..=3 {
        receive(&mut eng, 0, peer_audio_ssrc(), seq, ambiguous);
    }
    assert_eq!(eng.media_stats().audio_frames_concealed, 3);
    for tick in 1..=10 {
        eng.handle_input(tick * PLAYOUT_MS, Input::Timeout);
    }
    assert!(eng.media.as_ref().unwrap().pcm.as_ref().unwrap().playout != PlayoutState::Playing);
    assert_eq!(eng.jitter_len(), 0);
    for (seq, bytes) in [(5u16, ambiguous), (6, celt)] {
        let mut packet = plain_peer_audio(120, seq, bytes);
        packet[4..8].copy_from_slice(&((u32::from(seq) - 1) * SAMPLES).to_be_bytes());
        eng.on_piggybacked_audio(219, &packet);
    }
    for now in [220, 240] {
        eng.handle_input(now, Input::Timeout);
    }
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
    assert_eq!(eng.jitter_len(), 0);
    let speech = mlow_tone_frames(1);
    eng.on_recovered_audio(245, &plain_peer_audio(120, 4, &speech[0]));
    assert_eq!(eng.media_stats().audio_frames_decoded, 3);
    assert_eq!(eng.media_stats().audio_reorder_dropped, 0);
}

#[test]
fn native_celt_correction_uses_only_samples_guaranteed_to_survive() {
    for following in 0..=2u16 {
        let mut eng = reprime_with_two_agreements();
        // Another malformed frame with the same timestamp adds no agreement.
        for index in 0..=following + 1 {
            let (now, seq, payload) = if index == 0 {
                (201, 4, AMBIGUOUS)
            } else {
                (219, 5 + index, CELT)
            };
            let mut packet = plain_peer_audio(120, seq, payload);
            packet[4..8].copy_from_slice(&((3 + u32::from(index)) * SAMPLES).to_be_bytes());
            eng.on_piggybacked_audio(now, &packet);
        }
        eng.handle_input(220, Input::Timeout);
        eng.handle_input(240, Input::Timeout);
        if following < 2 {
            assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
            assert_eq!(eng.jitter_len(), 960);
            eng.handle_input(260, Input::Timeout);
        }
        assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
        let decoded = usize::from(1 + following) * 960;
        let played = if following == 0 { 0 } else { PLAYOUT_DRAIN };
        assert_eq!(eng.jitter_len(), decoded - played);
        assert_eq!(
            eng.media_stats().foreign_frames_decoded,
            u32::from(1 + following)
        );
    }
}

#[test]
fn successfully_decoded_mlow_does_not_break_the_pending_opus_streak() {
    let mut eng = opus_engine();
    let ambiguous = &[0x9b, 3, 1, 2, 3];
    for seq in 1..=3 {
        receive(&mut eng, 0, 1, seq, ambiguous);
    }
    for tick in 1..=10 {
        eng.handle_input(tick * PLAYOUT_MS, Input::Timeout);
    }
    let tone = mlow_tone_frames(1);
    receive(&mut eng, 219, 1, 5, &tone[0]);
    receive(&mut eng, 219, 1, 6, ambiguous);
    eng.handle_input(220, Input::Timeout);
    eng.handle_input(240, Input::Timeout);
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
    assert_eq!(eng.jitter_len(), 0);
    eng.handle_input(260, Input::Timeout);
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
    assert_eq!(eng.jitter_len(), 960);
}

fn reprime_with_two_agreements() -> CallEngine {
    let mut eng = opus_engine();
    for seq in 1..=3 {
        receive(&mut eng, 0, peer_audio_ssrc(), seq, AMBIGUOUS);
    }
    for tick in 1..=10 {
        eng.handle_input(tick * PLAYOUT_MS, Input::Timeout);
    }
    assert_eq!(eng.jitter_len(), 0);
    assert!(eng.media.as_ref().unwrap().pcm.as_ref().unwrap().playout != PlayoutState::Playing);
    eng
}

const AMBIGUOUS: &[u8] = &[0x9b, 3, 1, 2, 3];
const CELT: &[u8] = &[0xdb, 3, 1, 2, 3];

fn start_at_second_tick(eng: &mut CallEngine, expected: AudioCodec) {
    eng.handle_input(220, Input::Timeout);
    assert_eq!(eng.jitter_len(), 0);
    eng.handle_input(240, Input::Timeout);
    assert_eq!(eng.active_audio_codec(), Some(expected));
    assert_eq!(eng.jitter_len(), 2 * 960 - PLAYOUT_DRAIN);
    assert!(eng.media.as_ref().unwrap().pcm.as_ref().unwrap().playout == PlayoutState::Playing);
}

#[test]
fn priming_keeps_held_mlow_speech_when_the_next_packet_corrects_the_codec() {
    let mut eng = reprime_with_two_agreements();
    let tone = mlow_tone_frames(1);
    receive(&mut eng, 219, peer_audio_ssrc(), 5, &tone[0]);
    receive(&mut eng, 219, peer_audio_ssrc(), 6, AMBIGUOUS);
    receive(&mut eng, 219, peer_audio_ssrc(), 7, CELT);
    start_at_second_tick(&mut eng, AudioCodec::Opus);
    assert_eq!(eng.media_stats().audio_frames_decoded, 3);
    assert_eq!(eng.media_stats().foreign_frames_decoded, 1);
}

#[test]
fn native_celt_with_a_disagreeing_interval_resets_the_streak_before_priming() {
    let mut eng = reprime_with_two_agreements();
    receive(&mut eng, 219, peer_audio_ssrc(), 5, CELT);
    receive(&mut eng, 219, peer_audio_ssrc(), 6, AMBIGUOUS);
    start_at_second_tick(&mut eng, AudioCodec::Mlow);
    assert_eq!(eng.media_stats().codec_switches, 0);
}

#[test]
fn priming_follows_an_opus_switch_across_another_gap() {
    let mut eng = reprime_with_two_agreements();
    for (seq, bytes) in [(5u16, AMBIGUOUS), (6, CELT)] {
        let mut packet = plain_peer_audio(120, seq, bytes);
        packet[4..8].copy_from_slice(&((u32::from(seq) - 1) * SAMPLES).to_be_bytes());
        eng.on_piggybacked_audio(219, &packet);
    }
    eng.handle_input(220, Input::Timeout);
    receive(&mut eng, 222, peer_audio_ssrc(), 8, CELT);
    eng.handle_input(240, Input::Timeout);
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
    assert_eq!(eng.media_stats().foreign_frames_decoded, 2);
    assert_eq!(eng.jitter_len(), 2 * 960 - PLAYOUT_DRAIN);
}

fn hold_opus_decision(eng: &mut CallEngine, tick: Millis, next: Option<u16>) -> Millis {
    for seq in 1..=3 {
        receive(eng, 0, peer_audio_ssrc(), seq, AMBIGUOUS);
    }
    for elapsed in 1..tick {
        eng.handle_input(elapsed * PLAYOUT_MS, Input::Timeout);
    }
    let now = tick * PLAYOUT_MS;
    let mut deciding = plain_peer_audio(120, 5, CELT);
    deciding[4..8].copy_from_slice(&(4 * SAMPLES).to_be_bytes());
    eng.on_piggybacked_audio(now - 1, &deciding);
    eng.handle_input(now, Input::Timeout);
    if let Some(seq) = next {
        receive(eng, now + 2, peer_audio_ssrc(), seq, CELT);
    }
    let _ = drain(eng);
    eng.handle_input(now + PLAYOUT_MS, Input::Timeout);
    now + PLAYOUT_MS
}

fn rejecting_engine(count: usize) -> CallEngine {
    use crate::voip::audio::ForeignCodecError;

    struct RejectFirst(usize);
    impl ForeignAudioCodec for RejectFirst {
        fn decode(&mut self, packet: &[u8], out: &mut Vec<i16>) -> Result<(), ForeignCodecError> {
            if self.0 > 0 {
                self.0 -= 1;
                assert_eq!(packet, CELT);
                return Err(ForeignCodecError::InvalidPayload);
            }
            out.extend([1234; 960]);
            Ok(())
        }

        fn conceal(&mut self, samples: usize, out: &mut Vec<i16>) {
            out.resize(out.len() + samples, 0);
        }

        fn encode(&mut self, _: &[i16], _: &mut Vec<u8>) -> Result<(), ForeignCodecError> {
            unreachable!()
        }
    }

    allocated_engine().with_foreign_audio_codec(Box::new(RejectFirst(count)))
}

#[test]
fn a_codec_correction_keeps_playing_when_another_packet_covers_the_tick() {
    for next in [6, 7] {
        for (mut eng, decoded) in [(opus_engine(), 2), (rejecting_engine(1), 1)] {
            assert_eq!(hold_opus_decision(&mut eng, 9, Some(next)), 200);
            assert!(
                drain(&mut eng).0.iter().any(
                    |o| matches!(o, Output::Playout(block) if block == &[1234; PLAYOUT_DRAIN])
                )
            );
            assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
            assert_eq!(eng.jitter_len(), decoded * 960 - PLAYOUT_DRAIN);
            assert_eq!(eng.media_stats().foreign_frames_decoded, decoded as u32);
        }
    }
}

#[test]
fn a_rejected_opus_decision_cannot_consume_an_earlier_repair() {
    for (next, tick) in [(None, 9), (Some(7), 11), (Some(6), 11)] {
        let mut eng = rejecting_engine(1);
        let now = hold_opus_decision(&mut eng, tick, next);
        assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
        assert_eq!(eng.media_stats().audio_frames_concealed, 3);
        assert_eq!(eng.jitter_len(), 0);
        let speech = mlow_tone_frames(1);
        eng.on_recovered_audio(now + 5, &plain_peer_audio(120, 4, &speech[0]));
        assert_eq!(eng.media_stats().audio_frames_decoded, 3);
        assert_eq!(eng.media_stats().audio_frames_concealed, 4);
        assert_eq!(eng.media_stats().audio_reorder_dropped, 0);
        if next.is_none() {
            receive(&mut eng, now + 6, peer_audio_ssrc(), 6, CELT);
        }
        eng.handle_input(now + PLAYOUT_MS, Input::Timeout);
        assert!(eng.media.as_ref().unwrap().pcm.as_ref().unwrap().playout == PlayoutState::Playing);
    }
}

#[test]
fn foreign_rejections_cannot_rewind_an_already_played_slot() {
    let speech = mlow_tone_frames(1);
    let repair = plain_peer_audio(120, 4, &speech[0]);
    let mut running = rejecting_engine(2);
    assert_eq!(hold_opus_decision(&mut running, 9, Some(7)), 200);
    assert_eq!(running.media_stats().foreign_frames_decoded, 0);
    assert_eq!(running.media_stats().audio_frames_concealed, 5);
    assert_eq!(running.jitter_len(), 960 - PLAYOUT_DRAIN);
    running.on_recovered_audio(205, &repair);
    assert_eq!(running.jitter_len(), 960 - PLAYOUT_DRAIN);
    assert_eq!(running.media_stats().audio_frames_decoded, 0);

    let mut buffering = rejecting_engine(2);
    assert_eq!(hold_opus_decision(&mut buffering, 11, Some(7)), 240);
    buffering.on_recovered_audio(245, &repair);
    assert_eq!(buffering.media_stats().audio_frames_decoded, 3);
    assert_eq!(buffering.media_stats().audio_reorder_dropped, 0);
}

#[test]
fn short_opus_after_correction_joins_the_next_packet_without_a_gap() {
    let mut eng =
        allocated_engine().with_foreign_audio_codec(Box::new(StubForeignCodec { samples: 160 }));
    for seq in 1..=3 {
        receive(&mut eng, 0, 1, seq, AMBIGUOUS);
    }
    eng.handle_input(20, Input::Timeout);
    receive(&mut eng, 21, 1, 4, AMBIGUOUS);
    assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
    assert_eq!(eng.jitter_len(), 0);
    let _ = drain(&mut eng);
    for i in 0..2u16 {
        let now = 40 + Millis::from(i) * 40;
        receive(&mut eng, now - 1, 1, 5 + i * 2, &[0x40, 1, 2]);
        eng.handle_input(now, Input::Timeout);
        assert_eq!(eng.jitter_len(), 160);
        assert!(
            drain(&mut eng)
                .0
                .iter()
                .any(|o| matches!(o, Output::Playout(b) if b == &[0; PLAYOUT_DRAIN]))
        );
        receive(&mut eng, now + 9, 1, 6 + i * 2, &[0x40, 1, 2]);
        eng.handle_input(now + PLAYOUT_MS, Input::Timeout);
        assert!(
            drain(&mut eng)
                .0
                .iter()
                .any(|o| matches!(o, Output::Playout(b) if b == &[1234; PLAYOUT_DRAIN]))
        );
        assert_eq!(eng.jitter_len(), 0);
    }
    receive(&mut eng, 119, 1, 9, &[0x40, 1, 2]);
    eng.handle_input(120, Input::Timeout);
    assert_eq!(eng.jitter_len(), 160);
    eng.handle_input(140, Input::Timeout);
    assert_eq!(eng.jitter_len(), 0);
    assert!(drain(&mut eng).0.iter().any(
        |o| matches!(o, Output::Playout(b) if b[..160] == [1234; 160] && b[160..] == [0; 160])
    ));
}
