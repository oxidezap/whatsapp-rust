use super::*;
use crate::lid_pn_cache::LearningSource;

#[tokio::test]
async fn a_host_read_failure_cannot_keep_the_former_phone_active() {
    let store = Arc::new(crate::test_utils::FailingCacheStore::default());
    let cache = LidPnCache::with_config(
        &crate::cache_config::CacheConfig::default().lid_pn_cache,
        Some(store.clone()),
    );
    let lid = "100000000000101";
    let old = "12025550101";
    let new = "12025550102";
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            old,
            1,
            LearningSource::Usync,
        ))
        .await;
    let moved = LidPnEntry::with_timestamp(lid, new, 2, LearningSource::Usync);
    cache.add(&moved).await;
    let stale = CachedMapping::new(
        LidPnEntry::with_timestamp(lid, old, 1, LearningSource::Usync),
        0,
        None,
        None,
    );
    cache
        .pn_to_entry
        .try_insert(old.into(), Arc::new(stale))
        .await
        .unwrap();
    let current = cache.lid_to_entry.get(lid).await.unwrap();
    {
        let _guard = cache.lock_mutation().await;
        store.fail_get.store(true, Ordering::Release);
        cache.retire_forward_confirmation(&current, old).await;
        store.fail_get.store(false, Ordering::Release);
    }
    for _ in 0..2 {
        assert!(cache.get_current_lid(old).await.is_none());
        assert!(cache.get_current_lid_and_persisted(old).await.is_none());
        assert!(cache.get_entry_by_phone(old).await.is_none());
        assert_eq!(cache.get_current_lid(new).await.as_deref(), Some(lid));
        cache.add(&moved).await;
    }
    let restarted = LidPnCache::with_config(
        &crate::cache_config::CacheConfig::default().lid_pn_cache,
        Some(store),
    );
    assert!(restarted.get_current_lid(old).await.is_none());
    assert_eq!(restarted.get_current_lid(new).await.as_deref(), Some(lid));
}

#[tokio::test]
async fn retirement_cannot_replace_a_host_owner_after_a_read_error() {
    use crate::test_utils::FailingCacheStore;
    let store = Arc::new(FailingCacheStore::default());
    let cache = LidPnCache::with_config(
        &crate::cache_config::CacheConfig::default().lid_pn_cache,
        Some(store.clone()),
    );
    let a = "100000000000101";
    let b = "100000000000102";
    let phone = "12025550101";
    cache
        .add(&LidPnEntry::with_timestamp(
            a,
            phone,
            1,
            LearningSource::Usync,
        ))
        .await;
    let stale = cache.pn_to_entry.get(phone).await.unwrap();
    cache
        .add(&LidPnEntry::with_timestamp(
            b,
            phone,
            2,
            LearningSource::Usync,
        ))
        .await;
    cache.remember_hydrated_phone(&stale).await;
    let moved = CachedMapping::new(
        LidPnEntry::with_timestamp(a, "12025550102", 3, LearningSource::Usync),
        0,
        None,
        None,
    );
    let _guard = cache.lock_mutation().await;
    store.fail_get.store(true, Ordering::Release);
    cache.retire_forward_confirmation(&moved, phone).await;
    store.fail_get.store(false, Ordering::Release);
    assert_eq!(cache.get_current_lid(phone).await.as_deref(), Some(b));
}

#[tokio::test]
async fn identical_live_confirmation_keeps_the_compact_startup_index() {
    let cache = LidPnCache::new();
    let entry =
        LidPnEntry::with_timestamp("100000000000001", "12025550101", 5, LearningSource::Usync);
    cache.warm_up([entry.clone()]).await;
    let before = cache.memory_stats().await;
    for _ in 0..2 {
        cache.add(&entry).await;
        assert_eq!(
            cache.memory_stats().await.contact_hash.bytes,
            before.contact_hash.bytes
        );
        assert!(
            cache
                .confirmed_phone_entry(&entry.lid, &entry.phone_number, async { Ok(None) })
                .await
                .unwrap()
                .is_some()
        );
    }
    cache
        .add(&LidPnEntry::with_timestamp(
            entry.lid.clone(),
            "12025550102",
            6,
            LearningSource::Usync,
        ))
        .await;
    assert_eq!(
        cache
            .retired_phone_owner(&entry.phone_number)
            .await
            .as_deref(),
        Some(entry.lid.as_ref())
    );
}

