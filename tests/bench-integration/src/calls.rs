//! Full-duplex PCM through the public voice facade. All endpoints are channels.
use super::Fleet;
use anyhow::{Context, Result, ensure};
use std::{sync::Arc, time::Duration};
use tokio::time::{Instant, sleep_until, timeout};
use whatsapp_rust::{
    voip::CallHandle,
    wacore::types::{call::CallAction, events::Event},
};

const WARM: usize = 36;
const PERIOD: Duration = Duration::from_millis(60);
const SAMPLES: usize = 960;
const HOP: usize = 80;

struct End {
    handle: CallHandle,
    mic: async_channel::Sender<Vec<i16>>,
    rx: async_channel::Receiver<Vec<i16>>,
}

fn frame(side: usize, n: usize) -> Vec<i16> {
    let tag = (37 * n.saturating_sub(WARM) + 13) % 100;
    let (low, high) = if n < WARM {
        (650., 1550.)
    } else {
        (
            400. + 100. * (tag % 10) as f32,
            1700. + 100. * (tag / 10) as f32,
        )
    };
    (0..SAMPLES)
        .map(|i| {
            let t = i as f32 * std::f32::consts::TAU / 16000.;
            let tone = |hz: f32| (t * hz).sin();
            let fade = (i.min(SAMPLES - 1 - i).min(32) as f32) / 32.;
            (fade
                * (3800. * (tone(low) + tone(high))
                    + 2350. * tone(2850. + 300. * side as f32)
                    + 3000. * tone(193. + (n % 17) as f32))) as i16
        })
        .collect()
}

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
enum Marker {
    Warm,
    Frame(usize),
}

/// Match the two frame markers independently of playout block alignment.
/// The third tone identifies the far end and rejects local echo.
fn identify(pcm: &[i16], side: usize) -> Option<Marker> {
    static WINDOW: std::sync::LazyLock<[f64; 640]> = std::sync::LazyLock::new(|| {
        std::array::from_fn(|i| 1. - (std::f64::consts::TAU * i as f64 / 639.).cos())
    });
    let signal: [f64; 640] = std::array::from_fn(|i| f64::from(pcm[i]) * WINDOW[i]);
    let power = |hz: f64| {
        let coefficient = 2. * (std::f64::consts::TAU * hz / 16000.).cos();
        let (mut x, mut y) = (0., 0.);
        for sample in &signal {
            let next = sample + coefficient * x - y;
            y = x;
            x = next;
        }
        (x * x + y * y - coefficient * x * y).max(0.).sqrt() * 2. / pcm.len() as f64
    };
    let digit = |base: f64| {
        let mut bins = std::array::from_fn::<_, 10, _>(|i| (power(base + 100. * i as f64), i));
        bins.sort_by(|a, b| b.0.total_cmp(&a.0));
        (bins[0].0 > 600. && bins[0].0 > 1.35 * bins[1].0).then_some(bins[0].1)
    };
    let direction = power(2850. + 300. * side as f64);
    if direction < 200. || direction < 2. * power(3150. - 300. * side as f64) {
        return None;
    }
    if power(650.) > 700. && power(1550.) > 700. {
        return Some(Marker::Warm);
    }
    Some(Marker::Frame(
        ((digit(400.)? + 10 * digit(1700.)? + 87) * 73) % 100,
    ))
}

pub struct AudioReport {
    pub setup: Duration,
    pub first_audio: Duration,
    pub peak_kib: Option<u64>,
    pub cpu_ms_per_call_second: Option<f64>,
    pub verified: usize,
    pub offered: usize,
    pub p50: Duration,
    pub p99: Duration,
}

#[derive(Default)]
struct Recording {
    pcm: Vec<i16>,
    ends: Vec<(usize, Instant)>,
}
impl Recording {
    async fn capture(end: &End, deadline: Instant) -> Self {
        let mut recording = Self::default();
        while let Ok(Ok(pcm)) = tokio::time::timeout_at(deadline, end.rx.recv()).await {
            let at = Instant::now();
            recording.pcm.extend(pcm);
            recording.ends.push((recording.pcm.len(), at));
        }
        recording
    }
    fn delays(&self, side: usize, tx: &[Instant]) -> Result<(Instant, Vec<Duration>)> {
        let mut out = Vec::new();
        let mut first = None;
        let mut previous = None;
        let mut streak = 0;
        let mut last = None;
        // Three overlapping 40 ms windows must agree. The markers repeat
        // every six seconds, so a two-second deadline identifies one send.
        for (i, pcm) in self.pcm.windows(640).step_by(HOP).enumerate() {
            let marker = identify(pcm, side);
            streak = if previous == marker { streak + 1 } else { 1 };
            previous = marker;
            if streak < 3 {
                continue;
            }
            let Some(marker) = marker else {
                continue;
            };
            let at = self.ends[self.ends.partition_point(|(n, _)| *n < (i - 2) * HOP + 640)].1;
            let Marker::Frame(id) = marker else {
                first.get_or_insert(at);
                continue;
            };
            let frame = (id..tx.len())
                .step_by(100)
                .find(|&k| at >= tx[k] && at - tx[k] < Duration::from_secs(2))
                .with_context(|| format!("confirmed audio marker {id} outside its send window"))?;
            if let Some((n, start)) = last {
                // Overlapping windows may see the marker again within one frame.
                if frame == n && (i - start) * HOP < SAMPLES {
                    continue;
                }
                ensure!(frame > n, "repeated or reordered audio frame {frame}");
            }
            out.push(at - tx[frame]);
            last = Some((frame, i));
        }
        ensure!(
            out.len() * 100 >= tx.len() * 95,
            "only {}/{} frames from peer",
            out.len(),
            tx.len()
        );
        Ok((first.context("missing warmup audio")?, out))
    }
}

