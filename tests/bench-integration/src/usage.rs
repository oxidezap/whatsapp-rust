//! Process CPU and private resident pages for the paced runner on Linux.
use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::time::{Instant, sleep_until};

#[cfg(target_os = "linux")]
pub fn process_cpu() -> Option<Duration> {
    nix::time::ClockId::CLOCK_PROCESS_CPUTIME_ID
        .now()
        .ok()
        .map(Into::into)
}

#[cfg(not(target_os = "linux"))]
pub fn process_cpu() -> Option<Duration> {
    None
}

pub fn private_kib() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/smaps_rollup").ok()?;
    let value = |key: &str| {
        text.lines()
            .find_map(|s| s.strip_prefix(key))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()
    };
    Some(value("Private_Clean:")? + value("Private_Dirty:")?)
}

#[derive(Debug, Default)]
pub struct Usage {
    pub peak_kib: Option<u64>,
    pub cpu: Option<Duration>,
    window: Option<std::ops::Range<Instant>>,
}

impl Usage {
    pub fn contains(&self, at: Instant) -> bool {
        self.window
            .as_ref()
            .is_some_and(|window| window.contains(&at))
    }
}

pub(crate) struct Stamp {
    at: Instant,
    cpu: Option<Duration>,
}

#[derive(Clone, Copy)]
enum MemoryEnd {
    FixedWindow,
    Drained,
}

pub(crate) struct Sampler {
    start: std::sync::mpsc::Sender<()>,
    worker: tokio::task::JoinHandle<Option<u64>>,
    memory_end: Arc<Mutex<Option<MemoryEnd>>>,
    #[cfg(target_os = "linux")]
    clock: nix::time::ClockId,
}

impl Sampler {
    pub async fn prepare() -> anyhow::Result<Self> {
        Self::with_reader(private_kib).await
    }

    async fn with_reader(
        mut read: impl FnMut() -> Option<u64> + Send + 'static,
    ) -> anyhow::Result<Self> {
        use std::sync::mpsc::{RecvTimeoutError, channel};
        let (start, rx) = channel();
        let (ready, worker_clock) = tokio::sync::oneshot::channel();
        let memory_end = Arc::new(Mutex::new(None));
        let end = Arc::clone(&memory_end);
        let worker = tokio::task::spawn_blocking(move || {
            // Linux make_thread_cpuclock(tid, CPUCLOCK_SCHED). The caller
            // reads this clock while the worker is alive, even during smaps I/O.
            #[cfg(target_os = "linux")]
            let clock =
                nix::time::ClockId::from_raw((!nix::unistd::gettid().as_raw() << 3) | 4 | 2);
            #[cfg(not(target_os = "linux"))]
            let clock = ();
            ready.send(clock).ok()?;
            rx.recv().ok()?;
            let memory_end = || *end.lock().unwrap_or_else(PoisonError::into_inner);
            let mut peak = None;
            loop {
                if memory_end().is_some() {
                    break;
                }
                let sample = read();
                // Commit only reads that finished before the caller sealed the window.
                if memory_end().is_none() {
                    peak = peak.max(sample);
                }
                if matches!(
                    rx.recv_timeout(Duration::from_millis(100)),
                    Err(RecvTimeoutError::Disconnected)
                ) {
                    break;
                }
            }
            match memory_end() {
                Some(MemoryEnd::Drained) => peak.max(read()),
                _ => peak,
            }
        });
        #[cfg(target_os = "linux")]
        let clock = worker_clock.await?;
        #[cfg(not(target_os = "linux"))]
        worker_clock.await?;
        Ok(Self {
            start,
            worker,
            memory_end,
            #[cfg(target_os = "linux")]
            clock,
        })
    }

    pub fn start_memory(&self) -> anyhow::Result<()> {
        self.start.send(())?;
        Ok(())
    }

    pub fn stamp(&self) -> Stamp {
        let at = Instant::now();
        #[cfg(target_os = "linux")]
        let cpu = process_cpu()
            .zip(self.clock.now().ok())
            .and_then(|(total, sampler)| total.checked_sub(sampler.into()));
        #[cfg(not(target_os = "linux"))]
        let cpu = None;
        Stamp { at, cpu }
    }