#[tokio::test]
async fn retired_warm_route_neither_overwrites_a_collision_nor_charges_shared_storage_twice() {
    let cache = LidPnCache::new();
    let lid = "111111111111111";
    let phone = "12025550111";
    let hash = wacore::crypto::contact_notification_hash(phone);
    let key = pack_contact_hash(hash);
    cache
        .warm_up([LidPnEntry::with_timestamp(
            lid,
            phone,
            1,
            LearningSource::Usync,
        )])
        .await;
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            "12025550112",
            2,
            LearningSource::Usync,
        ))
        .await;
    let retired = cache.pn_to_entry.get(phone).await.unwrap();
    assert!(retired.is_retired_phone_observation());
    let other: Arc<str> = "111111111111112".into();
    cache
        .contact_hash_to_lid
        .insert(
            key,
            ContactHashEntry::Device(DeviceRoute::Lid(other.clone())),
        )
        .await;
    let before = cache.contact_hash_stats().await;
    cache.remember_hydrated_phone(&retired).await;
    assert_eq!(
        cache.lid_for_contact_hash(hash).await.as_deref(),
        Some(other.as_ref())
    );
    cache
        .contact_hash_to_lid
        .insert(key, ContactHashEntry::Device(DeviceRoute::Phone(retired)))
        .await;
    assert_eq!(cache.contact_hash_stats().await.bytes, before.bytes);
}

#[tokio::test]
async fn startup_rebuilds_a_phone_route_when_the_cached_route_came_from_another_phone() {
    let cache = LidPnCache::new();
    let protected_lid = "111111111111111";
    let other_lid = "111111111111112";
    let phone = "12025550111";
    let other_phone = "12025550112";
    for (lid, phone, at) in [(protected_lid, phone, 2), (other_lid, other_phone, 3)] {
        cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                phone,
                at,
                LearningSource::Usync,
            ))
            .await;
    }
    let other_route = cache.pn_to_entry.get(other_phone).await.unwrap();
    let hash = wacore::crypto::contact_notification_hash(phone);
    cache
        .contact_hash_to_lid
        .insert(
            pack_contact_hash(hash),
            ContactHashEntry::Device(DeviceRoute::Phone(other_route)),
        )
        .await;
    cache.evict_forward_for_tests(phone).await;
    cache
        .warm_up([LidPnEntry::with_timestamp(
            protected_lid,
            "12025550113",
            1,
            LearningSource::Usync,
        )])
        .await;
    assert_eq!(
        cache.lid_for_contact_hash(hash).await.as_deref(),
        Some(protected_lid)
    );
}
#[tokio::test]
async fn startup_preserves_a_device_route_after_the_newer_forward_row_expires() {
    let cache = LidPnCache::new();
    let lid = "111111111111111";
    let newer_owner = "111111111111112";
    let phone = "12025550111";
    for (owner, at) in [(lid, 2), (newer_owner, 3)] {
        cache
            .add(&LidPnEntry::with_timestamp(
                owner,
                phone,
                at,
                LearningSource::Usync,
            ))
            .await;
    }
    cache.evict_forward_for_tests(phone).await;
    let hash = wacore::crypto::contact_notification_hash(phone);
    assert_eq!(
        cache.lid_for_contact_hash(hash).await.as_deref(),
        Some(newer_owner)
    );
    cache
        .warm_up([LidPnEntry::with_timestamp(
            lid,
            "12025550112",
            1,
            LearningSource::Usync,
        )])
        .await;
    assert_eq!(
        cache.lid_for_contact_hash(hash).await.as_deref(),
        Some(newer_owner)
    );
}
#[tokio::test]
async fn startup_uses_the_protected_lid_when_the_corrected_phone_row_is_absent() {
    use super::super::{NS_PN, tests::SharedCacheStore};
    use crate::cache_config::CacheConfig;
    use wacore::crypto::contact_notification_hash;

    let lid = "111111111111111";
    let old = "12025550111";
    let new = "12025550112";
    let store = Arc::new(SharedCacheStore::default());
    let cache = LidPnCache::with_config(&CacheConfig::default().lid_pn_cache, Some(store.clone()));
    let durable = LidPnEntry::with_timestamp(lid, old, 1, LearningSource::Usync);
    cache.add(&durable).await;
    *store.fail_namespace.lock().unwrap() = Some(NS_PN);
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            new,
            2,
            LearningSource::Usync,
        ))
        .await;
    let hash = contact_notification_hash(new);
    assert!(cache.get_current_lid(new).await.is_none());
    cache.warm_up([durable]).await;
    assert_eq!(cache.lid_for_contact_hash(hash).await.as_deref(), Some(lid));
}

