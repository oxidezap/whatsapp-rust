//! Process CPU and private resident pages for the paced runner on Linux.
use std::time::Duration;
use tokio::time::{Instant, sleep_until};

#[cfg(target_os = "linux")]
pub fn process_cpu() -> Option<Duration> {
    use rustix::time::{ClockId, clock_gettime};
    clock_gettime(ClockId::ProcessCPUTime).try_into().ok()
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
}

// Subtract the sampler thread's CPU at both boundaries. Reading smaps on a
// runtime worker can stall the very callbacks whose latency we are measuring.
#[cfg(target_os = "linux")]
fn client_cpu() -> Option<Duration> {
    use rustix::time::{ClockId, clock_gettime};
    let thread: Duration = clock_gettime(ClockId::ThreadCPUTime).try_into().ok()?;
    process_cpu()?.checked_sub(thread)
}

#[cfg(not(target_os = "linux"))]
fn client_cpu() -> Option<Duration> {
    None
}

pub(crate) struct Sampler {
    start_cpu: std::sync::mpsc::Sender<()>,
    worker: tokio::task::JoinHandle<Usage>,
}

impl Sampler {
    pub fn start() -> Self {
        use std::sync::mpsc::{RecvTimeoutError, channel};
        let (start_cpu, rx) = channel();
        let worker = tokio::task::spawn_blocking(move || {
            let mut peak_kib = None;
            let mut before = None;
            loop {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(()) => before = client_cpu(),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                peak_kib = peak_kib.max(private_kib());
            }
            let cpu = client_cpu()
                .zip(before)
                .map(|(end, start)| end.saturating_sub(start));
            Usage { peak_kib, cpu }
        });
        Self { start_cpu, worker }
    }

    pub fn begin_cpu(&self) -> anyhow::Result<()> {
        self.start_cpu.send(())?;
        Ok(())
    }

    pub async fn finish(self) -> anyhow::Result<Usage> {
        drop(self.start_cpu);
        Ok(self.worker.await?)
    }
}

impl Usage {
    pub async fn observe(
        start: Instant,
        window: Duration,
        drain: Option<tokio::sync::oneshot::Receiver<()>>,
    ) -> anyhow::Result<Self> {
        if window.is_zero() {
            return Ok(Self::default());
        }
        sleep_until(start).await;
        let sampler = Sampler::start();
        sampler.begin_cpu()?;
        sleep_until(start + window).await;
        if let Some(done) = drain {
            done.await?;
        }
        sampler.finish().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sampler_stops_on_cancellation_and_can_restart() -> anyhow::Result<()> {
        let Sampler { start_cpu, worker } = Sampler::start();
        drop(start_cpu);
        assert!(worker.await?.cpu.is_none());

        for _ in 0..2 {
            let sampler = Sampler::start();
            sampler.begin_cpu()?;
            let usage = sampler.finish().await?;
            assert_eq!(usage.cpu.is_some(), cfg!(target_os = "linux"));
        }
        Ok(())
    }

    #[tokio::test]
    async fn cold_window_requires_a_successful_drain() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        drop(tx);
        assert!(
            Usage::observe(Instant::now(), Duration::from_millis(1), Some(rx))
                .await
                .is_err()
        );
    }
}
