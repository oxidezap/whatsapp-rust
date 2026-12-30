use super::*;

#[tokio::test(start_paused = true)]
async fn first_qr_releases_the_rotation_task_between_logins() -> Result<()> {
    for _ in 0..2 {
        Pairing::prepare(1)
            .await?
            .first_qr()
            .await?
            .shutdown()
            .await?;
    }
    Ok(())
}

#[cfg(feature = "sqlite-storage")]
#[tokio::test]
async fn overlapping_sqlite_waves_can_reuse_device_ids() -> Result<()> {
    use crate::store::DeviceStore;

    let first = wave_database().await?;
    let second = wave_database().await?;
    let account = Account::prepare(1, Arc::new(first.store(1))).await?;
    assert!(first.store(1).exists().await?);
    assert!(!second.store(1).exists().await?);
    Account::prepare(1, Arc::new(second.store(1))).await?;
    drop(first);
    account.connect().await?.session.shutdown().await?;
    assert_eq!(
        second
            .store(1)
            .load()
            .await?
            .expect("paired device")
            .login_counter,
        0
    );
    Ok(())
}

#[tokio::test]
async fn paired_startup_does_not_probe_device_or_phone_sessions() -> Result<()> {
    let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
    let (devices, existence_checks) = async_channel::unbounded();
    let (sessions, phone_checks) = async_channel::unbounded();
    probe.gate_method = "exists";
    probe.entered = Some(devices);
    probe.second_gate_method = "has_session";
    probe.second_entered = Some(sessions);
    let probe = Arc::new(probe);
    let address = Jid::lid("100000000000001").to_protocol_address();
    probe
        .backend
        .put_session(address.as_str(), b"existing")
        .await?;
    for cycle in 1..=2 {
        let mut account = Account::prepare(1, probe.backend.clone()).await?;
        account.backend = probe.clone();
        let sample = account.connect().await?;
        let session = sample.session;
        wait_for_startup_tasks(&session.client).await?;
        assert_eq!(session.wire.active.load(Ordering::Relaxed), 1);
        assert_eq!(
            session
                .client
                .persistence_manager
                .get_device_snapshot()
                .login_counter,
            cycle
        );
        assert!(sample.started <= sample.restored && sample.restored <= sample.built);
        assert!(sample.built <= sample.hello && sample.hello <= sample.success);
        assert!(sample.success <= sample.active && sample.active <= sample.ready);
        session.shutdown().await?;
        assert_eq!(
            probe
                .backend
                .get_session(address.as_str())
                .await?
                .as_deref(),
            Some(b"existing".as_slice())
        );
    }
    assert_eq!((existence_checks.len(), phone_checks.len()), (0, 0));
    Ok(())
}

#[tokio::test]
async fn ready_client_waits_for_late_startup_children_before_teardown() -> Result<()> {
    let backend = BackendFixture::memory();
    let session = Session::connect(backend.backend()).await?;
    session.finish_offline(0).await?;
    {
        let parent = session.client.bench_startup.begin();
        let mut settled = Box::pin(wait_for_startup_tasks(&session.client));
        ensure!(session.client.is_session_ready());
        ensure!(futures::poll!(settled.as_mut()).is_pending());
        let child = parent.child();
        drop(parent);
        ensure!(futures::poll!(settled.as_mut()).is_pending());
        drop(child);
        settled.await?;
    }
    session.shutdown().await?;
    backend.cleanup()?;
    Ok(())
}