#[tokio::test]
async fn startup_repairs_a_colliding_lid_route_from_a_surviving_phone_row() {
    use super::super::tests::SharedCacheStore;
    use crate::cache_config::CacheConfig;
    use crate::lid_pn_cache::DeviceHashTarget;
    use wacore::crypto::contact_notification_hash;

    let config = CacheConfig::default().lid_pn_cache;
    let host = Arc::new(SharedCacheStore::default());
    let writer = LidPnCache::with_config(&config, Some(host.clone()));
    let owner = "111111111111112";
    let phone = "12025550111";
    let fresh = LidPnEntry::with_timestamp(owner, phone, 2, LearningSource::Usync);
    writer.add(&fresh).await;
    writer.evict_reverse_for_tests(owner).await;
    let cache = LidPnCache::with_config(&config, Some(host));
    let hash = contact_notification_hash(owner);
    let other: Arc<str> = "111111111111113".into();
    let snapshot = LidPnEntry::with_timestamp("111111111111111", phone, 1, LearningSource::Usync);
    let key = pack_contact_hash(hash);
    let cases = [
        (None, owner),
        (Some("12025550112"), owner),
        (Some(owner), &*other),
    ];
    for (number, expected) in cases {
        cache.remember_contact_hash(key, &other, None).await;
        if let Some(number) = number {
            let entry = LidPnEntry::with_timestamp(&*other, number, 3, LearningSource::Usync);
            let row = Arc::new(CachedMapping::new(entry, 0, None, None));
            cache
                .remember_device_route(key, DeviceRoute::Phone(row))
                .await;
        }
        cache.warm_up([snapshot.clone()]).await;
        assert!(matches!(
            cache.device_hash_target(hash).await,
            Some(DeviceHashTarget::Lid(lid, _)) if lid.as_ref() == expected
        ));
        assert!(matches!(
            cache.picture_hash_match(hash).await,
            PictureHashMatch::Candidate(binding) if binding.lid == other
        ));
    }
    let retired = writer.pn_to_entry.get(phone).await.unwrap();
    retired.retire_phone_observation();
    cache.remember_contact_hash(key, &other, None).await;
    cache
        .restore_warm_hashes(&snapshot, None, Some(retired))
        .await;
    assert_eq!(
        cache.lid_for_contact_hash(hash).await.as_deref(),
        Some(&*other)
    );
}

