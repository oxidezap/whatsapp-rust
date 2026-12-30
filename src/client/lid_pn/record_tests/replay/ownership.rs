use super::*;

mod movement;

#[derive(Clone, Copy)]
pub(super) enum ReadDelay {
    Yield,
    Stall,
    Slow,
}

async fn assign(client: &Client, lid: &str, rank: i64) {
    client
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            PHONE,
            rank,
            LearningSource::Usync,
        ))
        .await;
}

fn stale_pair() -> LidPnEntry {
    LidPnEntry::with_timestamp(FIRST, PHONE, 1, LearningSource::Usync)
}

#[tokio::test]
async fn a_shared_device_hint_cannot_override_a_newer_durable_move() {
    for fresh in [false, true] {
        let host = Arc::new(HostMappings::default());
        let client = host.open().await;
        let seed = if fresh {
            host.open().await
        } else {
            client.clone()
        };
        confirm(&seed, PHONE, 3).await;
        client
            .persistence_manager
            .backend()
            .put_lid_mapping(&row(FIRST, OTHER, 5))
            .await
            .unwrap();
        let cache = &client.lid_pn_cache;
        cache.evict_contact_hash_for_tests(PHONE).await;
        cache.evict_contact_hash_for_tests(FIRST).await;
        {
            let guard = cache.lock_mutation().await;
            cache.remember_unresolved_phone(PHONE.into(), &guard).await;
        }
        let hash = contact_notification_hash(PHONE);
        for _ in 0..2 {
            assert!(client.resolve_device_contact_hash(hash).await.is_none());
            assert!(cache.lid_for_contact_hash(hash).await.is_none());
            assert!(cache.recovered_device_phone(FIRST).await.is_none());
        }
    }
}

#[tokio::test]
async fn startup_uses_the_latest_reverse_after_a_second_move() {
    let host = Arc::new(HostMappings::default());
    let writer = host.open().await;
    let reader = host.open().await;
    let cache = &reader.lid_pn_cache;
    let latest = "12025550103";
    confirm(&writer, OTHER, 5).await;
    host.slow_retirements.store(true, Ordering::Release);
    let snapshot = LidPnEntry::with_timestamp(FIRST, PHONE, 10, LearningSource::Usync);
    let mut startup = std::pin::pin!(cache.warm_up([snapshot]));
    assert!(futures::poll!(startup.as_mut()).is_pending());
    host.slow_retirements.store(false, Ordering::Release);
    confirm(&writer, latest, 11).await;
    startup.await;
    assert_eq!(
        cache
            .lid_for_contact_hash(contact_notification_hash(latest))
            .await
            .as_deref(),
        Some(FIRST)
    );
    assert!(
        cache
            .lid_for_contact_hash(contact_notification_hash(OTHER))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn startup_uses_the_strongest_confirmed_half_after_a_failed_phone_write() {
    for source in [LearningSource::Other, LearningSource::Usync] {
        let host = Arc::new(HostMappings::default());
        let writer = host.open().await;
        confirm(&writer, OTHER, 9).await;
        writer
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(NEXT, PHONE, 3, source))
            .await;
        host.fail_read(Some(PHONE));
        writer
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                NEXT,
                "12025550104",
                5,
                LearningSource::Usync,
            ))
            .await;
        host.fail_read(None);
        host.store
            .fail_set_for_keys
            .lock()
            .unwrap()
            .push(PHONE.into());
        assign(&writer, NEXT, 7).await;
        host.store.fail_set_for_keys.lock().unwrap().clear();
        let reader = host.open().await;
        let cache = &reader.lid_pn_cache;
        assert_eq!(cache.get_entry_by_lid(NEXT).await.unwrap().created_at, 7);
        for _ in 0..2 {
            cache.warm_up([stale_pair()]).await;
            assert_eq!(
                cache
                    .lid_for_contact_hash(contact_notification_hash(PHONE))
                    .await
                    .as_deref(),
                Some(NEXT),
                "{source:?}"
            );
        }
    }
}

