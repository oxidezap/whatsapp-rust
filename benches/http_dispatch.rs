//! Dispatch cost of the closed [`AnyHttpClient`] enum against the erased
//! trait object it replaces on the bundled-adapter path.
//!
//! The sync benches loop the capability queries every media path asks before
//! it commits to a strategy. The execute benches drive one buffered request
//! per iteration through a Tokio runtime: an erased mock for the parity
//! check, and the real ureq adapter against an unsupported method for the
//! typed arm, where the request is refused before any socket opens so the
//! only costs on the clock are dispatch, the future, and `spawn_blocking`.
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

struct ReadyHttp;

#[whatsapp_rust::async_trait]
impl HttpClient for ReadyHttp {
    async fn execute(
        &self,
        _request: HttpRequest,
    ) -> Result<whatsapp_rust::http::HttpResponse, whatsapp_rust::http::HttpError> {
        Ok(whatsapp_rust::http::HttpResponse::new(200, Vec::new()))
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    fn supports_upload_streaming(&self) -> bool {
        true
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
    let http: Arc<dyn HttpClient> = Arc::new(ReadyHttp);
    bencher.counter(ItemsCount::new(BATCH)).bench(|| {
        for _ in 0..BATCH {
            black_box(capability_queries(black_box(&*http)));
        }
    });
}

#[divan::bench]
fn capability_queries_any_erased(bencher: divan::Bencher) {
    let http = AnyHttpClient::erased(Arc::new(ReadyHttp));
    bencher.counter(ItemsCount::new(BATCH)).bench(|| {
        for _ in 0..BATCH {
            black_box(
                http.supports_streaming()
                    && !http.supports_async_streaming()
                    && http.supports_upload_streaming()
                    && http.streaming_admission().is_none(),
            );
        }
    });
}

#[cfg(feature = "ureq-client")]
#[divan::bench]
fn capability_queries_any_ureq(bencher: divan::Bencher) {
    let http = AnyHttpClient::ureq(whatsapp_rust::http::UreqHttpClient::new());
    bencher.counter(ItemsCount::new(BATCH)).bench(|| {
        for _ in 0..BATCH {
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
    let http: Arc<dyn HttpClient> = Arc::new(ReadyHttp);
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
    let http = AnyHttpClient::erased(Arc::new(ReadyHttp));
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
fn unsupported_request() -> HttpRequest {
    let mut request = HttpRequest::get("https://cdn.invalid/a");
    request.method = "PUT".to_string();
    request
}

#[cfg(feature = "ureq-client")]
#[divan::bench(sample_count = 8, sample_size = 1)]
fn execute_dyn_ureq_refused_before_network(bencher: divan::Bencher) {
    let http: Arc<dyn HttpClient> = Arc::new(whatsapp_rust::http::UreqHttpClient::new());
    bencher.counter(ItemsCount::new(64usize)).bench_local(|| {
        runtime().block_on(async {
            for _ in 0..64 {
                let _ = black_box(http.execute(unsupported_request()).await);
            }
        })
    });
}

#[cfg(feature = "ureq-client")]
#[divan::bench(sample_count = 8, sample_size = 1)]
fn execute_any_ureq_refused_before_network(bencher: divan::Bencher) {
    let http = AnyHttpClient::ureq(whatsapp_rust::http::UreqHttpClient::new());
    bencher.counter(ItemsCount::new(64usize)).bench_local(|| {
        runtime().block_on(async {
            for _ in 0..64 {
                let _ = black_box(http.execute(unsupported_request()).await);
            }
        })
    });
}

fn main() {
    divan::main();
}