#[tokio::test]
async fn warm_up_rebuilds_device_routes_and_retains_a_newer_reciprocal_custom_row() {
    use super::super::tests::SharedCacheStore;
    use crate::cache_config::CacheConfig;
    use wacore::crypto::contact_notification_hash;

    let lid = "111111111111112";
    let phone = "12025550111";
    let config = CacheConfig::default().lid_pn_cache;
    for reject_rewrites in [false, true] {
        let store = Arc::new(SharedCacheStore::default());
        let first = LidPnCache::with_config(&config, Some(store.clone()));
        first
            .add(&LidPnEntry::with_timestamp(
                lid,
                phone,
                2,
                LearningSource::Usync,
            ))
            .await;
        drop(first);

        let incoming = if reject_rewrites {
            *store.fail_namespace.lock().unwrap() = Some("*");
            LidPnEntry::with_timestamp(lid, phone, 2, LearningSource::Usync)
        } else {
            LidPnEntry::with_timestamp(
                "111111111111111",
                phone,
                1,
                LearningSource::MigrationSyncOld,
            )
        };
        let restored = LidPnCache::with_config(&config, Some(store));
        restored.warm_up([incoming]).await;
        for user in [lid, phone] {
            assert_eq!(
                restored
                    .lid_for_contact_hash(contact_notification_hash(user))
                    .await
                    .as_deref(),
                Some(lid)
            );
        }
        if !reject_rewrites {
            assert!(
                matches!(restored.picture_hash_match(contact_notification_hash(lid)).await, PictureHashMatch::Candidate(binding) if binding.lid.as_ref() == lid)
            );
        }
    }
}

#[tokio::test]
async fn a_new_warm_phone_owner_removes_the_previous_picture_binding() {
    use wacore::crypto::contact_notification_hash;

    let cache = LidPnCache::new();
    let first = "111111111111111";
    let next: Arc<str> = "111111111111112".into();
    let phone = "12025550111";
    let hash = contact_notification_hash(phone);
    cache
        .add(&LidPnEntry::with_timestamp(
            first,
            phone,
            1,
            LearningSource::Usync,
        ))
        .await;
    cache
        .add(&LidPnEntry::with_timestamp(
            next.clone(),
            "12025550112",
            2,
            LearningSource::Usync,
        ))
        .await;
    cache
        .remember_contact_hash(pack_contact_hash(hash), &next, None)
        .await;
    assert!(matches!(
        cache.picture_hash_match(hash).await,
        PictureHashMatch::Ambiguous
    ));
    cache
        .warm_up([LidPnEntry::with_timestamp(
            next.clone(),
            phone,
            3,
            LearningSource::Usync,
        )])
        .await;
    assert!(
        matches!(cache.picture_hash_match(hash).await, PictureHashMatch::Candidate(binding) if binding.lid == next)
    );
}

#[tokio::test]
async fn a_failed_custom_reverse_write_does_not_retire_the_persisted_phone() {
    use super::super::{NS_LID, tests::SharedCacheStore};
    use crate::cache_config::CacheConfig;

    let lid = "111111111111111";
    let old = "12025550111";
    let new = "12025550112";
    let store = Arc::new(SharedCacheStore::default());
    let cache = LidPnCache::with_config(&CacheConfig::default().lid_pn_cache, Some(store.clone()));
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            old,
            1,
            LearningSource::Usync,
        ))
        .await;
    *store.fail_namespace.lock().unwrap() = Some(NS_LID);
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            new,
            2,
            LearningSource::Usync,
        ))
        .await;
    let durable = LidPnMappingEntry {
        lid: lid.into(),
        phone_number: old.into(),
        created_at: 1,
        updated_at: 1,
        learning_source: "usync".into(),
    };
    assert!(!cache.phone_alias_retired(&durable).await.unwrap());
    assert!(
        matches!(cache.picture_hash_match(wacore::crypto::contact_notification_hash(old)).await,
        PictureHashMatch::Candidate(candidate) if candidate.lid.as_ref() == lid)
    );
}

#[tokio::test]
async fn a_serialized_reverse_row_can_confirm_a_live_phone_correction() {
    use super::super::tests::SharedCacheStore;
    use crate::cache_config::CacheConfig;

    let lid = "111111111111111";
    let old = "12025550111";
    let new = "12025550112";
    let cache = LidPnCache::with_config(
        &CacheConfig::default().lid_pn_cache,
        Some(Arc::new(SharedCacheStore::default())),
    );
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            new,
            2,
            LearningSource::Usync,
        ))
        .await;
    let durable = LidPnMappingEntry {
        lid: lid.into(),
        phone_number: old.into(),
        created_at: 1,
        updated_at: 1,
        learning_source: "usync".into(),
    };
    assert!(cache.phone_alias_retired(&durable).await.unwrap());
    cache.evict_reverse_for_tests(lid).await;
    assert!(!cache.phone_alias_retired(&durable).await.unwrap());
}

