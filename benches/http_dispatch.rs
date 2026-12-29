//! Dispatch cost of the closed [`AnyHttpClient`] enum against the erased
//! trait object it replaces on the bundled-adapter path.
//!
//! The sync benches loop the capability queries every media path asks before
//! it commits to a strategy, over a stateful mock whose answers load from
//! the receiver each iteration and with the receiver hidden behind
//! `black_box`, so neither arm can be hoisted or folded out of the loop.
//! There is deliberately no ureq capability row: the bundled adapter's
//! answers ignore `self`, so the compiler may fold them for any concrete
//! receiver and that row would measure loop overhead, not dispatch. The
//! erased mock measures buffered dispatch on Tokio. The ureq cases compare
//! typed and erased dispatch for the same 64 unsupported requests. Each
//! rejection must finish on the first poll, before any worker or socket.
//!
//! On a real CDN exchange both arms spend their time in TLS and sockets, so
//! these numbers bound the dispatch delta rather than predict end-to-end
//! latency: if the typed arm is not faster here by more than noise, the
//! network path will not notice either way.

use divan::black_box;
use divan::counter::ItemsCount;
use std::sync::Arc;
use whatsapp_rust::http::{AnyHttpClient, HttpClient, HttpRequest};

#[global_allocator]
static ALLOC: divan::AllocProfiler = divan::AllocProfiler::system();

const BATCH: usize = 1024;

struct ReadyHttp {
    streaming: std::sync::atomic::AtomicBool,
}

impl ReadyHttp {
    fn new() -> Self {
        Self {
            streaming: std::sync::atomic::AtomicBool::new(true),
        }
    }
}

#[whatsapp_rust::async_trait]
impl HttpClient for ReadyHttp {
    async fn execute(
        &self,
        _request: HttpRequest,
    ) -> Result<whatsapp_rust::http::HttpResponse, whatsapp_rust::http::HttpError> {
        Ok(whatsapp_rust::http::HttpResponse::new(200, Vec::new()))
    }

    fn supports_streaming(&self) -> bool {
        self.streaming.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn supports_upload_streaming(&self) -> bool {
        self.streaming.load(std::sync::atomic::Ordering::Relaxed)
    }
}

fn capability_queries(http: &dyn HttpClient) -> bool {
    http.supports_streaming()
        && !http.supports_async_streaming()
        && http.supports_upload_streaming()
        && http.streaming_admission().is_none()
}

#[divan::bench]
fn capability_queries_dyn_erased(bencher: divan::Bencher) {
    let http: Arc<dyn HttpClient> = Arc::new(ReadyHttp::new());
    bencher.counter(ItemsCount::new(BATCH)).bench(|| {
        for _ in 0..BATCH {
            black_box(capability_queries(black_box(&*http)));
        }
    });
}

#[divan::bench]
fn capability_queries_any_erased(bencher: divan::Bencher) {
    let http = AnyHttpClient::erased(Arc::new(ReadyHttp::new()));
    bencher.counter(ItemsCount::new(BATCH)).bench(|| {
        for _ in 0..BATCH {
            let http = black_box(&http);
            black_box(
                http.supports_streaming()
                    && !http.supports_async_streaming()
                    && http.supports_upload_streaming()
                    && http.streaming_admission().is_none(),
            );
        }
    });
}

fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("bench runtime")
    })
}

#[divan::bench(sample_count = 12, sample_size = 1)]
fn execute_dyn_erased(bencher: divan::Bencher) {
    let http: Arc<dyn HttpClient> = Arc::new(ReadyHttp::new());
    bencher.counter(ItemsCount::new(BATCH)).bench_local(|| {
        runtime().block_on(async {
            for _ in 0..BATCH {
                let _ = black_box(
                    http.execute(HttpRequest::get("https://cdn.invalid/a"))
                        .await,
                );
            }
        })
    });
}

#[divan::bench(sample_count = 12, sample_size = 1)]
fn execute_any_erased(bencher: divan::Bencher) {
    let http = AnyHttpClient::erased(Arc::new(ReadyHttp::new()));
    bencher.counter(ItemsCount::new(BATCH)).bench_local(|| {
        runtime().block_on(async {
            for _ in 0..BATCH {
                let _ = black_box(
                    http.execute(HttpRequest::get("https://cdn.invalid/a"))
                        .await,
                );
            }
        })
    });
}

#[cfg(feature = "ureq-client")]
fn bench_refusal<F>(bencher: divan::Bencher, execute: impl Fn(HttpRequest) -> F)
where
    F: Future<Output = Result<whatsapp_rust::http::HttpResponse, whatsapp_rust::http::HttpError>>,
{
    use futures::FutureExt;
    const REQUESTS: usize = 64;
    bencher
        .counter(ItemsCount::new(REQUESTS))
        .with_inputs(|| {
            std::array::from_fn::<_, REQUESTS, _>(|_| {
                let mut request = HttpRequest::get("https://cdn.invalid/a");
                request.method = "PUT".into();
                request
            })
        })
        .bench_local_values(|requests| {
            for request in requests {
                let result = execute(black_box(request)).now_or_never();
                assert!(matches!(
                    black_box(result),
                    Some(Err(whatsapp_rust::http::HttpError::Adapter(_)))
                ));
            }
        });
}

#[cfg(feature = "ureq-client")]
#[divan::bench(sample_count = 8, sample_size = 1)]
fn execute_dyn_ureq_refused_before_network(bencher: divan::Bencher) {
    let http: Arc<dyn HttpClient> = Arc::new(whatsapp_rust::http::UreqHttpClient::new());
    bench_refusal(bencher, |request| black_box(&http).execute(request));
}

#[cfg(feature = "ureq-client")]
#[divan::bench(sample_count = 8, sample_size = 1)]
fn execute_any_ureq_refused_before_network(bencher: divan::Bencher) {
    let http = AnyHttpClient::ureq(whatsapp_rust::http::UreqHttpClient::new());
    bench_refusal(bencher, |request| black_box(&http).execute(request));
}

fn main() {
    divan::main();
}