#[tokio::test]
async fn startup_preserves_the_reassigned_lid_picture_without_claiming_the_phone() {
    use crate::lid_pn_cache::PictureHashMatch;
    let host = Arc::new(HostMappings::default());
    let writer = host.open().await;
    confirm(&writer, OTHER, 5).await;
    assign(&writer, NEXT, 6).await;
    let reader = host.open().await;
    let cache = &reader.lid_pn_cache;
    cache.warm_up([stale_pair()]).await;
    assert!(
        matches!(cache.picture_hash_match(contact_notification_hash(NEXT)).await,
        PictureHashMatch::Candidate(hint) if hint.has_lid && hint.lid.as_ref() == NEXT && hint.phone().is_none())
    );
    assert!(matches!(
        cache
            .picture_hash_match(contact_notification_hash(PHONE))
            .await,
        PictureHashMatch::Missing
    ));
}

#[tokio::test]
async fn a_partial_confirmation_can_outrank_the_stored_owner() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let writer = host.open().await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(NEXT, PHONE, 5))
        .await
        .unwrap();
    confirm(&client, PHONE, 3).await;
    host.store
        .fail_set_for_keys
        .lock()
        .unwrap()
        .push(PHONE.into());
    confirm(&writer, PHONE, 7).await;
    host.store.fail_set_for_keys.lock().unwrap().clear();
    let cache = &client.lid_pn_cache;
    cache.evict_contact_hash_for_tests(PHONE).await;
    {
        let guard = cache.lock_mutation().await;
        cache.remember_unresolved_phone(PHONE.into(), &guard).await;
    }
    assert!(
        matches!(client.read_durable_phone_hash_owner(PHONE).await.unwrap(),
        DurablePhoneMatch::Live(entry) if entry.lid.as_ref() == FIRST && entry.created_at == 7)
    );
    assert_eq!(
        client
            .resolve_device_contact_hash(contact_notification_hash(PHONE))
            .await
            .as_deref(),
        Some(FIRST)
    );
}

#[tokio::test(start_paused = true)]
async fn a_stalled_reassignment_does_not_block_the_moved_phone_or_live_updates() {
    let host = Arc::new(HostMappings::default());
    let writer = host.open().await;
    confirm(&writer, OTHER, 5).await;
    assign(&writer, NEXT, 6).await;
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    *host.delayed_read.lock().unwrap() = Some((NEXT, ReadDelay::Stall));
    tokio::time::timeout(Duration::from_secs(2), cache.warm_up([stale_pair()]))
        .await
        .unwrap();
    assert_eq!(
        cache
            .lid_for_contact_hash(contact_notification_hash(OTHER))
            .await
            .as_deref(),
        Some(FIRST)
    );
    assert_eq!(
        cache
            .unresolved_phone_for_hash(contact_notification_hash(PHONE))
            .await
            .as_deref(),
        Some(PHONE)
    );
    *host.delayed_read.lock().unwrap() = None;
    assign(&client, NEXT, 7).await;
    assert_eq!(
        cache
            .lid_for_contact_hash(contact_notification_hash(PHONE))
            .await
            .as_deref(),
        Some(NEXT)
    );
}

#[tokio::test]
async fn startup_rechecks_a_reassignment_after_reading_its_reverse() {
    let host = Arc::new(HostMappings::default());
    let writer = host.open().await;
    confirm(&writer, OTHER, 5).await;
    assign(&writer, NEXT, 6).await;
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    *host.delayed_read.lock().unwrap() = Some((NEXT, ReadDelay::Yield));
    let mut startup = std::pin::pin!(cache.warm_up([stale_pair()]));
    assert!(futures::poll!(startup.as_mut()).is_pending());
    *host.delayed_read.lock().unwrap() = None;
    let third = "100000000000103";
    assign(&writer, third, 7).await;
    startup.await;
    let hash = contact_notification_hash(PHONE);
    assert_ne!(
        cache.lid_for_contact_hash(hash).await.as_deref(),
        Some(NEXT)
    );
    assert_eq!(
        client.resolve_device_contact_hash(hash).await.as_deref(),
        Some(third)
    );
}

