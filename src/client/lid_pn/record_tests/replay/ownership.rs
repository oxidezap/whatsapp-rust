use super::*;

async fn confirm(client: &Client, number: &str, rank: i64) {
    client
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            number,
            rank,
            LearningSource::Usync,
        ))
        .await;
}

#[tokio::test]
async fn partial_refresh_uses_the_newer_live_pair_for_notifications() {
    for failed in [PHONE, FIRST] {
        check_partial_refresh(failed).await;
    }
}

async fn check_partial_refresh(failed: &str) {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let writer = host.open().await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(FIRST, PHONE, -1))
        .await
        .unwrap();
    confirm(&client, PHONE, 3).await;
    host.store
        .fail_set_for_keys
        .lock()
        .unwrap()
        .push(failed.into());
    confirm(&writer, PHONE, 5).await;
    host.store.fail_set_for_keys.lock().unwrap().clear();
    let cache = &client.lid_pn_cache;
    assert_eq!(
        cache.get_entry_by_lid(FIRST).await.unwrap().created_at,
        if failed == FIRST { 3 } else { 5 }
    );
    cache.evict_contact_hash_for_tests(PHONE).await;
    {
        let guard = cache.lock_mutation().await;
        cache.remember_unresolved_phone(PHONE.into(), &guard).await;
    }
    assert_eq!(
        client
            .resolve_device_contact_hash(contact_notification_hash(PHONE))
            .await
            .as_deref(),
        Some(FIRST)
    );
    assert_eq!(
        client
            .confirmed_phone_entry(FIRST, PHONE)
            .await
            .unwrap()
            .unwrap()
            .created_at,
        5
    );
}

#[tokio::test]
async fn a_stale_startup_row_cannot_resurrect_a_retired_confirmation() {
    for rank in [1, 3] {
        check_stale_snapshot(rank).await;
    }
}

async fn check_stale_snapshot(rank: i64) {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let writer = host.open().await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(FIRST, PHONE, rank))
        .await
        .unwrap();
    confirm(&client, PHONE, 3).await;
    host.fail_read(Some(PHONE));
    confirm(&writer, OTHER, 4).await;
    host.fail_read(None);
    client.lid_pn_cache.evict_reverse_for_tests(FIRST).await;
    for _ in 0..2 {
        client.warm_up_lid_pn_cache().await.unwrap();
        assert!(
            client
                .confirmed_phone_entry(FIRST, PHONE)
                .await
                .unwrap()
                .is_none()
        );
        assert!(client.lid_pn_cache.get_current_lid(PHONE).await.is_none());
        assert!(client.lid_pn_cache.get_phone_number(FIRST).await.is_none());
    }
}

#[tokio::test]
async fn a_move_during_startup_must_survive_snapshot_repair() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let writer = host.open().await;
    confirm(&writer, PHONE, 3).await;
    client.lid_pn_cache.evict_reverse_for_tests(FIRST).await;
    host.slow_retirements.store(true, Ordering::Release);
    let old = LidPnEntry::with_timestamp(FIRST, PHONE, 1, LearningSource::Usync);
    let mut startup = std::pin::pin!(client.lid_pn_cache.warm_up([old]));
    assert!(futures::poll!(startup.as_mut()).is_pending());
    confirm(&writer, OTHER, 5).await;
    startup.await;
    assert_eq!(
        client.lid_pn_cache.get_phone_number(FIRST).await.as_deref(),
        Some(OTHER)
    );
}

#[tokio::test]
async fn a_shared_move_during_marker_reads_revokes_the_confirmation_and_picture() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let writer = host.open().await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(FIRST, PHONE, -1))
        .await
        .unwrap();
    confirm(&client, PHONE, 3).await;
    confirm(&writer, PHONE, 3).await;
    client.lid_pn_cache.evict_reverse_for_tests(FIRST).await;
    host.slow_retirements.store(true, Ordering::Release);
    let mut confirmation = std::pin::pin!(client.confirmed_phone_entry(FIRST, PHONE));
    let mut picture = std::pin::pin!(client.read_durable_phone_hash_owner(PHONE));
    assert!(futures::poll!(confirmation.as_mut()).is_pending());
    assert!(futures::poll!(picture.as_mut()).is_pending());
    confirm(&writer, OTHER, 5).await;
    assert!(confirmation.await.unwrap().is_none());
    assert!(!matches!(
        picture.await.unwrap(),
        DurablePhoneMatch::Stored(_) | DurablePhoneMatch::Live(_)
    ));
}
