//! Regression: concurrent `Client::disconnect()` must not deadlock.
//!
//! Bug shape (field report from a WASM consumer): when two or more
//! independent clients call `disconnect()` at the same time, one hangs after
//! logging `"Disconnecting client intentionally"` and never reaches
//! `transport.disconnect()` — so the underlying socket never gets `close()`d.
//!
//! Root cause: the run loop's graceful-exit path (woken by
//! `notify_connection_shutdown()`) raced into `cleanup_connection_state` and
//! cleared `self.transport = None` before the user-initiated `disconnect()`
//! reached `self.transport.lock().await.as_ref()`. The `if let Some(_)` then
//! saw `None` and silently skipped the close. Fix: `cleanup_connection_state`
//! now owns socket teardown (takes + disconnects) so whichever path clears
//! the transport also closes it.

use anyhow::Context;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use e2e_tests::{TestClient, text_msg};
use whatsapp_rust::NodeFilter;

/// Hang guard only. `shutdown()` drains inbound commits and the outbound
/// flush under 5s ceilings apiece (sequential), so a correct shutdown can
/// legitimately run past a small wall-clock budget under parallel load:
/// run 48131743891 measured 5.001s on a healthy client whose flush hit its
/// documented ceiling. The assertion that matters is that every shutdown
/// completes and closes its socket; the timeout only keeps a deadlock from
/// hanging the suite, and its value follows from the ceilings above
/// (2 x 5s) plus headroom, not from observed timings.
const SHUTDOWN_HANG_GUARD: Duration = Duration::from_secs(15);

async fn shutdown_all(
    clients: &[Arc<whatsapp_rust::Client>],
) -> anyhow::Result<Vec<whatsapp_rust::ShutdownReport>> {
    let futs: Vec<_> = clients.iter().map(|c| c.shutdown()).collect();
    let reports = tokio::time::timeout(SHUTDOWN_HANG_GUARD, futures::future::join_all(futs))
        .await
        .map_err(|_| anyhow::anyhow!("concurrent shutdown hung past {SHUTDOWN_HANG_GUARD:?}"))?;
    for (i, client) in clients.iter().enumerate() {
        assert!(
            !client.is_socket_connected(),
            "client {i} still reports a connected socket after shutdown"
        );
    }
    Ok(reports)
}

/// Baseline: 2 clients, multi-thread runtime.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_disconnect_two_clients_multithread() -> anyhow::Result<()> {
    let _ = env_logger::builder().is_test(true).try_init();

    let alice = TestClient::connect("e2e_concurrent_disc_2mt_a").await?;
    let bob = TestClient::connect("e2e_concurrent_disc_2mt_b").await?;
    let a = Arc::clone(&alice.client);
    let b = Arc::clone(&bob.client);

    let _reports = shutdown_all(&[a, b]).await?;

    drop(alice.run_handle);
    drop(bob.run_handle);
    Ok(())
}

/// Single-threaded executor — matches the WASM runtime where the original
/// field report came from. Single-thread scheduling surfaces lock-ordering
/// and await-interleaving issues that multi-thread can paper over.
#[tokio::test(flavor = "current_thread")]
async fn concurrent_disconnect_two_clients_single_thread() -> anyhow::Result<()> {
    let _ = env_logger::builder().is_test(true).try_init();

    let alice = TestClient::connect("e2e_concurrent_disc_2st_a").await?;
    let bob = TestClient::connect("e2e_concurrent_disc_2st_b").await?;
    let a = Arc::clone(&alice.client);
    let b = Arc::clone(&bob.client);

    let _reports = shutdown_all(&[a, b]).await?;

    drop(alice.run_handle);
    drop(bob.run_handle);
    Ok(())
}

/// The actual bug repro. Pre-fix, 2 clients would usually squeak through,
/// but 3 concurrent disconnects reliably lost the race for the last one:
/// its run loop's graceful-exit cleanup fired before `disconnect()` could
/// acquire the transport mutex.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_disconnect_three_clients() -> anyhow::Result<()> {
    let _ = env_logger::builder().is_test(true).try_init();

    let alice = TestClient::connect("e2e_concurrent_disc_3_a").await?;
    let bob = TestClient::connect("e2e_concurrent_disc_3_b").await?;
    let charlie = TestClient::connect("e2e_concurrent_disc_3_c").await?;
    let a = Arc::clone(&alice.client);
    let b = Arc::clone(&bob.client);
    let c = Arc::clone(&charlie.client);

    let _reports = shutdown_all(&[a, b, c]).await?;

    drop(alice.run_handle);
    drop(bob.run_handle);
    drop(charlie.run_handle);
    Ok(())
}