#[tokio::test]
async fn custom_phone_retirement_remains_readable_as_history() {
    use super::super::tests::SharedCacheStore;
    use crate::cache_config::CacheConfig;

    let cache = LidPnCache::with_config(
        &CacheConfig::default().lid_pn_cache,
        Some(Arc::new(SharedCacheStore::default())),
    );
    let former = "111111111111111";
    let replacement = "111111111111112";
    let phone = "12025550111";
    for (number, at) in [(phone, 1), ("12025550112", 2)] {
        cache
            .add(&LidPnEntry::with_timestamp(
                former,
                number,
                at,
                LearningSource::Usync,
            ))
            .await;
    }
    assert_eq!(
        cache.retired_phone_owner(phone).await.as_deref(),
        Some(former)
    );
    assert!(cache.get_current_lid(phone).await.is_none());
    assert!(
        cache
            .contact_candidate(replacement, phone)
            .await
            .unwrap()
            .is_some()
    );
    let durable = LidPnMappingEntry {
        lid: replacement.into(),
        phone_number: phone.into(),
        created_at: 3,
        updated_at: 3,
        learning_source: "usync".into(),
    };
    assert!(matches!(
        cache
            .picture_phone_owner(phone, Some(&durable))
            .await
            .unwrap(),
        PicturePhoneOwner::Durable
    ));
}

#[tokio::test]
async fn an_offline_seed_cannot_retire_a_phone_after_reverse_eviction() {
    let cache = LidPnCache::new();
    let lid = "111111111111111";
    let phone = "12025550111";
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            phone,
            1,
            LearningSource::Other,
        ))
        .await;
    cache.evict_reverse_for_tests(lid).await;
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            "12025550112",
            2,
            LearningSource::PeerLidMessage,
        ))
        .await;
    let durable = LidPnMappingEntry {
        lid: lid.into(),
        phone_number: phone.into(),
        created_at: 1,
        updated_at: 1,
        learning_source: "other".into(),
    };
    assert_eq!(cache.get_current_lid(phone).await.as_deref(), Some(lid));
    assert!(!cache.phone_alias_retired(&durable).await.unwrap());
    assert!(
        matches!(cache.picture_hash_match(wacore::crypto::contact_notification_hash(phone)).await, PictureHashMatch::Candidate(candidate) if candidate.lid.as_ref() == lid)
    );
}

#[tokio::test]
async fn reverse_only_correction_retires_old_phone_without_claiming_the_new_phone() {
    use crate::lid_pn_cache::LidPnEntry;

    let cache = LidPnCache::new();
    let lid = "111111111111111";
    let owner = "111111111111112";
    let old = "12025550111";
    let new = "12025550112";
    for (lid, phone, at) in [(lid, old, 1), (owner, new, 3), (lid, new, 2)] {
        cache
            .add(&LidPnEntry::with_timestamp(
                lid,
                phone,
                at,
                LearningSource::Usync,
            ))
            .await;
    }
    cache.evict_reverse_for_tests(lid).await;
    let durable = LidPnMappingEntry {
        lid: lid.into(),
        phone_number: old.into(),
        created_at: 1,
        updated_at: 1,
        learning_source: "usync".into(),
    };
    assert!(cache.phone_alias_retired(&durable).await.unwrap());
    assert_eq!(
        cache
            .lid_for_contact_hash(wacore::crypto::contact_notification_hash(old))
            .await
            .as_deref(),
        Some(lid)
    );
    assert!(matches!(
        cache.picture_hash_match(wacore::crypto::contact_notification_hash(new)).await,
        PictureHashMatch::Candidate(binding) if binding.lid.as_ref() == owner
    ));
}

