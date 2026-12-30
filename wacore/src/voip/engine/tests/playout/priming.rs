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
        assert!(!eng.media.as_ref().unwrap().pcm.as_ref().unwrap().priming);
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
    assert!(eng.media.as_ref().unwrap().pcm.as_ref().unwrap().priming);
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
fn native_celt_correction_does_not_count_already_buffered_concealment() {
    for enough in [false, true] {
        let mut eng = opus_engine();
        let ambiguous = &[0x9b, 3, 1, 2, 3];
        let native = &[0xdb, 3, 1, 2, 3];
        for seq in 1..=3 {
            receive(&mut eng, 0, 1, seq, ambiguous);
        }
        for tick in 1..=10 {
            eng.handle_input(tick * PLAYOUT_MS, Input::Timeout);
        }
        // Another malformed frame with the same timestamp adds no agreement.
        let mut send = |now, seq, ts, payload: &[u8]| {
            let header = crate::voip::rtp::RtpHeader {
                ssrc: 1,
                sequence_number: seq,
                timestamp: ts,
                marker: false,
                payload_type: 120,
                extension_word: None,
                video_extension: None,
            };
            eng.on_audio_rtp(now, header, payload.to_vec());
        };
        send(201, 4, 3 * SAMPLES, ambiguous);
        send(219, 6, 4 * SAMPLES, native);
        if enough {
            send(219, 7, 5 * SAMPLES, native);
        }
        eng.handle_input(220, Input::Timeout);
        eng.handle_input(240, Input::Timeout);
        if enough {
            assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
            assert_eq!(eng.jitter_len(), 2 * 960 - PLAYOUT_DRAIN);
        } else {
            assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Mlow));
            assert_eq!(eng.jitter_len(), 960);
            eng.handle_input(260, Input::Timeout);
            assert_eq!(eng.active_audio_codec(), Some(AudioCodec::Opus));
            assert_eq!(eng.jitter_len(), 960);
        }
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
    assert!(eng.media.as_ref().unwrap().pcm.as_ref().unwrap().priming);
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
    assert!(!eng.media.as_ref().unwrap().pcm.as_ref().unwrap().priming);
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
