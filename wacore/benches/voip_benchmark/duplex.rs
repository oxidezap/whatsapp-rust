use super::*;

// A bounded steady-state slice of each concurrent call. No sockets or sleeps.
const WARM: usize = 36;
const FRAMES: usize = 5;
struct Pair {
    a: CallEngine,
    b: CallEngine,
    relay: LosslessRelay,
}

impl Pair {
    fn new() -> Self {
        Self {
            a: started_engine_from(config_for(
                SELF_LID,
                PEER_LID,
                SSRC,
                CallDirection::Outgoing,
            )),
            b: started_engine_from(config_for(
                PEER_LID,
                SELF_LID,
                SSRC_B,
                CallDirection::Incoming,
            )),
            relay: LosslessRelay::default(),
        }
    }

    fn tick(&mut self, now: u64, mic: Option<&[Vec<i16>; 2]>) {
        if let Some(pcm) = mic {
            self.a.handle_input(now, Input::MicFrame(&pcm[0]));
            self.b.handle_input(now, Input::MicFrame(&pcm[1]));
        }
        self.a.handle_input(now, Input::Timeout);
        self.b.handle_input(now, Input::Timeout);
        pump(&mut self.a, Origin::A, &mut self.relay);
        pump(&mut self.b, Origin::B, &mut self.relay);
        let (a, b) = self.relay.deliver();
        for packet in a {
            self.a.handle_input(now, Input::RelayPacket(&packet));
        }
        for packet in b {
            self.b.handle_input(now, Input::RelayPacket(&packet));
        }
        pump(&mut self.a, Origin::A, &mut self.relay);
        pump(&mut self.b, Origin::B, &mut self.relay);
    }

    fn decoded(&self) -> [u32; 2] {
        [
            self.a.media_stats().audio_frames_decoded,
            self.b.media_stats().audio_frames_decoded,
        ]
    }
}

fn feed(pairs: &mut [Pair], input: &[[Vec<i16>; 2]], start: usize) {
    for (n, frame) in input.iter().enumerate() {
        for tick in 0..3 {
            for pair in pairs.iter_mut() {
                pair.tick(
                    ((start + n) * 60 + tick * 20) as u64,
                    (tick == 0).then_some(frame),
                );
            }
        }
    }
}

#[divan::bench(args=[1,5,10],sample_size=1,sample_count=3)]
fn duplex_audio(b: Bencher, calls: usize) {
    let audio: Vec<_> = (0..WARM + FRAMES)
        .map(|n| {
            std::array::from_fn(|side| {
                (0..SAMPLES)
                    .map(|i| {
                        let t = (i + n * SAMPLES) as f32;
                        (6000. * (t * (0.09 + side as f32 * 0.04)).sin() + 2000. * (t * 0.33).cos())
                            as i16
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    b.counter(divan::counter::ItemsCount::new(calls * FRAMES * 2))
        .with_inputs(|| {
            let mut pairs = (0..calls).map(|_| Pair::new()).collect::<Vec<_>>();
            feed(&mut pairs, &audio[..WARM], 0);
            let before = pairs.iter().map(Pair::decoded).collect::<Vec<_>>();
            (pairs, before)
        })
        .bench_local_refs(|(pairs, before)| {
            feed(pairs, black_box(&audio[WARM..]), WARM);
            for (pair, old) in pairs.iter().zip(before.iter()) {
                let decoded = pair.decoded();
                assert!(
                    decoded[0] > old[0] && decoded[1] > old[1],
                    "both peers must decode"
                );
            }
        });
}