#[tokio::test]
async fn only_reciprocal_observations_can_rebuild_a_device_route() {
    for source in [LearningSource::Other, LearningSource::PeerLidMessage] {
        let host = Arc::new(HostMappings::default());
        let writer = host.open().await;
        confirm(&writer, OTHER, 5).await;
        writer
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(NEXT, PHONE, 6, source))
            .await;
        for reciprocal in [true, false] {
            let reader = host.open().await;
            let cache = &reader.lid_pn_cache;
            if !reciprocal {
                cache.evict_reverse_for_tests(NEXT).await;
            }
            cache.warm_up([stale_pair()]).await;
            for user in [NEXT, PHONE] {
                assert_eq!(
                    cache
                        .lid_for_contact_hash(contact_notification_hash(user))
                        .await
                        .as_deref(),
                    reciprocal.then_some(NEXT),
                    "{source:?} {user}"
                );
            }
            assert!(
                reader
                    .confirmed_phone_entry(NEXT, PHONE)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }
}

#[tokio::test]
async fn startup_recovers_durable_device_routes_without_promoting_picture_authority() {
    let host = Arc::new(HostMappings::default());
    let writer = host.open().await;
    writer
        .lid_pn_cache
        .warm_up([LidPnEntry::with_timestamp(
            FIRST,
            OTHER,
            5,
            LearningSource::Other,
        )])
        .await;
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    cache.warm_up([stale_pair()]).await;
    assert_eq!(
        cache
            .lid_for_contact_hash(contact_notification_hash(OTHER))
            .await
            .as_deref(),
        Some(FIRST)
    );
    assert!(
        client
            .confirmed_phone_entry(FIRST, OTHER)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn startup_follows_the_new_owner_of_a_moved_number() {
    let host = Arc::new(HostMappings::default());
    let writer = host.open().await;
    confirm(&writer, OTHER, 5).await;
    writer
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            NEXT,
            OTHER,
            6,
            LearningSource::Usync,
        ))
        .await;
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    for _ in 0..2 {
        cache.warm_up([stale_pair()]).await;
        assert_eq!(
            cache
                .lid_for_contact_hash(contact_notification_hash(OTHER))
                .await
                .as_deref(),
            Some(NEXT)
        );
        assert_eq!(
            cache
                .lid_for_contact_hash(contact_notification_hash(NEXT))
                .await
                .as_deref(),
            Some(NEXT)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_moved_phone_retries_after_the_host_recovers() {
    let host = Arc::new(HostMappings::default());
    let writer = host.open().await;
    confirm(&writer, OTHER, 5).await;
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    *host.delayed_read.lock().unwrap() = Some((OTHER, ReadDelay::Stall));
    tokio::time::timeout(Duration::from_secs(2), cache.warm_up([stale_pair()]))
        .await
        .unwrap();
    let hash = contact_notification_hash(OTHER);
    assert_eq!(
        cache.unresolved_phone_for_hash(hash).await.as_deref(),
        Some(OTHER)
    );
    *host.delayed_read.lock().unwrap() = None;
    for _ in 0..2 {
        assert_eq!(
            client.resolve_device_contact_hash(hash).await.as_deref(),
            Some(FIRST)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_slow_old_reverse_is_read_once_within_the_notification_deadline() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    confirm(&client, PHONE, 3).await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(NEXT, PHONE, 10))
        .await
        .unwrap();
    *host.delayed_read.lock().unwrap() = Some((FIRST, ReadDelay::Slow));
    let cache = &client.lid_pn_cache;
    cache.evict_contact_hash_for_tests(PHONE).await;
    {
        let guard = cache.lock_mutation().await;
        cache.remember_unresolved_phone(PHONE.into(), &guard).await;
    }
    let selected = tokio::time::timeout(
        Duration::from_secs(5),
        client.read_durable_phone_hash_owner(PHONE),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(selected, DurablePhoneMatch::Stored(entry) if entry.lid == NEXT));
    assert_eq!(
        client
            .resolve_device_contact_hash(contact_notification_hash(PHONE))
            .await
            .as_deref(),
        Some(NEXT)
    );
}

#[tokio::test]
async fn live_confirmation_releases_the_masked_startup_hint() {
    let host = Arc::new(HostMappings::default());
    let writer = host.open().await;
    confirm(&writer, OTHER, 5).await;
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    cache.warm_up([stale_pair()]).await;
    let hash = contact_notification_hash(PHONE);
    assert_eq!(
        cache.unresolved_phone_for_hash(hash).await.as_deref(),
        Some(PHONE)
    );
    assign(&client, NEXT, 6).await;
    assert_eq!(
        cache.lid_for_contact_hash(hash).await.as_deref(),
        Some(NEXT)
    );
    cache.evict_contact_hash_for_tests(PHONE).await;
    assert!(cache.unresolved_phone_for_hash(hash).await.is_none());
}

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
async fn an_unreadable_old_reverse_cannot_block_a_newer_stored_owner() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    confirm(&client, PHONE, 3).await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(NEXT, PHONE, 10))
        .await
        .unwrap();
    host.fail_read(Some(FIRST));
    assert!(
        matches!(client.read_durable_phone_hash_owner(PHONE).await.unwrap(),
        DurablePhoneMatch::Stored(owner) if owner.lid == NEXT)
    );
}

#[tokio::test]
async fn startup_indexes_both_current_pairs_when_the_snapshot_names_the_old_pair() {
    let host = Arc::new(HostMappings::default());
    let writer = host.open().await;
    confirm(&writer, OTHER, 5).await;
    writer
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            NEXT,
            PHONE,
            6,
            LearningSource::Usync,
        ))
        .await;
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    for _ in 0..2 {
        cache
            .warm_up([LidPnEntry::with_timestamp(
                FIRST,
                PHONE,
                1,
                LearningSource::Usync,
            )])
            .await;
        for (id, owner) in [(PHONE, NEXT), (NEXT, NEXT), (FIRST, FIRST), (OTHER, FIRST)] {
            assert_eq!(
                cache
                    .lid_for_contact_hash(contact_notification_hash(id))
                    .await
                    .as_deref(),
                Some(owner),
                "{id}"
            );
        }
    }
}

#[tokio::test]
async fn a_stale_startup_row_cannot_resurrect_a_retired_confirmation() {
    for rank in [1, 3] {
        check_stale_snapshot(rank, false).await;
        check_stale_snapshot(rank, true).await;
    }
}

async fn check_stale_snapshot(rank: i64, fresh: bool) {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let writer = host.open().await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&row(FIRST, PHONE, rank))
        .await
        .unwrap();
    let seed = if fresh {
        host.open().await
    } else {
        client.clone()
    };
    confirm(&seed, PHONE, 3).await;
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
        assert_eq!(
            client
                .lid_pn_cache
                .lid_for_contact_hash(contact_notification_hash(FIRST))
                .await
                .as_deref(),
            Some(FIRST)
        );
        if fresh {
            assert_eq!(
                client
                    .lid_pn_cache
                    .unresolved_phone_for_hash(contact_notification_hash(PHONE))
                    .await
                    .as_deref(),
                Some(PHONE)
            );
        }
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
        client
            .lid_pn_cache
            .lid_for_contact_hash(contact_notification_hash(OTHER))
            .await
            .as_deref(),
        Some(FIRST)
    );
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