impl Fleet {
    async fn prime_voice(&self) -> Result<()> {
        for a in 0..self.clients.len() {
            let b = a ^ 1;
            let id = self.clients[a]
                .send_message(self.addresses[b].clone(), e2e_tests::text_msg("hello"))
                .await?
                .message_id;
            loop {
                let (who, _, event) = self.inbox.recv().await?;
                if who == b && event.messages().any(|m| m.info.id == id) {
                    break;
                }
            }
        }
        Ok(())
    }

    async fn dial(&self) -> Result<Vec<End>> {
        let mut jobs = tokio::task::JoinSet::new();
        for a in (0..self.clients.len()).step_by(2) {
            let caller = Arc::clone(&self.clients[a]);
            let peer = self.addresses[a + 1].clone();
            jobs.spawn(async move {
                let (mic, source) = async_channel::bounded(4);
                let (sink, rx) = async_channel::bounded(2048);
                let handle = caller
                    .voip()
                    .call(&peer)
                    .audio(source, sink)
                    .start()
                    .await?;
                Ok::<_, anyhow::Error>((a, End { handle, mic, rx }))
            });
        }
        let mut ends = Vec::new();
        let mut answered = std::collections::HashSet::new();
        while answered.len() < self.clients.len() / 2 {
            let (b, _, event) = self.inbox.recv().await?;
            if let Event::IncomingCall(call) = &*event
                && matches!(&call.action, CallAction::Offer { .. })
            {
                ensure!(b % 2 == 1 && answered.insert(b), "unexpected call offer");
                let receiver = self.clients[b].clone();
                jobs.spawn(async move {
                    let Event::IncomingCall(call) = &*event else {
                        unreachable!()
                    };
                    let (mic, source) = async_channel::bounded(4);
                    let (sink, rx) = async_channel::bounded(2048);
                    let handle = receiver
                        .voip()
                        .accept(call)
                        .audio(source, sink)
                        .start()
                        .await?;
                    Ok::<_, anyhow::Error>((b, End { handle, mic, rx }))
                });
            }
        }
        while let Some(result) = jobs.join_next().await {
            ends.push(result??);
        }
        ends.sort_unstable_by_key(|(i, _)| *i);
        futures::future::try_join_all(ends.iter().map(|(_, end)| async {
            let mut events = end.handle.take_events().context("missing call events")?;
            while !end.handle.media_connected() {
                tokio::select! {
                    event = events.recv() => { event.context("call events closed before media")?; }
                    _ = end.handle.wait_ended() => anyhow::bail!("call ended before media"),
                }
            }
            Ok::<_, anyhow::Error>(())
        }))
        .await?;
        ensure!(
            ends.iter().all(|(_, end)| end.handle.media_connected()),
            "media disconnected during setup"
        );
        Ok(ends.into_iter().map(|(_, e)| e).collect())
    }