#[tokio::test]
async fn warm_up_preserves_device_hash_without_claiming_the_retired_picture_alias() {
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};

    let cache = LidPnCache::new();
    cache
        .add(&LidPnEntry::with_timestamp(
            "lid1",
            "pn_new",
            10,
            LearningSource::Other,
        ))
        .await;
    cache
        .warm_up([LidPnEntry::with_timestamp(
            "lid1",
            "pn_old",
            1,
            LearningSource::Usync,
        )])
        .await;

    let old_hash = wacore::crypto::contact_notification_hash("pn_old");
    assert_eq!(
        cache.get_phone_number("lid1").await.as_deref(),
        Some("pn_new")
    );
    assert_eq!(
        cache.lid_for_contact_hash(old_hash).await.as_deref(),
        Some("lid1")
    );
    assert!(matches!(
        cache.picture_hash_match(old_hash).await,
        PictureHashMatch::Missing
    ));
}

#[tokio::test]
async fn phone_hash_keeps_an_offline_observation_until_the_alias_changes() {
    use crate::cache_config::CacheEntryConfig;
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};

    let cache = LidPnCache::with_config(&CacheEntryConfig::new(None, 1), None);
    let lid = "111111111111111";
    let phone = "12025550111";
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            phone,
            1,
            LearningSource::Other,
        ))
        .await;
    let hash = wacore::crypto::contact_notification_hash(phone);
    let PictureHashMatch::Candidate(hint) = cache.picture_hash_match(hash).await else {
        panic!("the phone hash survives its sibling in the one-entry index");
    };
    cache.lid_to_entry.clear().await;
    cache.pn_to_entry.clear().await;
    assert!(cache.reciprocal_lid(phone).await.is_none());
    assert!(
        cache
            .revalidate_picture_phone_hint(&hint, phone)
            .await
            .unwrap()
    );
    for at in 0..1025 {
        cache
            .add(&LidPnEntry::with_timestamp(
                "unrelated-lid",
                format!("unrelated-pn-{at}"),
                at + 2,
                LearningSource::Other,
            ))
            .await;
    }
    assert!(
        cache
            .revalidate_picture_phone_hint(&hint, phone)
            .await
            .unwrap()
    );

    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            "12025550112",
            2,
            LearningSource::Usync,
        ))
        .await;
    assert!(
        !cache
            .revalidate_picture_phone_hint(&hint, phone)
            .await
            .unwrap()
    );
    cache
        .remember_contact_hash(
            pack_contact_hash(hash),
            &hint.lid,
            Some((&Arc::from(phone), None)),
        )
        .await;
    assert!(matches!(
        cache.picture_hash_match(hash).await,
        PictureHashMatch::Missing
    ));
}

#[tokio::test]
async fn picture_hash_tracks_aliases_and_recovers_after_retirement() {
    let cache = LidPnCache::new();
    let hash = [1, 2, 3];
    let key = pack_contact_hash(hash);
    let first: Arc<str> = "111111111111111".into();
    let second: Arc<str> = "222222222222222".into();
    let phone: Arc<str> = "12025550111".into();
    cache.remember_contact_hash(key, &first, None).await;
    cache
        .remember_contact_hash(key, &first, Some((&phone, None)))
        .await;
    cache
        .mark_picture_hash_checked(
            hash,
            &first,
            cache.mutation_generation(),
            cache.durable_mapping_generation(),
        )
        .await;
    assert!(matches!(
        cache.picture_hash_match(hash).await,
        PictureHashMatch::Verified(_)
    ));

    cache
        .remember_contact_hash(key, &second, Some((&phone, None)))
        .await;
    assert!(matches!(
        cache.picture_hash_match(hash).await,
        PictureHashMatch::Ambiguous
    ));
    assert_eq!(
        cache.lid_for_contact_hash(hash).await.as_deref(),
        Some(second.as_ref())
    );

    let mut entry = cache.contact_hash_details(key).await;
    entry.remove_phone(&second, &phone);
    cache.store_picture_details(key, entry).await;
    assert!(matches!(cache.picture_hash_match(hash).await,
        PictureHashMatch::Candidate(binding) if binding.lid == first));
    assert_eq!(
        cache.lid_for_contact_hash(hash).await.as_deref(),
        Some(second.as_ref())
    );
}
