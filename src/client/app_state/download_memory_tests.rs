use super::*;
use crate::download::{ClientDownloadError, DownloadPolicyError, MediaDecryptionError, MediaType};
use crate::http::{HttpClient, HttpRequest, HttpResponse};
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use wacore::appstate::patch_decode::PatchList;
use wacore::net::StreamingHttpResponse;

// These tests isolate resource admission and retention after metadata preflight.
// End-to-end rejection before admission is covered by validation_prefetch_tests.
impl Client {
    async fn prefetch_validated_for_test(&self, lists: &[PatchList]) -> PrefetchedBlobs {
        let eligible = vec![true; lists.len()];
        self.pre_download_validated_metadata(lists, &eligible).await
    }
}

struct BlobHttp {
    body: Vec<u8>,
    calls: AtomicUsize,
    streaming: bool,
    corrupt_first: AtomicBool,
}

#[async_trait::async_trait]
impl HttpClient for BlobHttp {
    async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, crate::http::HttpError> {
        assert!(!self.streaming, "streaming adapters must not buffer HTTP");
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(HttpResponse::new(200, self.body.clone()))
    }

    fn supports_streaming(&self) -> bool {
        self.streaming
    }

    fn execute_streaming(
        &self,
        _: HttpRequest,
    ) -> Result<StreamingHttpResponse, crate::http::HttpError> {
        let first = self.calls.fetch_add(1, Ordering::SeqCst) == 0;
        let mut body = self.body.clone();
        if first && self.corrupt_first.load(Ordering::SeqCst) {
            body[0] ^= 1;
        }
        Ok(StreamingHttpResponse::new(200, Box::new(Cursor::new(body))))
    }
}

fn fixture(size: usize) -> (wa::ExternalBlobReference, Vec<u8>) {
    encrypt_snapshot_fixture(&vec![7; size])
}

fn encrypt_snapshot_fixture(bytes: &[u8]) -> (wa::ExternalBlobReference, Vec<u8>) {
    let encrypted = wacore::upload::encrypt_media(bytes, MediaType::AppState).unwrap();
    let mut reference = wa::ExternalBlobReference::default();
    reference.direct_path = Some("/synthetic-snapshot".into());
    reference.media_key = Some(encrypted.media_key.as_bytes().to_vec());
    reference.file_sha256 = Some(encrypted.file_sha256.as_bytes().to_vec());
    reference.file_enc_sha256 = Some(encrypted.file_enc_sha256.as_bytes().to_vec());
    reference.file_size_bytes = Some(bytes.len() as u64);
    (reference, encrypted.data_to_upload)
}

fn list(reference: wa::ExternalBlobReference) -> PatchList {
    PatchList {
        name: WAPatchName::Regular,
        has_more_patches: false,
        patches: Vec::new(),
        snapshot: None,
        snapshot_ref: Some(reference),
        error: None,
    }
}

async fn client(
    limit: usize,
    concurrency: usize,
    body: Vec<u8>,
    streaming: bool,
) -> (Arc<Client>, Arc<BlobHttp>) {
    let http = Arc::new(BlobHttp {
        body,
        calls: AtomicUsize::new(0),
        streaming,
        corrupt_first: AtomicBool::new(false),
    });
    let config = CacheConfig {
        app_state_downloads: crate::AppStateDownloadConfig::new(
            limit,
            std::num::NonZeroUsize::new(concurrency).unwrap(),
        ),
        ..Default::default()
    };
    let client =
        crate::test_utils::create_test_client_with_config("blob-memory", http.clone(), config)
            .await;
    seed_media_conn(&client).await;
    (client, http)
}

async fn seed_media_conn(client: &Client) {
    *client.media_conn.write().await = Some(crate::mediaconn::MediaConn {
        auth: "synthetic".into(),
        ttl: 3600,
        auth_ttl: None,
        hosts: vec![crate::mediaconn::MediaConnHost::new(
            "cdn.example.com".into(),
        )],
        fetched_at: wacore::time::Instant::now(),
    });
}

