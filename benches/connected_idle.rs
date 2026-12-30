//! Fast connected-workload CPU/allocation-peak surfaces, NOT idle RSS.
//! Real elapsed checkpoints live in `examples/connected_idle.rs`; see `connected_idle.md`.

use whatsapp_rust::bench_support::connected_idle::{
    Activity, BackendFixture, MaintenanceSample, Session,
};

struct Fixture<'a> {
    rt: &'a tokio::runtime::Runtime,
    session: Option<Session>,
    activity: Option<Activity>,
    backend: Option<BackendFixture>,
    maintenance: Option<MaintenanceSample>,
}

impl Drop for Fixture<'_> {
    fn drop(&mut self) {
        if let (Some(session), Some(sample)) = (self.session.as_ref(), self.maintenance.take()) {
            self.rt
                .block_on(session.finish_maintenance_passes(sample))
                .expect("maintenance passes settled without initialization");
        }
        if let Some(session) = self.session.take() {
            self.rt
                .block_on(session.shutdown())
                .expect("fixture shutdown");
        }
        if let Some(backend) = self.backend.take() {
            backend.cleanup().expect("fixture database cleanup");
        }
    }
}

#[global_allocator]
static ALLOC: divan::AllocProfiler = divan::AllocProfiler::system();

fn main() {
    divan::main();
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("fixture runtime")
}

#[divan::bench(args = [false, true], sample_count = 5, sample_size = 1)]
fn activity_peak(bencher: divan::Bencher, sqlite: bool) {
    let rt = runtime();
    bencher
        .with_inputs(|| {
            rt.block_on(async {
                let backend = if sqlite {
                    BackendFixture::sqlite().await.expect("real SQLite backend")
                } else {
                    BackendFixture::memory()
                };
                let session = Session::connect(backend.backend()).await.expect("connect");
                let activity = session
                    .prepare_activity()
                    .await
                    .expect("prepare ciphertext/history");
                Fixture {
                    rt: &rt,
                    session: Some(session),
                    activity: Some(activity),
                    backend: Some(backend),
                    maintenance: None,
                }
            })
        })
        .bench_local_refs(|fixture| {
            // Input destruction (including graceful shutdown) is outside the timed region.
            rt.block_on(
                fixture
                    .session
                    .as_ref()
                    .expect("session")
                    .receive_activity(fixture.activity.take().expect("one activity per input")),
            )
            .expect("all messages committed and dispatched");
        });
}

/// Production cache sweeps per measured sample.
///
/// CodSpeed's simulation measures one iteration, and one sweep is a few
/// thousand instructions: a single cold pass was ~75% simulated cache misses,
/// whose cost follows the runner CPU. The repeated warm sweeps make the
/// instruction cost dominate. Settling and the initialization check run when
/// the input is dropped, outside the timed region.
const MAINTENANCE_PASSES: usize = 256;

#[divan::bench(args = [false, true], sample_count = 5, sample_size = 1)]
fn cache_maintenance_after_activity(bencher: divan::Bencher, sqlite: bool) {
    let rt = runtime();
    bencher
        .with_inputs(|| {
            rt.block_on(async {
                let backend = if sqlite {
                    BackendFixture::sqlite().await.expect("real SQLite backend")
                } else {
                    BackendFixture::memory()
                };
                let session = Session::connect(backend.backend()).await.expect("connect");
                let activity = session.prepare_activity().await.expect("prepare activity");
                session.receive_activity(activity).await.expect("activity");
                let sample = session
                    .prepare_maintenance_passes()
                    .await
                    .expect("warm-up maintenance and Signal flush worker retired");
                Fixture {
                    rt: &rt,
                    session: Some(session),
                    activity: None,
                    backend: Some(backend),
                    maintenance: Some(sample),
                }
            })
        })
        .bench_local_refs(|fixture| {
            rt.block_on(
                fixture
                    .session
                    .as_ref()
                    .expect("session")
                    .maintenance_passes(MAINTENANCE_PASSES),
            )
            .expect("cache maintenance");
        });
}

fn paused_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("fixture runtime")
}