#[cfg(feature = "sqlite-storage")]
#[tokio::test(start_paused = true)]
async fn sqlite_first_dm_flush_owns_the_record_after_the_coalescing_window() -> Result<()> {
    sqlite_first_dm_with_pause(async {
        tokio::time::sleep(Duration::from_millis(100)).await;
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn prepared_activity_joins_passive_startup_but_preserves_offline_drain() -> Result<()> {
    #[cfg(feature = "sqlite-storage")]
    let backends = [BackendFixture::memory(), BackendFixture::sqlite().await?];
    #[cfg(not(feature = "sqlite-storage"))]
    let backends = [BackendFixture::memory()];
    for backend in backends {
        let session = Session::connect(backend.backend()).await?;
        let activity = session.prepare_activity().await?;
        ensure!(session.client.bench_startup.pending_before_offline() == 0);
        ensure!(session.client.bench_startup.pending() > 0);
        ensure!(
            !session
                .client
                .offline_sync_completed
                .load(Ordering::Acquire)
        );
        session.receive_activity(activity).await?;
        ensure!(session.client.bench_startup.pending() == 0);
        ensure!(session.delivery_receipts() == MESSAGES);
        session.prepare_maintenance_sample().await?;
        ensure!(!session.client.signal_flush_worker_armed());
        session.maintenance().await?;
        ensure!(!session.client.signal_flush_worker_armed());
        let sample = session.prepare_maintenance_passes().await?;
        session.maintenance_passes(4).await?;
        session.finish_maintenance_passes(sample).await?;
        session.shutdown().await?;
        backend.cleanup()?;
    }
    Ok(())
}

fn wire() -> Wire {
    let (server_tx, server_rx) = async_channel::bounded(1);
    Wire {
        peer: None,
        state: Mutex::new(State::Hello),
        server_tx,
        server_rx,
        active: AtomicUsize::new(0),
        pongs: AtomicUsize::new(0),
        initialization_iqs: AtomicUsize::new(0),
        delivery_receipts: Mutex::new([false; MESSAGES]),
        max_batch_frames: AtomicUsize::new(0),
        outgoing_capture: None,
    }
}

fn count(wire: &Wire) -> usize {
    wire.delivery_receipts
        .lock()
        .unwrap()
        .iter()
        .filter(|seen| **seen)
        .count()
}

#[test]
fn duplicate_receipts_cannot_replace_a_missing_delivery() {
    let wire = wire();
    for index in 0..MESSAGES - 1 {
        let receipt = NodeBuilder::new("receipt")
            .attr("id", format!("IDLE-{index}"))
            .build();
        wire.observe_delivery_receipt(&receipt.as_node_ref());
        wire.observe_delivery_receipt(&receipt.as_node_ref());
    }
    assert_eq!(count(&wire), MESSAGES - 1);
    wire.observe_delivery_receipt(
        &NodeBuilder::new("receipt")
            .attr("id", format!("IDLE-{}", MESSAGES - 1))
            .build()
            .as_node_ref(),
    );
    assert_eq!(count(&wire), MESSAGES);
}

#[test]
fn aggregate_receipt_counts_root_and_list_ids_once() {
    let wire = wire();
    wire.observe_delivery_receipt(
        &NodeBuilder::new("receipt")
            .attr("id", "IDLE-0")
            .attr("type", "inactive")
            .children([NodeBuilder::new("list")
                .children([
                    NodeBuilder::new("item").attr("id", "IDLE-1").build(),
                    NodeBuilder::new("item").attr("id", "IDLE-1").build(),
                    NodeBuilder::new("item").attr("id", "IDLE-2").build(),
                ])
                .build()])
            .build()
            .as_node_ref(),
    );
    assert_eq!(count(&wire), 3);
}

#[test]
fn read_retry_and_ack_do_not_count_as_delivery() {
    let wire = wire();
    for kind in ["read", "retry"] {
        wire.observe_delivery_receipt(
            &NodeBuilder::new("receipt")
                .attr("id", "IDLE-0")
                .attr("type", kind)
                .children([NodeBuilder::new("list")
                    .children([NodeBuilder::new("item").attr("id", "IDLE-1").build()])
                    .build()])
                .build()
                .as_node_ref(),
        );
    }
    wire.observe_delivery_receipt(
        &NodeBuilder::new("ack")
            .attr("id", "IDLE-0")
            .build()
            .as_node_ref(),
    );
    assert_eq!(count(&wire), 0);
}

#[test]
fn unrelated_invalid_and_out_of_range_ids_do_not_count() {
    let wire = wire();
    let out_of_range = format!("IDLE-{MESSAGES}");
    for id in ["HISTORY-0", "IDLE-invalid", out_of_range.as_str(), "IDLE-"] {
        wire.observe_delivery_receipt(
            &NodeBuilder::new("receipt")
                .attr("id", id)
                .build()
                .as_node_ref(),
        );
    }
    wire.observe_delivery_receipt(&NodeBuilder::new("receipt").build().as_node_ref());
    assert_eq!(count(&wire), 0);
}