#[tokio::test]
#[allow(
    clippy::disallowed_methods,
    reason = "encode synthetic snapshot and blob reference"
)]
async fn only_an_applied_snapshot_satisfies_a_full_sync_task() {
    use wacore::appstate::hash::HashState;
    use wacore::store::traits::AppStateSyncKey;
    use waproto::protobuf::Message as _;

    let name = WAPatchName::Regular;
    let key_id = crate::AppStateKeyId::from_vec(b"snapshot-key".to_vec());
    let key_data = [5; 32];
    let keys = wacore::appstate::keys::expand_app_state_keys(&key_data);
    for snapshot_version in [42, 43] {
        let state = HashState {
            version: snapshot_version,
            ..Default::default()
        };
        let mut snapshot = wa::SyncdSnapshot::default();
        snapshot.version.get_or_insert_default().version = Some(snapshot_version);
        snapshot.key_id.get_or_insert_default().id = Some(key_id.as_slice().to_vec());
        snapshot.mac =
            Some(state.generate_snapshot_mac(name.as_str(), keys.snapshot_mac.as_bytes()));
        let (reference, body) = encrypt_snapshot_fixture(&snapshot.encode_to_vec());
        let backend = Arc::new(wacore::store::InMemoryBackend::new());
        let (client, transport) = crate::test_utils::create_iq_test_client_with_http(
            backend,
            Arc::new(crate::runtime_impl::TokioRuntime),
            CacheConfig::default(),
            Arc::new(BlobHttp {
                body,
                calls: AtomicUsize::new(0),
                streaming: false,
                corrupt_first: AtomicBool::new(false),
            }),
        )
        .await;
        crate::test_utils::authenticate_iq_test_client(&client);
        seed_media_conn(&client).await;
        let backend = client.persistence_manager.backend();
        backend
            .set_version(
                name.as_str(),
                HashState {
                    version: 42,
                    hash: wacore::appstate::hash::AppStateLtHash::from_bytes([7; 128]),
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        backend
            .set_sync_key(
                &crate::AppStateKeyId::from_vec(key_id.to_vec()),
                AppStateSyncKey {
                    key_data: crate::AppStateKeyData::from_vec(key_data.to_vec()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let is_stale = snapshot_version == 42;
        let server = async {
            let first = crate::test_utils::decode_sent_iq(&transport, 0).await;
            let id = first.get().attrs().optional_string("id").unwrap();
            let response = NodeBuilder::new("iq")
                .attr("type", "result")
                .attr("id", id.as_ref())
                .attr("from", "s.whatsapp.net")
                .children([NodeBuilder::new("sync")
                    .children([NodeBuilder::new("collection")
                        .attr("name", name.as_str())
                        .attr("has_more_patches", "true")
                        .children([NodeBuilder::new("snapshot")
                            .bytes(reference.encode_to_vec())
                            .build()])
                        .build()])
                    .build()])
                .build();
            crate::test_utils::answer_iq(&client, &id, &response).await;

            let second = crate::test_utils::decode_sent_iq(&transport, 1).await;
            let request = second.get();
            let id = request.attrs().optional_string("id").unwrap();
            let requested_snapshot = request
                .get_optional_child_by_tag(&["sync", "collection"])
                .unwrap()
                .attrs()
                .optional_bool("return_snapshot");
            let response = batch_result(&id, &[(name.as_str(), is_stale.then_some("409"))]);
            crate::test_utils::answer_iq(&client, &id, &response).await;
            requested_snapshot
        };
        let (outcome, requested_snapshot) =
            tokio::join!(client.process_app_state_sync_task(name, true), server);
        if is_stale {
            assert!(matches!(
                outcome.unwrap_err().kind(),
                AppStateSyncFailureKind::SyncRefusedRetryable { .. }
            ));
        } else {
            assert_eq!(outcome.unwrap(), SyncOutcome::Completed);
        }
        assert_eq!(requested_snapshot, is_stale);
        assert_eq!(
            backend
                .get_version(name.as_str())
                .await
                .unwrap()
                .unwrap()
                .version,
            snapshot_version
        );
    }
}

fn error_sources<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> impl Iterator<Item = &'a (dyn std::error::Error + 'static)> {
    std::iter::successors(Some(error), |cause| cause.source())
}

fn is_memory_error(error: &wacore::appstate_sync::ExternalBlobError) -> bool {
    error_sources(error).any(|cause| {
        matches!(
            cause.downcast_ref::<ClientDownloadError>(),
            Some(ClientDownloadError::ResourcePolicy(
                DownloadPolicyError::MemoryBudgetExceeded { .. }
            ))
        )
    })
}

#[tokio::test]
async fn prefetch_admits_only_configured_jobs_and_refills_after_completion() {
    use std::task::{Context, Poll};

    for concurrency in [1, 2, 4] {
        let (reference, body) = fixture(32);
        let (client, http) = client(192, concurrency, body, true).await;
        let lists: Vec<_> = (0..6)
            .map(|index| {
                let mut reference = reference.clone();
                reference.direct_path = Some(format!("/synthetic-{index}"));
                list(reference)
            })
            .collect();
        let route_gate = client.media_conn.write().await;
        let mut prefetch = Box::pin(client.prefetch_validated_for_test(&lists));
        let mut context = Context::from_waker(futures::task::noop_waker_ref());
        assert!(matches!(
            prefetch.as_mut().poll(&mut context),
            Poll::Pending
        ));
        let budget = client.cache_config.app_state_downloads.budget();
        assert_eq!(budget.used(), concurrency * 32);
        assert_eq!(http.calls.load(Ordering::SeqCst), 0);
        drop(prefetch);
        assert_eq!(budget.used(), 0);
        drop(route_gate);

        let blobs = client.prefetch_validated_for_test(&lists).await;
        assert_eq!(blobs.len(), lists.len());
        for blob in blobs.values() {
            assert_eq!(blob.as_ref().unwrap().as_ref(), &[7; 32]);
        }
        assert_eq!(budget.used(), 192);
        assert_eq!(http.calls.load(Ordering::SeqCst), 6);
        drop(blobs);
        assert_eq!(budget.used(), 0);
    }
}

#[tokio::test]
async fn batch_sum_is_bounded_without_waiting_for_its_own_results() {
    for concurrency in [1, 4] {
        let (reference, body) = fixture(32);
        let (client, _) = client(64, concurrency, body, true).await;
        let lists: Vec<_> = (0..4)
            .map(|i| {
                let mut reference = reference.clone();
                reference.direct_path = Some(format!("/synthetic-{i}"));
                list(reference)
            })
            .collect();
        let blobs = tokio::time::timeout(
            Duration::from_secs(5),
            client.prefetch_validated_for_test(&lists),
        )
        .await
        .unwrap();
        let resolve = external_blob_resolver(&blobs);
        let mut successes = 0;
        for pl in &lists {
            match resolve(pl.snapshot_ref.as_ref().unwrap()) {
                Ok(bytes) => {
                    assert_eq!(bytes.as_ref(), &[7; 32]);
                    successes += 1;
                }
                Err(error) => assert!(is_memory_error(&error), "{error:?}"),
            }
        }
        assert_eq!(successes, 2);
        drop(resolve);
        drop(blobs);
        let retry = client.prefetch_validated_for_test(&lists[..1]).await;
        assert!(external_blob_resolver(&retry)(lists[0].snapshot_ref.as_ref().unwrap()).is_ok());
    }
}

#[tokio::test]
async fn completed_blobs_remain_charged_across_prefetch_batches() {
    let (reference, body) = fixture(32);
    let (client, _) = client(32, 4, body, true).await;
    let lists = [list(reference.clone())];
    let first = client.prefetch_validated_for_test(&lists).await;
    assert!(external_blob_resolver(&first)(&reference).is_ok());
    let second = client.prefetch_validated_for_test(&lists).await;
    assert!(is_memory_error(
        &external_blob_resolver(&second)(&reference).unwrap_err()
    ));
    drop(first);
    let third = client.prefetch_validated_for_test(&lists).await;
    assert!(external_blob_resolver(&third)(&reference).is_ok());
}

#[tokio::test]
async fn snapshot_and_mutation_prefetch_support_buffered_and_streaming_http() {
    for streaming in [false, true] {
        let (snapshot, body) = fixture(32);
        let mut mutation = snapshot.clone();
        mutation.direct_path = Some("/synthetic-mutations".into());
        let mut patch_list = list(snapshot.clone());
        let mut patch = wa::SyncdPatch::default();
        patch.external_mutations = Some(mutation.clone()).into();
        patch_list.patches.push(patch);
        let (client, http) = client(64, 2, body, streaming).await;
        let blobs = client.prefetch_validated_for_test(&[patch_list]).await;
        assert_eq!(blobs.len(), 2);
        {
            let resolve = external_blob_resolver(&blobs);
            assert_eq!(resolve(&snapshot).unwrap().as_ref(), &[7; 32]);
            assert_eq!(resolve(&mutation).unwrap().as_ref(), &[7; 32]);
        }
        assert_eq!(http.calls.load(Ordering::SeqCst), 2);
        assert_eq!(client.cache_config.app_state_downloads.budget().used(), 64);
        drop(blobs);
        assert_eq!(client.cache_config.app_state_downloads.budget().used(), 0);
    }
}

#[tokio::test]
async fn oversized_declared_blob_fails_before_http_with_either_adapter() {
    for streaming in [true, false] {
        let (reference, body) = fixture(32);
        let (client, http) = client(31, 1, body, streaming).await;
        let blobs = client
            .prefetch_validated_for_test(&[list(reference.clone())])
            .await;
        let error = external_blob_resolver(&blobs)(&reference).unwrap_err();
        assert!(error_sources(&error).any(|cause| matches!(
            cause.downcast_ref::<ClientDownloadError>(),
            Some(ClientDownloadError::ResourcePolicy(_))
        )));
        assert_eq!(http.calls.load(Ordering::SeqCst), 0);
        let processor = client.get_app_state_processor();
        let resolve = external_blob_resolver(&blobs);
        let error = processor
            .process_parsed_patch_list(
                list(reference),
                &resolve,
                wacore::appstate::MacValidation::Enabled,
            )
            .await
            .expect_err("resource failure must reach the processor");
        assert!(error_sources(&error).any(|cause| matches!(
            cause.downcast_ref::<ClientDownloadError>(),
            Some(ClientDownloadError::ResourcePolicy(_))
        )));
        assert!(
            client
                .persistence_manager
                .backend()
                .get_version(WAPatchName::Regular.as_str())
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn unknown_and_underreported_lengths_cannot_bypass_memory_budget() {
    for declared in [None, Some(1)] {
        let (mut reference, body) = fixture(32);
        reference.file_size_bytes = declared;
        let (client, _) = client(16, 1, body, true).await;
        let blobs = client
            .prefetch_validated_for_test(&[list(reference.clone())])
            .await;
        assert!(is_memory_error(
            &external_blob_resolver(&blobs)(&reference).unwrap_err()
        ));
    }
}

#[tokio::test]
async fn cryptographic_failure_is_preserved_and_releases_capacity() {
    let (mut reference, body) = fixture(32);
    let (client, _) = client(32, 1, body, true).await;
    let valid = reference.clone();
    reference.file_sha256 = Some(vec![0; 32]);
    let blobs = client
        .prefetch_validated_for_test(&[list(reference.clone())])
        .await;
    let error = external_blob_resolver(&blobs)(&reference).unwrap_err();
    assert!(
        error_sources(&error).any(|cause| cause.is::<MediaDecryptionError>()),
        "{error:?}"
    );
    let retry = client
        .prefetch_validated_for_test(&[list(valid.clone())])
        .await;
    assert!(external_blob_resolver(&retry)(&valid).is_ok());
}

#[tokio::test]
async fn failover_reuses_capacity_without_spending_a_second_body_budget() {
    let (reference, body) = fixture(32);
    let (client, http) = client(32, 1, body, true).await;
    http.corrupt_first.store(true, Ordering::SeqCst);
    client
        .media_conn
        .write()
        .await
        .as_mut()
        .unwrap()
        .hosts
        .push(crate::mediaconn::MediaConnHost::new(
            "fallback.example.com".into(),
        ));
    let blobs = client
        .prefetch_validated_for_test(&[list(reference.clone())])
        .await;
    assert_eq!(
        external_blob_resolver(&blobs)(&reference).unwrap().as_ref(),
        &[7; 32]
    );
    assert_eq!(http.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn zero_budget_allows_empty_verified_blob_and_deduplicates_paths() {
    let (reference, body) = fixture(0);
    let (client, http) = client(0, 4, body, true).await;
    let blobs = client
        .prefetch_validated_for_test(&[list(reference.clone()), list(reference.clone())])
        .await;
    assert!(
        external_blob_resolver(&blobs)(&reference)
            .unwrap()
            .is_empty()
    );
    assert_eq!(blobs.len(), 1);
    assert_eq!(http.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cancelling_active_prefetch_stops_io_and_releases_its_reservation() {
    use std::future::Future;
    use std::io::Read;
    use std::pin::Pin;
    use std::sync::mpsc;
    use wacore::runtime::{AbortHandle, Runtime};

    struct ObservedRuntime(mpsc::Sender<()>);
    #[async_trait::async_trait]
    impl Runtime for ObservedRuntime {
        #[cfg(not(target_arch = "wasm32"))]
        fn try_spawn_detached(&self, future: wacore::runtime::BoxFuture<'static, ()>) -> bool {
            self.spawn_detached(future);
            true
        }
        fn yield_now(&self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
            crate::TokioRuntime.yield_now()
        }
        fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send>>) -> AbortHandle {
            crate::TokioRuntime.spawn(future)
        }
        fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            crate::TokioRuntime.sleep(duration)
        }
        fn spawn_blocking(
            &self,
            job: Box<dyn FnOnce() + Send>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let finished = self.0.clone();
            crate::TokioRuntime.spawn_blocking(Box::new(move || {
                job();
                let _ = finished.send(());
            }))
        }
    }
    struct GatedBody {
        body: Cursor<Vec<u8>>,
        reads: Arc<AtomicUsize>,
        started: mpsc::Sender<()>,
        resume: mpsc::Receiver<()>,
    }
    impl Read for GatedBody {
        fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
            if self.reads.fetch_add(1, Ordering::SeqCst) == 1 {
                self.started.send(()).unwrap();
                self.resume.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            self.body.read(output)
        }
    }
    struct GatedHttp(std::sync::Mutex<Option<GatedBody>>);
    #[async_trait::async_trait]
    impl HttpClient for GatedHttp {
        async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, crate::http::HttpError> {
            unreachable!()
        }
        fn supports_streaming(&self) -> bool {
            true
        }
        fn execute_streaming(
            &self,
            _: HttpRequest,
        ) -> Result<StreamingHttpResponse, crate::http::HttpError> {
            Ok(StreamingHttpResponse::new(
                200,
                Box::new(self.0.lock().unwrap().take().unwrap()),
            ))
        }
    }

    let (reference, body) = fixture(32 * 1024);
    let (started_tx, started_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let reads = Arc::new(AtomicUsize::new(0));
    let http = Arc::new(GatedHttp(std::sync::Mutex::new(Some(GatedBody {
        body: Cursor::new(body),
        reads: reads.clone(),
        started: started_tx,
        resume: resume_rx,
    }))));
    let config = CacheConfig {
        app_state_downloads: crate::AppStateDownloadConfig::new(
            32 * 1024,
            std::num::NonZeroUsize::MIN,
        ),
        ..Default::default()
    };
    let client = crate::test_utils::create_test_client_with_config_and_runtime(
        "cancel-blob-memory",
        http,
        config,
        Arc::new(ObservedRuntime(finished_tx)),
    )
    .await;
    *client.media_conn.write().await = Some(crate::mediaconn::MediaConn {
        auth: "synthetic".into(),
        ttl: 3600,
        auth_ttl: None,
        hosts: vec![crate::mediaconn::MediaConnHost::new(
            "cdn.example.com".into(),
        )],
        fetched_at: wacore::time::Instant::now(),
    });
    // Initialization may use the worker before this download is submitted.
    while finished_rx.try_recv().is_ok() {}
    let task_client = client.clone();
    let task = tokio::spawn(async move {
        task_client
            .prefetch_validated_for_test(&[list(reference)])
            .await
    });
    tokio::task::spawn_blocking(move || started_rx.recv_timeout(Duration::from_secs(5)).unwrap())
        .await
        .unwrap();
    assert_eq!(
        client.cache_config.app_state_downloads.budget().used(),
        32 * 1024
    );
    task.abort();
    assert!(matches!(task.await, Err(error) if error.is_cancelled()));
    resume_tx.send(()).unwrap();
    tokio::task::spawn_blocking(move || finished_rx.recv_timeout(Duration::from_secs(5)).unwrap())
        .await
        .unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    assert_eq!(client.cache_config.app_state_downloads.budget().used(), 0);
}

#[test]
fn blob_budget_is_lazy_and_shared_between_callers() {
    let policy = AppStateDownloads::new(crate::AppStateDownloadConfig::default());
    assert!(policy.budget.get().is_none());
    let first = policy.budget();
    assert!(std::ptr::eq(first, policy.budget()));
    assert_eq!(first.used(), 0);
}

struct RoutedBlobHttp {
    routes: std::sync::Mutex<Vec<(String, Vec<u8>)>>,
}

#[async_trait::async_trait]
impl HttpClient for RoutedBlobHttp {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, crate::http::HttpError> {
        let routes = self.routes.lock().unwrap();
        let (_, body) = routes
            .iter()
            .find(|(marker, _)| request.url.contains(marker.as_str()))
            .expect("route for synthetic snapshot download");
        Ok(HttpResponse::new(200, body.clone()))
    }
}

#[allow(
    clippy::disallowed_methods,
    reason = "encode synthetic snapshot and blob reference"
)]
fn signed_snapshot_fixture(
    name: WAPatchName,
    key_id: &[u8],
    signing_key_data: [u8; 32],
    version: u64,
) -> (wa::ExternalBlobReference, Vec<u8>) {
    use wacore::appstate::hash::HashState;
    use waproto::protobuf::Message as _;

    let keys = wacore::appstate::keys::expand_app_state_keys(&signing_key_data);
    let state = HashState {
        version,
        ..Default::default()
    };
    let mut snapshot = wa::SyncdSnapshot::default();
    snapshot.version.get_or_insert_default().version = Some(version);
    snapshot.key_id.get_or_insert_default().id = Some(key_id.to_vec());
    snapshot.mac = Some(state.generate_snapshot_mac(name.as_str(), keys.snapshot_mac.as_bytes()));
    let (mut reference, body) = encrypt_snapshot_fixture(&snapshot.encode_to_vec());
    reference.direct_path = Some(format!("/blob-{}", name.as_str()));
    (reference, body)
}

/// A snapshot signed under one key set and checked against another stored
/// key set refuses with the typed integrity error. Both fixtures are
/// internally valid, so no bytes are altered to produce the refusal. The
/// batched round must strand only that collection, apply the valid sibling
/// in the same round, and accept a correctly signed snapshot afterwards.
#[tokio::test]
#[allow(
    clippy::disallowed_methods,
    reason = "encode synthetic snapshots and blob references"
)]
async fn batched_snapshot_integrity_failure_strands_only_its_collection() {
    use wacore::appstate::hash::HashState;
    use wacore::store::traits::AppStateSyncKey;
    use waproto::protobuf::Message as _;

    let backend = Arc::new(wacore::store::InMemoryBackend::new());
    let (high_ref, high_body) =
        signed_snapshot_fixture(WAPatchName::RegularHigh, b"high-key", [9; 32], 11);
    let (low_ref, low_body) =
        signed_snapshot_fixture(WAPatchName::RegularLow, b"low-key", [7; 32], 12);
    let http = Arc::new(RoutedBlobHttp {
        routes: std::sync::Mutex::new(vec![
            ("/blob-regular_high".into(), high_body),
            ("/blob-regular_low".into(), low_body),
        ]),
    });
    let (client, transport) = crate::test_utils::create_iq_test_client_with_http(
        backend.clone(),
        Arc::new(crate::runtime_impl::TokioRuntime),
        CacheConfig::default(),
        http.clone(),
    )
    .await;
    crate::test_utils::authenticate_iq_test_client(&client);
    seed_media_conn(&client).await;
    let backend = client.persistence_manager.backend();
    // The stored key for the high snapshot differs from its signing key, so
    // validation at that boundary refuses it. The low key matches.
    for (key_id, key_data) in [
        (b"high-key".as_slice(), [8; 32]),
        (b"low-key".as_slice(), [7; 32]),
    ] {
        backend
            .set_sync_key(
                &crate::AppStateKeyId::from_vec(key_id.to_vec()),
                AppStateSyncKey {
                    key_data: crate::AppStateKeyData::from_vec(key_data.to_vec()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    backend
        .set_version(
            WAPatchName::RegularHigh.as_str(),
            HashState {
                version: 3,
                hash: wacore::appstate::hash::AppStateLtHash::from_bytes([7; 128]),
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    async fn answer_sync(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        frame: usize,
        collections: &[(WAPatchName, Vec<u8>)],
    ) {
        let request = crate::test_utils::decode_sent_iq(transport, frame).await;
        let id = request.get().attrs().optional_string("id").unwrap();
        let children: Vec<_> = collections
            .iter()
            .map(|(name, reference)| {
                NodeBuilder::new("collection")
                    .attr("name", name.as_str())
                    .children([NodeBuilder::new("snapshot")
                        .bytes(reference.clone())
                        .build()])
                    .build()
            })
            .collect();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", id.as_ref())
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("sync").children(children).build()])
            .build();
        crate::test_utils::answer_iq(client, &id, &response).await;
    }

    // The refused collection answers first, so applying the valid sibling
    // proves the round continued past it.
    let mut outcome = BatchedSyncOutcome::default();
    let round = Box::pin(client.sync_collections_batched_inner(
        vec![WAPatchName::RegularHigh, WAPatchName::RegularLow],
        client.sync_scope(None),
        Default::default(),
        &mut outcome,
        None,
        false,
    ));
    let first_page = [
        (WAPatchName::RegularHigh, high_ref.encode_to_vec()),
        (WAPatchName::RegularLow, low_ref.encode_to_vec()),
    ];
    let answered = answer_sync(&client, &transport, 0, &first_page);
    let (round, ()) = tokio::join!(round, answered);
    round.unwrap();
    assert_eq!(outcome.fatal, [WAPatchName::RegularHigh]);
    assert_eq!(outcome.synced, [WAPatchName::RegularLow]);
    assert!(outcome.retryable.is_empty() && outcome.skipped.is_empty());
    let held_high = backend
        .get_version(WAPatchName::RegularHigh.as_str())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(held_high.version, 3);
    assert_eq!(held_high.hash, [7; 128]);
    assert_eq!(
        backend
            .get_version(WAPatchName::RegularLow.as_str())
            .await
            .unwrap()
            .unwrap()
            .version,
        12
    );

    // A correctly signed snapshot for the stranded collection applies on
    // the next round, from the state the refusal left intact.
    // A fresh key id, not the old one with new data: expanded keys are
    // cached by id for the life of the processor, and a real rotation
    // arrives under a new id.
    let (high_ref_v12, high_body_v12) =
        signed_snapshot_fixture(WAPatchName::RegularHigh, b"high-key-2", [9; 32], 12);
    {
        let mut routes = http.routes.lock().unwrap();
        routes[0].1 = high_body_v12;
    }
    backend
        .set_sync_key(
            &crate::AppStateKeyId::from_vec(b"high-key-2".to_vec()),
            AppStateSyncKey {
                key_data: crate::AppStateKeyData::from_vec(vec![9; 32]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let mut outcome = BatchedSyncOutcome::default();
    let round = Box::pin(client.sync_collections_batched_inner(
        vec![WAPatchName::RegularHigh],
        client.sync_scope(None),
        Default::default(),
        &mut outcome,
        None,
        false,
    ));
    let second_page = [(WAPatchName::RegularHigh, high_ref_v12.encode_to_vec())];
    let answered = answer_sync(&client, &transport, 1, &second_page);
    let (round, ()) = tokio::join!(round, answered);
    round.unwrap();
    assert_eq!(outcome.synced, [WAPatchName::RegularHigh]);
    assert!(outcome.fatal.is_empty());

    // A fresh client over the same backend sees both committed versions.
    let (client, _transport) = crate::test_utils::create_iq_test_client_with_http(
        backend.clone(),
        Arc::new(crate::runtime_impl::TokioRuntime),
        CacheConfig::default(),
        http,
    )
    .await;
    let backend = client.persistence_manager.backend();
    assert_eq!(
        backend
            .get_version(WAPatchName::RegularHigh.as_str())
            .await
            .unwrap()
            .unwrap()
            .version,
        12
    );
    assert_eq!(
        backend
            .get_version(WAPatchName::RegularLow.as_str())
            .await
            .unwrap()
            .unwrap()
            .version,
        12
    );
}

/// The peer escalation awaits the network, so it must run after the
/// assignments operation guard is released. With the escalation parked on
/// its first unanswered IQ, an independent assignments writer still
/// enters. The round is aborted there because answering the peer session
/// fetch is not what this test is about.
#[tokio::test]
#[allow(
    clippy::disallowed_methods,
    reason = "encode synthetic snapshots and blob references"
)]
async fn blocked_snapshot_recovery_releases_the_assignments_operation() {
    use wacore::appstate::hash::HashState;
    use wacore::store::traits::AppStateSyncKey;
    use waproto::protobuf::Message as _;

    let backend = Arc::new(wacore::store::InMemoryBackend::new());
    let (high_ref, high_body) =
        signed_snapshot_fixture(WAPatchName::RegularHigh, b"high-key", [9; 32], 11);
    let (low_ref, low_body) =
        signed_snapshot_fixture(WAPatchName::RegularLow, b"low-key", [7; 32], 12);
    let http = Arc::new(RoutedBlobHttp {
        routes: std::sync::Mutex::new(vec![
            ("/blob-regular_high".into(), high_body),
            ("/blob-regular_low".into(), low_body),
        ]),
    });
    let runtime = crate::test_utils::GatedSleepRuntime::new();
    let (client, transport) = crate::test_utils::create_iq_test_client_with_http(
        backend.clone(),
        runtime,
        CacheConfig::default(),
        http,
    )
    .await;
    crate::test_utils::authenticate_iq_test_client(&client);
    client.set_connected_for_test(true);
    // A fictitious device id gives the escalation a peer target. No peer
    // session is seeded, so its session fetch stays unanswered below.
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(
            "12025550100:2@s.whatsapp.net".parse().unwrap(),
        )))
        .await;
    seed_media_conn(&client).await;
    let backend = client.persistence_manager.backend();
    for (key_id, key_data) in [
        (b"high-key".as_slice(), [8; 32]),
        (b"low-key".as_slice(), [7; 32]),
    ] {
        backend
            .set_sync_key(
                &crate::AppStateKeyId::from_vec(key_id.to_vec()),
                AppStateSyncKey {
                    key_data: crate::AppStateKeyData::from_vec(key_data.to_vec()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    backend
        .set_version(
            WAPatchName::RegularHigh.as_str(),
            HashState {
                version: 3,
                hash: wacore::appstate::hash::AppStateLtHash::from_bytes([7; 128]),
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let scope = client.sync_scope(None);
    let round_client = Arc::clone(&client);
    let round = tokio::spawn(async move {
        let mut outcome = BatchedSyncOutcome::default();
        round_client
            .sync_collections_batched_inner(
                vec![
                    WAPatchName::RegularHigh,
                    WAPatchName::RegularLow,
                    WAPatchName::Regular,
                ],
                scope,
                Default::default(),
                &mut outcome,
                None,
                true,
            )
            .await
    });

    let request = crate::test_utils::decode_sent_iq(&transport, 0).await;
    let id = request.get().attrs().optional_string("id").unwrap();
    let response = NodeBuilder::new("iq")
        .attr("type", "result")
        .attr("id", id.as_ref())
        .attr("from", "s.whatsapp.net")
        .children([NodeBuilder::new("sync")
            .children([
                NodeBuilder::new("collection")
                    .attr("name", WAPatchName::RegularHigh.as_str())
                    .children([NodeBuilder::new("snapshot")
                        .bytes(high_ref.encode_to_vec())
                        .build()])
                    .build(),
                NodeBuilder::new("collection")
                    .attr("name", WAPatchName::RegularLow.as_str())
                    .children([NodeBuilder::new("snapshot")
                        .bytes(low_ref.encode_to_vec())
                        .build()])
                    .build(),
                NodeBuilder::new("collection")
                    .attr("name", WAPatchName::Regular.as_str())
                    .attr("version", 0)
                    .build(),
            ])
            .build()])
        .build();
    crate::test_utils::answer_iq(&client, &id, &response).await;

    // The second frame is the peer session fetch the escalation is parked
    // on. Reaching it proves the round already passed dispatch.
    crate::test_utils::poll_until("the peer recovery frame", || transport.sent().len() >= 2).await;
    let writer = tokio::time::timeout(
        Duration::from_secs(2),
        client.chat_assignments().begin_operation(),
    )
    .await;
    let writer = writer.expect("assignments writer must enter while peer recovery is blocked");
    client.chat_assignments().end_operation().await;
    drop(writer);

    round.abort();
    let _ = round.await;

    assert_eq!(
        backend
            .get_version(WAPatchName::RegularLow.as_str())
            .await
            .unwrap()
            .unwrap()
            .version,
        12
    );
    let held_high = backend
        .get_version(WAPatchName::RegularHigh.as_str())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(held_high.version, 3);
    assert_eq!(held_high.hash, [7; 128]);
}
