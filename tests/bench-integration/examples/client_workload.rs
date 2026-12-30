//! Use a fresh loopback service per run. Traffic needs bulk provisioning on
//! port 8080 (info, link, addresses, groups and extra). Calls use MOCK_SERVER_URL.
//! cargo run --release -p bench-integration --example client_workload -- 250 memory
//! cargo run --release -p bench-integration --features calls --example client_workload -- calls 5 6

#![allow(clippy::print_stdout)]

use anyhow::{Result, bail, ensure};
use bench_integration::{Fleet, Store, plan::Plan, traffic::Traffic};
use tokio::time::{Duration, Instant};
fn percentiles(values: &mut [Duration]) -> String {
    if values.is_empty() {
        return String::from("none");
    }
    values.sort_unstable();
    let at = |p: usize| values[values.len() * p / 100].as_secs_f64() * 1000.;
    format!(
        "n={} p50={:.2}ms p90={:.2}ms p99={:.2}ms",
        values.len(),
        at(50),
        at(90),
        at(99)
    )
}
#[tokio::main(worker_threads = 3)]
async fn main() -> Result<()> {
    let _ = env_logger::try_init();
    let args: Vec<_> = std::env::args().skip(1).collect();
    #[cfg(feature = "calls")]
    if let [mode, n, seconds] = args.as_slice()
        && mode == "calls"
    {
        let n = n.parse::<usize>()?;
        ensure!(matches!(n, 1 | 5 | 10));
        let seconds = seconds.parse::<usize>()?;
        ensure!(matches!(seconds, 6 | 30), "expected 6 or 30 seconds");
        let fleet = Fleet::connect(n * 2, Store::Memory).await?;
        let result = fleet.voice(seconds).await;
        fleet.close().await?;
        let r = result?;
        println!(
            "{n} calls setup={:?} first audio={:?} peak private KiB={:?} verified={}/{} delay p50={:?} p99={:?} cpu ms/call-second={:?}",
            r.setup,
            r.first_audio,
            r.peak_kib,
            r.verified,
            r.offered,
            r.p50,
            r.p99,
            r.cpu_ms_per_call_second
        );
        return Ok(());
    }
    let [n, store] = args.as_slice() else {
        bail!("expected account count and memory or sqlite")
    };
    let plan = Plan::load(n.parse()?)?;
    let storage = match store.as_str() {
        "memory" => Store::Memory,
        "sqlite" => Store::sqlite().await?,
        _ => bail!("unknown store"),
    };
    let service = bench_integration::service::Bulk::local().await?;
    let start = Instant::now();
    let before = bench_integration::usage::process_cpu();
    let mut fleet = Fleet::bulk(plan.size, storage, &service).await?;
    let elapsed = start.elapsed();
    let cpu = bench_integration::usage::process_cpu()
        .zip(before)
        .map(|(end, start)| end.saturating_sub(start).as_secs_f64() * 1000. / plan.size as f64);
    println!(
        "logins in {elapsed:?} cpu ms/login {cpu:?} {}",
        percentiles(&mut fleet.login_times)
    );
    let result = async {
        tokio::time::sleep(Duration::from_secs(8)).await;
        println!(
            "idle private KiB {:?}",
            tokio::task::spawn_blocking(bench_integration::usage::private_kib).await?
        );
        let t = Traffic::prepare(&fleet, &plan).await?;
        for phase in &plan.phases {
            let mut d = t.run(phase).await?;
            ensure!(d.notices.len() == d.downloads.len());
            ensure!(!d.late, "{} overloaded", phase.name);
            if !phase.window.is_zero() {
                ensure!(d.arrivals > 0, "{} no arrivals", phase.name);
                let cpu = d
                    .usage
                    .cpu
                    .map(|t| t.as_secs_f64() * 1000. / d.arrivals as f64);
                println!(
                    "{} cpu ms/delivery {cpu:?} peak private KiB {:?}",
                    phase.name, d.usage.peak_kib
                );
            }
            println!(
                "{} sends={} messages={} notices={} downloads={}",
                phase.name,
                d.sends,
                percentiles(&mut d.messages),
                percentiles(&mut d.notices),
                percentiles(&mut d.downloads)
            );
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    fleet.close().await?;
    result
}