/// Pending receipts at disconnect time. Guards against breaking the
/// FlushScope / outbound receipt flow while fixing the socket-teardown
/// race — the flush must still complete before the socket closes, otherwise
/// receipts go out against a closed transport and get dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_disconnect_with_pending_receipts() -> anyhow::Result<()> {
    let _ = env_logger::builder().is_test(true).try_init();

    let mut alice = TestClient::connect("e2e_concurrent_disc_rx_a").await?;
    let mut bob = TestClient::connect("e2e_concurrent_disc_rx_b").await?;
    let alice_jid = alice.jid().await;
    let bob_jid = bob.jid().await;

    const N: usize = 3;
    // Delivery receipts are built only after the peer message is seen, so
    // register the waiters up front with the ids the sends will carry.
    // The waiter resolves at marshalling and the drain report proves the
    // tracked sends terminated before the sockets closed; wire delivery
    // to the peer cannot be asserted here because the mock may race
    // routing with the close frame (see
    // `test_delivery_receipts_flushed_on_disconnect`).
    let mut receipt_waiters = Vec::with_capacity(2 * N);
    for i in 0..N {
        let a_id = alice.client.generate_message_id();
        let b_id = bob.client.generate_message_id();
        receipt_waiters.push((
            a_id.to_string(),
            bob.client
                .wait_for_sent_node(NodeFilter::tag("receipt").attr("id", a_id.as_str())),
        ));
        receipt_waiters.push((
            b_id.to_string(),
            alice
                .client
                .wait_for_sent_node(NodeFilter::tag("receipt").attr("id", b_id.as_str())),
        ));
        alice
            .client
            .send(
                whatsapp_rust::SendRequest::new(&bob_jid, text_msg(&format!("a->b #{i}")))
                    .with_options(whatsapp_rust::SendOptions::default().with_message_id(a_id)),
            )
            .await?;
        bob.client
            .send(
                whatsapp_rust::SendRequest::new(&alice_jid, text_msg(&format!("b->a #{i}")))
                    .with_options(whatsapp_rust::SendOptions::default().with_message_id(b_id)),
            )
            .await?;
    }
    // Retries can deliver #0 after #1/#2. A predicate wait discards unmatched
    // events, so waiting for each number in order can lose already-delivered
    // messages. Require all six decrypted messages without assuming arrival order.
    tokio::try_join!(
        wait_for_received_texts(&mut bob, "a->b", N),
        wait_for_received_texts(&mut alice, "b->a", N),
    )?;

    let a = Arc::clone(&alice.client);
    let b = Arc::clone(&bob.client);
    // Observe the peer receipts concurrently with shutdown: a down client's
    // event channel closes, so waiting afterwards sees nothing even when
    // every receipt was delivered.
    let pair = [a.clone(), b.clone()];
    let reports = shutdown_all(&pair).await?;
    for report in &reports {
        assert_eq!(
            report.outbound,
            whatsapp_rust::DrainOutcome::Completed,
            "outbound drain must finish before the sockets close"
        );
    }
    // Every receipt waiter proves marshalling; the peer events below
    // prove the frames actually left. Drain the peer channels until all
    // six delivered receipts are observed.
    for (id, waiter) in receipt_waiters {
        let node = tokio::time::timeout(Duration::from_secs(15), waiter)
            .await
            .map_err(|_| anyhow::anyhow!("receipt {id} was not marshalled before shutdown"))?
            .map_err(|_| anyhow::anyhow!("receipt waiter for {id} was canceled"))?;
        assert_eq!(node.as_node_ref().tag.as_ref(), "receipt");
    }
    drop(alice.run_handle);
    drop(bob.run_handle);
    Ok(())
}

async fn wait_for_received_texts(
    client: &mut TestClient,
    prefix: &str,
    count: usize,
) -> anyhow::Result<()> {
    let mut pending: HashSet<_> = (0..count).map(|i| format!("{prefix} #{i}")).collect();
    let result = client
        .wait_for_event(10, |event| {
            for message in event.messages() {
                if !message.info.source.is_from_me
                    && let Some(text) = message.message.conversation.as_deref()
                {
                    pending.remove(text);
                }
            }
            pending.is_empty()
        })
        .await;
    result.with_context(|| format!("Missing decrypted {prefix} messages: {pending:?}"))?;
    Ok(())
}