    pub async fn voice(&self, seconds: usize) -> Result<AudioReport> {
        ensure!(matches!(seconds, 6 | 30) && matches!(self.clients.len(), 2 | 10 | 20));
        let input: Vec<_> = (0..WARM + seconds * 1000 / 60)
            .map(|n| [frame(0, n), frame(1, n)])
            .collect();
        timeout(Duration::from_secs(60), self.prime_voice())
            .await
            .context("voice warmup")??;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let sampler = crate::usage::Sampler::prepare().await?;
        sampler.start_memory()?;
        let dial = Instant::now();
        let ends = timeout(Duration::from_secs(45), self.dial())
            .await
            .context("call setup")??;
        let setup = dial.elapsed();
        let start = Instant::now();
        let stop = start + PERIOD * input.len() as u32;
        let capture = futures::future::join_all(
            ends.iter()
                .map(|end| Recording::capture(end, stop + Duration::from_millis(1200))),
        );
        let feed = async {
            let mut tx = Vec::with_capacity(input.len());
            let mut before = None;
            for (n, frames) in input.iter().enumerate() {
                sleep_until(start + PERIOD * n as u32).await;
                if n == WARM {
                    before = Some(sampler.stamp());
                }
                if n >= WARM {
                    tx.push(Instant::now());
                }
                for (i, end) in ends.iter().enumerate() {
                    end.mic
                        .try_send(frames[i % 2].clone())
                        .context("late microphone")?;
                }
            }
            sleep_until(start + PERIOD * input.len() as u32).await;
            Ok::<_, anyhow::Error>((
                tx,
                sampler
                    .finish(before.context("missing audio window")?)
                    .await?,
            ))
        };
        let ((tx, usage), recordings) = tokio::try_join!(feed, async { Ok(capture.await) })?;
        for pair in ends.as_chunks::<2>().0 {
            pair[0].handle.terminate().await;
            pair[1].handle.hangup_local().await;
        }
        tokio::task::spawn_blocking(move || {
            let peak_kib = usage.peak_kib;
            let cpu_ms_per_call_second = usage
                .cpu
                .map(|cpu| cpu.as_secs_f64() * 1000. / (seconds * recordings.len() / 2) as f64);
            let mut firsts = Vec::new();
            let mut delays = Vec::new();
            for (i, r) in recordings.iter().enumerate() {
                let (first, samples) = r
                    .delays(1 - i % 2, &tx)
                    .with_context(|| format!("peer {}", i ^ 1))?;
                firsts.push(first.duration_since(dial));
                delays.extend(samples);
            }
            firsts.sort_unstable();
            delays.sort_unstable();
            Ok(AudioReport {
                setup,
                peak_kib,
                first_audio: (firsts[firsts.len() / 2 - 1] + firsts[firsts.len() / 2]) / 2,
                cpu_ms_per_call_second,
                verified: delays.len(),
                offered: tx.len() * recordings.len(),
                p50: delays[delays.len() / 2],
                p99: delays[99 * delays.len() / 100],
            })
        })
        .await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recording_rejects_repeats_reordering_and_excess_loss() {
        let start = Instant::now();
        let tx: Vec<_> = (0..20).map(|i| start + PERIOD * i).collect();
        let check = |ids: &[usize]| {
            let mut recording = Recording::default();
            for (i, id) in std::iter::once(0)
                .chain(ids.iter().map(|n| n + WARM))
                .enumerate()
            {
                recording.pcm.extend(frame(0, id));
                recording
                    .ends
                    .push((recording.pcm.len(), start + PERIOD * (i as u32 + 1)));
            }
            recording.delays(0, &tx)
        };
        let mut ids: Vec<_> = (0..20).collect();
        assert_eq!(check(&ids[..19]).expect("95%").1.len(), 19);
        assert!(check(&ids[..18]).is_err());
        assert_eq!(check(&ids).expect("complete").1.len(), 20);
        for index in [0, 3, 19] {
            let mut repeated = ids.clone();
            repeated.insert(index, ids[index]);
            assert!(check(&repeated).is_err(), "repeated frame {index}");
        }
        ids.swap(3, 4);
        assert!(check(&ids).is_err());
    }

    #[test]
    fn stale_frame_after_a_complete_run_fails() -> Result<()> {
        let start = Instant::now();
        let tx: Vec<_> = (0..100)
            .map(|i| start + PERIOD * (WARM as u32 + i))
            .collect();
        let mut r = Recording::default();
        for n in 0..=WARM + 100 {
            let index = if n == WARM + 100 { WARM } else { n };
            for block in frame(0, index).as_chunks::<320>().0 {
                r.pcm.extend(block);
                r.ends.push((
                    r.pcm.len(),
                    start + Duration::from_millis(20 * (r.ends.len() + 1) as u64),
                ));
            }
            if n == WARM + 99 {
                assert_eq!(r.delays(0, &tx)?.1.len(), 100);
            }
        }
        assert!(r.delays(0, &tx).is_err());
        Ok(())
    }

    #[test]
    fn markers_identify_frame_and_direction() {
        for side in [0, 1] {
            assert_eq!(identify(&frame(side, 0)[..640], side), Some(Marker::Warm));
            for n in 0..100 {
                let pcm = frame(side, WARM + n);
                assert_eq!(identify(&pcm[80..720], side), Some(Marker::Frame(n)));
                assert_eq!(identify(&pcm[80..720], 1 - side), None);
            }
        }
        assert_eq!(identify(&[0; 640], 0), None);
    }
}