/// Sixteen fresh logins through first QR delivery, before scanning.
#[divan::bench(sample_count = 5, sample_size = 1)]
fn first_qr_16(bencher: divan::Bencher) {
    use whatsapp_rust::bench_support::connected_idle::Pairing;
    struct Batch<'a> {
        rt: &'a tokio::runtime::Runtime,
        inputs: Vec<Pairing>,
        sessions: Vec<Session>,
    }
    impl Drop for Batch<'_> {
        fn drop(&mut self) {
            for session in self.sessions.drain(..) {
                self.rt
                    .block_on(session.shutdown())
                    .expect("pairing shutdown");
            }
        }
    }
    let rt = paused_runtime();
    bencher
        .with_inputs(|| {
            let mut inputs = Vec::with_capacity(16);
            for i in 0..16 {
                inputs.push(rt.block_on(Pairing::prepare(i)).expect("fresh identity"));
            }
            Batch {
                rt: &rt,
                inputs,
                sessions: Vec::with_capacity(16),
            }
        })
        .bench_local_refs(|batch| {
            batch.rt.block_on(async {
                let mut tasks = tokio::task::JoinSet::new();
                for input in batch.inputs.drain(..) {
                    tasks.spawn(input.first_qr());
                }
                while let Some(result) = tasks.join_next().await {
                    batch
                        .sessions
                        .push(result.expect("pairing task").expect("first QR"));
                }
                assert_eq!(batch.sessions.len(), 16);
            });
        });
}

#[divan::bench(sample_count = 12, sample_size = 1)]
fn cold_startup_to_ready(bencher: divan::Bencher) {
    let rt = paused_runtime();
    bencher
        .with_inputs(|| Fixture {
            rt: &rt,
            session: None,
            activity: None,
            backend: Some(BackendFixture::memory()),
            maintenance: None,
        })
        .bench_local_refs(|fixture| {
            rt.block_on(async {
                let backend = fixture.backend.as_ref().expect("fresh backend").backend();
                fixture.session = Some(Session::connect(backend).await.expect("connect"));
                fixture
                    .session
                    .as_ref()
                    .expect("connected session")
                    .finish_control()
                    .await
                    .expect("startup sync and readiness");
            });
        });
}

#[divan::bench(sample_count = 12, sample_size = 1)]
fn first_inbound_dm(bencher: divan::Bencher) {
    let rt = paused_runtime();
    bencher
        .with_inputs(|| {
            rt.block_on(async {
                let backend = BackendFixture::memory();
                let session = Session::connect(backend.backend()).await.expect("connect");
                session.finish_control().await.expect("ready");
                session
                    .prepare_maintenance_sample()
                    .await
                    .expect("startup flush retired");
                let input = session.prepare_first_dm().await.expect("initial prekey DM");
                (
                    Fixture {
                        rt: &rt,
                        session: Some(session),
                        activity: None,
                        backend: Some(backend),
                        maintenance: None,
                    },
                    input,
                )
            })
        })
        .bench_local_refs(|(fixture, input)| {
            rt.block_on(
                fixture
                    .session
                    .as_ref()
                    .expect("session")
                    .receive_first_dm(input),
            )
            .expect("first DM committed, dispatched and receipted");
        });
}

#[divan::bench(args = [false, true], sample_count = 4, sample_size = 1)]
fn offline_replay(bencher: divan::Bencher, sqlite: bool) {
    use whatsapp_rust::bench_support::connected_idle::offline_replay::Replay;

    struct Input<'a> {
        runtime: &'a tokio::runtime::Runtime,
        replay: Option<Replay>,
        backend: Option<BackendFixture>,
    }

    impl Drop for Input<'_> {
        fn drop(&mut self) {
            if let Some(replay) = self.replay.take() {
                self.runtime
                    .block_on(replay.shutdown())
                    .expect("replay shutdown");
            }
            if let Some(backend) = self.backend.take() {
                backend.cleanup().expect("replay database cleanup");
            }
        }
    }

    let runtime = paused_runtime();
    bencher
        .with_inputs(|| {
            runtime.block_on(async {
                let backend = if sqlite {
                    BackendFixture::sqlite().await.expect("real SQLite backend")
                } else {
                    BackendFixture::memory()
                };
                let replay = Replay::prepare(backend.backend(), false)
                    .await
                    .expect("replay fixture");
                Input {
                    runtime: &runtime,
                    replay: Some(replay),
                    backend: Some(backend),
                }
            })
        })
        .bench_local_refs(|input| {
            runtime
                .block_on(input.replay.as_mut().expect("replay fixture").receive())
                .expect("offline replay committed and acknowledged in order");
        });
}