    pub async fn finish(self, before: Stamp) -> anyhow::Result<Usage> {
        self.finish_with(before, MemoryEnd::FixedWindow).await
    }

    async fn finish_with(self, before: Stamp, mode: MemoryEnd) -> anyhow::Result<Usage> {
        let end = {
            let mut memory_end = self
                .memory_end
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let end = self.stamp();
            *memory_end = Some(mode);
            end
        };
        drop(self.start);
        Ok(Usage {
            cpu: end
                .cpu
                .zip(before.cpu)
                .map(|(end, start)| end.saturating_sub(start)),
            window: Some(before.at..end.at),
            peak_kib: self.worker.await?,
        })
    }

    pub async fn observe(
        self,
        start: Instant,
        window: Duration,
        drain: Option<tokio::sync::oneshot::Receiver<()>>,
    ) -> anyhow::Result<Usage> {
        if window.is_zero() {
            return Ok(Usage::default());
        }
        sleep_until(start).await;
        let before = self.stamp();
        self.start_memory()?;
        sleep_until(start + window).await;
        if let Some(done) = drain {
            done.await?;
            self.finish_with(before, MemoryEnd::Drained).await
        } else {
            self.finish(before).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sampler_stops_on_cancellation_and_can_restart() -> anyhow::Result<()> {
        let Sampler { start, worker, .. } = Sampler::prepare().await?;
        drop(start);
        assert!(worker.await?.is_none());
        for _ in 0..2 {
            let sampler = Sampler::with_reader(|| Some(7)).await?;
            let before = sampler.stamp();
            let at = before.at;
            sampler.start_memory()?;
            let usage = sampler.finish_with(before, MemoryEnd::Drained).await?;
            assert_eq!(usage.peak_kib, Some(7));
            assert_eq!(usage.cpu.is_some(), cfg!(target_os = "linux"));
            assert!(usage.contains(at));
            assert!(!usage.contains(usage.window.as_ref().expect("window").end));
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_blocked_memory_read_cannot_extend_the_cpu_window() -> anyhow::Result<()> {
        let (started, reading) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let mut first = Some(started);
        let sampler = Sampler::with_reader(move || {
            if let Some(started) = first.take() {
                started.send(()).expect("reader started");
                wait.recv_timeout(Duration::from_secs(5))
                    .expect("release reader");
                return Some(1);
            }
            Some(9)
        })
        .await?;
        sampler.start_memory()?;
        reading.await?;
        let before = sampler.stamp();
        let finish = sampler.finish_with(before, MemoryEnd::Drained);
        tokio::pin!(finish);
        assert!(futures::poll!(&mut finish).is_pending());
        let after = Instant::now();
        release.send(())?;
        let usage = finish.await?;
        assert!(!usage.contains(after));
        assert_eq!(usage.peak_kib, Some(9));
        Ok(())
    }

    #[tokio::test]
    async fn fixed_window_ignores_memory_read_that_finishes_after_the_boundary()
    -> anyhow::Result<()> {
        let (started, reading) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let mut first = Some(started);
        let sampler = Sampler::with_reader(move || {
            if let Some(started) = first.take() {
                started.send(()).expect("read started");
                wait.recv_timeout(Duration::from_secs(5))
                    .expect("release reader");
            }
            Some(99)
        })
        .await?;
        sampler.start_memory()?;
        reading.await?;
        let before = sampler.stamp();
        let finish = sampler.finish(before);
        tokio::pin!(finish);
        assert!(futures::poll!(&mut finish).is_pending());
        release.send(())?;
        assert_eq!(finish.await?.peak_kib, None);
        Ok(())
    }

    #[tokio::test]
    async fn cold_window_requires_a_successful_drain() -> anyhow::Result<()> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        drop(tx);
        assert!(
            Sampler::prepare()
                .await?
                .observe(Instant::now(), Duration::from_millis(1), Some(rx))
                .await
                .is_err()
        );
        Ok(())
    }
}
