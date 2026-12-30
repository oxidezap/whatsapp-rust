//! Private state controls complement the real public factory tests.
use super::*;
use crate::ConnectAdmission;

struct Wait;
impl ConnectAdmission for Wait {
    fn delay(&self) -> Duration {
        Duration::from_secs(900)
    }
}

async fn client() -> Arc<Client> {
    client_with_policy(Wait).await
}

#[cfg(all(
    target_pointer_width = "64",
    not(feature = "mobile-core"),
    not(feature = "tracing")
))]
#[tokio::test]
async fn pending_web_connect_stays_below_six_kib() {
    let client = client().await;
    let attempt = client.connect_boxed();
    let bytes = size_of_val(&*attempt);
    // Wrapping join! in an async block retained both the captures and the join state.
    assert!(
        bytes <= 6 * 1024,
        "pending connection retains {bytes} bytes"
    );
}

async fn client_with_policy(policy: impl ConnectAdmission + 'static) -> Arc<Client> {
    Client::builder()
        .with_runtime(crate::runtime_impl::TokioRuntime)
        .with_persistence_manager(Arc::new(
            PersistenceManager::new(Arc::new(wacore::store::in_memory::InMemoryBackend::new()))
                .await
                .unwrap(),
        ))
        .with_http_client(crate::test_utils::MockHttpClient)
        .with_transport_factory(crate::transport::mock::MockTransportFactory::new())
        .with_connect_admission(policy)
        .build()
        .await
        .unwrap()
        .into_client()
}

struct Extend(Arc<AtomicUsize>);
impl ConnectAdmission for Extend {
    fn delay(&self) -> Duration {
        Duration::ZERO
    }
    fn recheck(&self) -> Duration {
        self.0.fetch_add(1, Ordering::SeqCst);
        Duration::from_secs(900)
    }
}

#[tokio::test(start_paused = true)]
async fn admission_extension_retains_timer_on_unrelated_wakes_and_cancels_on_stop() {
    let checks = Arc::new(AtomicUsize::new(0));
    let client = client_with_policy(Extend(checks.clone())).await;
    client.set_reconnect_errors_for_test(5, Ordering::Relaxed);
    client.set_backoff_penalty_for_test(true, Ordering::Relaxed);
    let runner = client.clone();
    let run = tokio::spawn(async move { runner.run().await });
    crate::test_utils::wait_for_notifier_listeners(&client.session_state_notifier, 1).await;
    for _ in 0..2 {
        tokio::time::advance(Duration::from_secs(300)).await;
        client.notify_connection_shutdown();
        client.notify_session_state();
        tokio::task::yield_now().await;
        crate::test_utils::wait_for_notifier_listeners(&client.session_state_notifier, 1).await;
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        assert!(!client.connection_attempt_active(Ordering::Relaxed));
        assert_eq!(client.stats().reconnects, 0);
        assert_eq!(client.stats().reconnect_errors, 5);
        assert!(client.backoff_penalty_pending(Ordering::Relaxed));
    }
    tokio::time::advance(Duration::from_secs(300)).await;
    tokio::task::yield_now().await;
    assert_eq!(
        checks.load(Ordering::SeqCst),
        2,
        "wakes must not restart the timer"
    );
    client.stop_supervision_loop();
    assert!(matches!(run.await.unwrap(), RunCompletionReason::Stopped));
    assert_eq!(client.stats().reconnects, 0);
    assert_eq!(client.stats().reconnect_errors, 5);
    let _ = client.shutdown().await;
}

#[tokio::test]
async fn admission_stop_preserves_stopped_reason() {
    let client = client().await;
    let runner = client.clone();
    let run = tokio::spawn(async move { runner.run().await });
    crate::test_utils::wait_for_notifier_listeners(&client.session_state_notifier, 1).await;
    client.stop_supervision_loop();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(1), run)
            .await
            .unwrap()
            .unwrap(),
        RunCompletionReason::Stopped
    ));
    assert_eq!(client.stats().reconnects, 0);
    assert_eq!(client.stats().reconnect_errors, 0);
    let _ = client.shutdown().await;
}

#[tokio::test]
async fn admission_ignores_unrelated_wakes_and_preserves_generation_penalty() {
    let client = client().await;
    // A rate-limit penalty and old generation must not be erased by waiting.
    client.set_reconnect_errors_for_test(5, Ordering::Relaxed);
    client.set_backoff_penalty_for_test(true, Ordering::Relaxed);
    let generation = client.connection_generation.load(Ordering::SeqCst);
    let runner = client.clone();
    let run = tokio::spawn(async move { runner.run().await });
    crate::test_utils::wait_for_notifier_listeners(&client.session_state_notifier, 1).await;
    for _ in 0..3 {
        client.notify_connection_shutdown();
        client.notify_session_state();
        // Wait until the prior listener was consumed and a fresh one registered.
        tokio::task::yield_now().await;
        crate::test_utils::wait_for_notifier_listeners(&client.session_state_notifier, 1).await;
        assert!(!client.connection_attempt_active(Ordering::Relaxed));
        assert_eq!(client.stats().reconnects, 0);
        assert_eq!(client.stats().reconnect_errors, 5);
        assert!(client.backoff_penalty_pending(Ordering::Relaxed));
        assert_eq!(
            client.connection_generation.load(Ordering::SeqCst),
            generation
        );
    }
    client.signal_shutdown_sync();
    assert!(matches!(
        run.await.unwrap(),
        RunCompletionReason::ShutdownRequested
    ));
    // Repeated terminal cleanup still retires generations; no admission can
    // publish a socket or revive readiness during/after either invocation.
    for expected in [generation + 1, generation + 2] {
        let report = client.shutdown().await;
        assert!(report.device.is_ok());
        assert_eq!(
            client.connection_generation.load(Ordering::SeqCst),
            expected
        );
        client.resume();
        assert!(matches!(
            client.run().await,
            RunCompletionReason::ShutdownRequested
        ));
        assert!(!client.is_socket_ready());
        assert!(!client.is_session_ready());
    }
}
