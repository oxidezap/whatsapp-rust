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

impl Usage {
    pub async fn observe(
        start: Instant,
        window: Duration,
        drain: Option<tokio::sync::oneshot::Receiver<()>>,
    ) -> Self {
        sleep_until(start).await;
        let before = process_cpu();
        let end = start + window;
        let mut peak = None;
        while Instant::now() < end {
            peak = peak.max(private_kib());
            sleep_until(end.min(Instant::now() + Duration::from_millis(100))).await;
        }
        if let Some(mut done) = drain {
            loop {
                tokio::select! {
                    _ = &mut done => break,
                    _ = tokio::time::sleep(Duration::from_millis(100)) => peak = peak.max(private_kib()),
                }
            }
            peak = peak.max(private_kib());
        }
        Self {
            peak_kib: peak,
            cpu: process_cpu().zip(before).map(|(a, b)| a.saturating_sub(b)),
        }
    }
}