mod connect {
    use std::sync::Arc;
    use tokio::time::Instant;
    use whatsapp_rust::bench_support::connected_idle::{
        Account, BackendFixture, ConnectionSample, wave_database,
    };

    const ACCOUNTS: u16 = 250;

    struct Wave<'a> {
        runtime: &'a tokio::runtime::Runtime,
        accounts: Vec<Account>,
        results: Vec<ConnectionSample>,
        start: Option<Instant>,
    }

    impl Wave<'_> {
        #[expect(
            clippy::print_stderr,
            reason = "opt-in timing report outside the sample"
        )]
        fn report(&self, start: Instant) {
            let report =
                |name: &str, interval: fn(Instant, &ConnectionSample) -> (Instant, Instant)| {
                    let mut times = self
                        .results
                        .iter()
                        .map(|sample| {
                            let (a, b) = interval(start, sample);
                            b.duration_since(a).as_micros()
                        })
                        .collect::<Vec<_>>();
                    times.sort_unstable();
                    let percentile = |p: usize| times[(p * times.len()).div_ceil(100) - 1];
                    eprintln!(
                        "{name} us p50={} p95={} p99={} max={}",
                        percentile(50),
                        percentile(95),
                        percentile(99),
                        percentile(100)
                    );
                };
            report("queue", |start, s| (start, s.started));
            report("restore", |_, s| (s.started, s.restored));
            report("build", |_, s| (s.restored, s.built));
            report("transport and hello", |_, s| (s.built, s.hello));
            report("XX through success", |_, s| (s.hello, s.success));
            report("login to active", |_, s| (s.success, s.active));
            report("offline to ready", |_, s| (s.active, s.ready));
            report("wave", |start, s| (start, s.ready));
        }
    }

    impl Drop for Wave<'_> {
        fn drop(&mut self) {
            if let Some(start) = self.start
                && std::env::var_os("WA_CONNECT_STAGES").is_some()
            {
                self.report(start);
            }
            self.runtime.block_on(async {
                for sample in self.results.drain(..) {
                    sample.session.shutdown().await.expect("shutdown");
                }
            });
        }
    }

    /// All accounts enter the queue together. The CPU case uses one executor
    /// thread. The SQLite case shares a single in-memory connection across four workers.
    #[divan::bench(args = [false, true], sample_count = 5, sample_size = 1)]
    fn paired_250(bencher: divan::Bencher, sqlite: bool) {
        let runtime = if sqlite {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()
                .expect("runtime")
        } else {
            super::runtime()
        };
        bencher
            .with_inputs(|| {
                let accounts = runtime.block_on(async {
                    let db = if sqlite {
                        Some(wave_database().await.expect("database"))
                    } else {
                        None
                    };
                    let mut accounts = Vec::with_capacity(usize::from(ACCOUNTS));
                    for index in 1..=ACCOUNTS {
                        let backend = match &db {
                            Some(db) => Arc::new(db.store(i32::from(index))),
                            None => BackendFixture::memory().backend(),
                        };
                        accounts.push(
                            Account::prepare(index, backend)
                                .await
                                .expect("paired account"),
                        );
                    }
                    accounts
                });
                Wave {
                    runtime: &runtime,
                    accounts,
                    results: Vec::with_capacity(usize::from(ACCOUNTS)),
                    start: None,
                }
            })
            .bench_local_refs(|wave| {
                wave.runtime.block_on(async {
                    let start = Instant::now();
                    let mut tasks = tokio::task::JoinSet::new();
                    for account in wave.accounts.drain(..) {
                        tasks.spawn(account.connect());
                    }
                    while let Some(result) = tasks.join_next().await {
                        wave.results
                            .push(result.expect("login task").expect("ready"));
                    }
                    assert_eq!(wave.results.len(), usize::from(ACCOUNTS));
                    wave.start = Some(start);
                });
            });
    }
}
