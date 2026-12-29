use super::*;

#[tokio::test]
async fn host_retirement_preserves_each_former_owner_across_restart() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    for (lid, number, rank) in [(NEXT, PHONE, 1), (FIRST, PHONE, 2)] {
        cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                number,
                rank,
                LearningSource::Usync,
            ))
            .await;
    }
    host.fail_read(Some(PHONE));
    for (lid, number, rank) in [(FIRST, OTHER, 3), (NEXT, "12025550103", 4)] {
        cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                number,
                rank,
                LearningSource::Usync,
            ))
            .await;
    }
    host.fail_read(Some(FIRST));
    let restarted = host.open().await;
    let old = Jid::pn(PHONE).with_device(2);
    assert_eq!(restarted.resolve_encryption_jid(&old).await, old);
    assert_eq!(
        restarted
            .lid_pn_cache
            .retired_phone_owner(PHONE)
            .await
            .as_deref(),
        Some(FIRST)
    );
}

#[tokio::test]
async fn host_retirement_blocks_only_the_old_pair_after_both_directions_expire() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            1,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(Some(PHONE));
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            OTHER,
            2,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(None);
    host.delete("lid_pn_by_pn", PHONE).await.unwrap();
    host.delete("lid_pn_by_lid", FIRST).await.unwrap();
    let restarted = host.open().await;
    let cache = &restarted.lid_pn_cache;
    assert!(
        cache
            .lid_for_contact_hash(contact_notification_hash(PHONE))
            .await
            .is_none()
    );
    for (owner, rank, allowed) in [
        (FIRST, 1, false),
        (FIRST, 2, false),
        (NEXT, 1, true),
        (FIRST, 3, true),
    ] {
        let stored = row(owner, PHONE, rank);
        assert_eq!(cache.phone_alias_retired(&stored).await.unwrap(), !allowed);
        assert_eq!(
            cache.can_restore_phone_owner(&stored).await.unwrap(),
            allowed
        );
    }
}

#[tokio::test]
async fn host_retirement_prevents_discovery_after_the_forward_row_expires() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            1,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(Some(PHONE));
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            OTHER,
            2,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(None);
    host.delete("lid_pn_by_pn", PHONE).await.unwrap();
    let restarted = host.open().await;
    host.fail_read(Some("retired:12025550101"));
    assert!(matches!(
        restarted
            .record_lid_pn_in_memory(NEXT, PHONE, LearningSource::Usync)
            .await,
        RecordOutcome::Failed(MappingLearningError::StoreRead(_))
    ));
    assert!(
        restarted
            .lid_pn_cache
            .get_current_lid(PHONE)
            .await
            .is_none()
    );
    host.fail_read(None);
    assert!(matches!(
        restarted
            .record_lid_pn_in_memory(NEXT, PHONE, LearningSource::Usync)
            .await,
        RecordOutcome::Written {
            work: MigrationWork::None,
            ..
        }
    ));
    assert_eq!(
        restarted
            .lid_pn_cache
            .get_current_lid(PHONE)
            .await
            .as_deref(),
        Some(NEXT)
    );
    assert!(
        !restarted
            .lid_pn_cache
            .has_pending_discovery_migration(PHONE, NEXT)
            .await
    );
}

#[tokio::test(start_paused = true)]
async fn host_retirement_stall_releases_the_mapping_writer() {
    let host = Arc::new(HostMappings::default());
    let client = host.open().await;
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            FIRST,
            PHONE,
            1,
            LearningSource::Usync,
        ))
        .await;
    host.fail_read(Some(PHONE));
    host.stall_retirements.store(true, Ordering::Release);
    tokio::time::timeout(Duration::from_secs(5), async {
        cache
            .add(&LidPnEntry::with_timestamp(
                FIRST,
                OTHER,
                2,
                LearningSource::Usync,
            ))
            .await;
        cache
            .add(&LidPnEntry::with_timestamp(
                NEXT,
                "12025550103",
                3,
                LearningSource::Usync,
            ))
            .await;
    })
    .await
    .unwrap();
    host.fail_read(Some(FIRST));
    assert!(cache.get_current_lid(PHONE).await.is_none());
    assert_eq!(cache.get_current_lid(OTHER).await.as_deref(), Some(FIRST));
    assert_eq!(
        cache.get_current_lid("12025550103").await.as_deref(),
        Some(NEXT)
    );
    assert!(cache.try_lock_mutation().is_some());
}
