use super::*;
use crate::client::Client;
use crate::handlers::notification::NotificationHandler;
use crate::lid_pn_cache::{LearningSource, LidPnEntry};
use crate::test_utils::{
    TestEventCollector, create_test_client, create_test_client_with_name, wait_for_lid_pn_startup,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use wacore::crypto::contact_notification_hash;
use wacore::types::events::Event;
use wacore_binary::{Jid, builder::NodeBuilder};

async fn dispatch_picture(client: &Arc<Client>, hash: [u8; 3], id: &str) -> bool {
    let node = NodeBuilder::new("notification")
        .attr("type", "picture")
        .attr("from", "333333333333333@lid")
        .attr("id", id)
        .children([NodeBuilder::new("delete")
            .attr("hash", STANDARD.encode(hash))
            .build()])
        .build();
    NotificationHandler::handle_scoped(
        client,
        crate::test_utils::node_to_owned_ref(&node),
        &client.connection_shutdown_signal(),
        client.connection_generation.load(Ordering::Acquire),
    )
    .await
}

fn picture_targets(events: &TestEventCollector) -> Vec<Jid> {
    events
        .events()
        .iter()
        .filter_map(|event| match event.as_ref() {
            Event::PictureUpdate(update) => Some(update.jid.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn live_confirmation_promotes_an_exact_peer_observation() {
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let events = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(events.clone());
    let previous = "111111111111111";
    let replacement = "111111111111112";
    let phone = "12025550111";
    let hash = contact_notification_hash(phone);
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: previous.into(),
            phone_number: phone.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    client
        .learn_lid_pn_mapping_fast(replacement, phone, LearningSource::PeerLidMessage, true)
        .await;
    assert!(dispatch_picture(&client, hash, "PIC-PEER").await);
    assert_eq!(picture_targets(&events), [Jid::lid(previous)]);
    client
        .learn_lid_pn_mapping_fast(replacement, phone, LearningSource::Usync, true)
        .await;
    assert!(dispatch_picture(&client, hash, "PIC-CONFIRMED").await);
    assert_eq!(
        picture_targets(&events),
        [Jid::lid(previous), Jid::lid(replacement)]
    );
    let cache = &client.lid_pn_cache;
    cache.evict_forward_for_tests(phone).await;
    cache.evict_reverse_for_tests(replacement).await;
    client
        .learn_lid_pn_mapping_fast(previous, phone, LearningSource::PeerLidMessage, true)
        .await;
    assert!(dispatch_picture(&client, hash, "PIC-AFTER-OLD-OWNER-REPLAY").await);
    assert_eq!(
        picture_targets(&events),
        [
            Jid::lid(previous),
            Jid::lid(replacement),
            Jid::lid(replacement)
        ]
    );
}

#[tokio::test]
async fn a_resident_lid_witness_keeps_the_phone_owner_after_its_hash_expires() {
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let events = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(events.clone());
    let previous = "111111111111111";
    let owner = "111111111111112";
    let phone = "12025550111";
    let hash = contact_notification_hash(phone);
    let cache = &client.lid_pn_cache;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: previous.into(),
            phone_number: phone.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    cache
        .add(&LidPnEntry::with_timestamp(
            owner,
            phone,
            2,
            LearningSource::Usync,
        ))
        .await;
    cache.evict_forward_for_tests(phone).await;
    cache.evict_reverse_for_tests(owner).await;
    cache
        .contact_hash_to_lid
        .invalidate(&pack_contact_hash(hash))
        .await;
    assert!(dispatch_picture(&client, hash, "PIC-EXPIRED-PHONE-HASH").await);
    client
        .learn_lid_pn_mapping_fast(previous, phone, LearningSource::PeerLidMessage, true)
        .await;
    assert!(dispatch_picture(&client, hash, "PIC-PEER-REPLAY").await);
    assert_eq!(picture_targets(&events), [Jid::lid(owner), Jid::lid(owner)]);
}

#[tokio::test]
async fn a_lid_collision_does_not_mask_the_retained_phone_replacement() {
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let events = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(events.clone());
    let previous: Arc<str> = "111111111111111".into();
    let replacement = "111111111111112";
    let phone = "12025550111";
    let hash = contact_notification_hash(phone);
    let cache = &client.lid_pn_cache;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: previous.to_string(),
            phone_number: phone.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    cache
        .remember_contact_hash(pack_contact_hash(hash), &previous, None)
        .await;
    cache
        .add(&LidPnEntry::with_timestamp(
            replacement,
            phone,
            2,
            LearningSource::Usync,
        ))
        .await;
    cache.evict_forward_for_tests(phone).await;
    cache.evict_reverse_for_tests(replacement).await;
    assert!(matches!(
        cache.picture_hash_match(hash).await,
        PictureHashMatch::Ambiguous
    ));
    assert!(dispatch_picture(&client, hash, "PIC-CONFLICTING-ALIASES").await);
    assert!(picture_targets(&events).is_empty());
}

#[tokio::test]
async fn a_stale_phone_binding_does_not_veto_a_durable_lid_with_the_same_hash() {
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let events = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(events.clone());
    let cache = &client.lid_pn_cache;
    let previous = "111111111111111";
    let owner: Arc<str> = "111111111111112".into();
    let phone = "12025550111";
    let hash = contact_notification_hash(phone);
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: owner.to_string(),
            phone_number: phone.into(),
            created_at: 2,
            updated_at: 2,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    cache
        .remember_contact_hash(pack_contact_hash(hash), &owner, None)
        .await;
    cache
        .add(&LidPnEntry::with_timestamp(
            previous,
            phone,
            1,
            LearningSource::PeerLidMessage,
        ))
        .await;
    assert!(matches!(
        cache.picture_hash_match(hash).await,
        PictureHashMatch::Ambiguous
    ));
    assert!(dispatch_picture(&client, hash, "PIC-STALE-CANDIDATE").await);
    assert_eq!(picture_targets(&events), [Jid::lid(owner.as_ref())]);
}

#[tokio::test]
async fn a_cached_lid_binding_survives_a_rejected_phone_alias_at_the_same_hash() {
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let events = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(events.clone());
    let phone: Arc<str> = "12025550111".into();
    let cached_lid: Arc<str> = "111111111111111".into();
    let alias: Arc<str> = "111111111111112".into();
    let hash = contact_notification_hash(&phone);
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: alias.to_string(),
            phone_number: phone.to_string(),
            created_at: -1,
            updated_at: -1,
            learning_source: LearningSource::MigrationSyncOld.as_str().into(),
        })
        .await
        .unwrap();
    client
        .lid_pn_cache
        .remember_contact_hash(pack_contact_hash(hash), &cached_lid, None)
        .await;
    assert!(dispatch_picture(&client, hash, "PIC-DIRECT-LID").await);
    client
        .lid_pn_cache
        .remember_contact_hash(pack_contact_hash(hash), &alias, Some((&phone, None)))
        .await;
    assert!(matches!(
        client.lid_pn_cache.picture_hash_match(hash).await,
        PictureHashMatch::Ambiguous
    ));
    assert!(dispatch_picture(&client, hash, "PIC-DIRECT-WITH-PHONE-ALIAS").await);
    assert_eq!(
        picture_targets(&events),
        [Jid::lid(cached_lid.as_ref()), Jid::lid(cached_lid.as_ref())]
    );
}

#[tokio::test]
async fn an_unsaved_phone_hash_recovers_from_the_surviving_lid_witness() {
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let events = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(events.clone());
    let lid = "111111111111111";
    let previous = "12025550111";
    let current = "12025550112";
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: lid.into(),
            phone_number: previous.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: LearningSource::Usync.as_str().into(),
        })
        .await
        .unwrap();
    let cache = &client.lid_pn_cache;
    cache
        .add(&LidPnEntry::with_timestamp(
            lid,
            current,
            2,
            LearningSource::Usync,
        ))
        .await;
    cache.evict_forward_for_tests(current).await;
    cache.evict_reverse_for_tests(lid).await;
    cache.evict_contact_hash_for_tests(current).await;
    let hash = contact_notification_hash(current);
    assert!(matches!(
        cache.picture_hash_match(hash).await,
        PictureHashMatch::Missing
    ));
    assert!(dispatch_picture(&client, hash, "PIC-UNSAVED-PHONE").await);
    assert_eq!(picture_targets(&events), [Jid::lid(lid)]);
}

#[tokio::test]
async fn a_cold_picture_lookup_does_not_evict_an_unrelated_device_hash() {
    use crate::cache_config::{CacheConfig, CacheEntryConfig};
    use crate::test_utils::create_iq_test_client_with_runtime_and_config;

    let (client, _) = create_iq_test_client_with_runtime_and_config(
        Arc::new(wacore::store::InMemoryBackend::new()),
        Arc::new(crate::runtime_impl::TokioRuntime),
        CacheConfig::default().with_lid_pn_cache(CacheEntryConfig::new(None, 1)),
    )
    .await;
    wait_for_lid_pn_startup(&client).await;
    let lid = "111111111111111";
    let phone = "12025550111";
    let cache = &client.lid_pn_cache;
    let device_hash = contact_notification_hash("12025550112");
    cache
        .remember_device_hash(
            pack_contact_hash(device_hash),
            &Arc::from("111111111111112"),
        )
        .await;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: lid.into(),
            phone_number: phone.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    let events = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(events.clone());
    assert!(
        dispatch_picture(
            &client,
            contact_notification_hash(phone),
            "PIC-UNRELATED-DEVICE"
        )
        .await
    );
    assert_eq!(picture_targets(&events), [Jid::lid(lid)]);
    assert_eq!(
        cache.lid_for_contact_hash(device_hash).await.as_deref(),
        Some("111111111111112")
    );
}

#[tokio::test]
async fn exact_peer_replay_recovers_an_offline_picture_hash() {
    use crate::cache_config::{CacheConfig, CacheEntryConfig};
    use crate::test_utils::create_iq_test_client_with_runtime_and_config;

    let (client, _) = create_iq_test_client_with_runtime_and_config(
        Arc::new(wacore::store::InMemoryBackend::new()),
        Arc::new(crate::runtime_impl::TokioRuntime),
        CacheConfig::default().with_lid_pn_cache(CacheEntryConfig::new(None, 1)),
    )
    .await;
    wait_for_lid_pn_startup(&client).await;
    let lid = "111111111111111";
    let phone = "12025550111";
    let hash = contact_notification_hash(phone);
    client
        .learn_lid_pn_mapping_fast(lid, phone, LearningSource::PeerLidMessage, true)
        .await;
    client.lid_pn_cache.evict_reverse_for_tests(lid).await;
    client
        .lid_pn_cache
        .contact_hash_to_lid
        .invalidate(&pack_contact_hash(hash))
        .await;
    client
        .learn_lid_pn_mapping_fast(lid, phone, LearningSource::PeerLidMessage, true)
        .await;
    let events = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(events.clone());
    assert!(dispatch_picture(&client, hash, "PIC-OFFLINE-REPLAY").await);
    assert_eq!(picture_targets(&events), [Jid::lid(lid)]);
}

#[tokio::test]
async fn warm_up_keeps_a_compact_hash_until_picture_delivery_needs_it() {
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let events = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(events.clone());
    let lid = "111111111111111";
    let phone = "12025550111";
    let hash = contact_notification_hash(phone);
    let key = pack_contact_hash(hash);
    let cache = &client.lid_pn_cache;
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: lid.into(),
            phone_number: phone.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    cache
        .warm_up([LidPnEntry::with_timestamp(
            lid,
            phone,
            1,
            LearningSource::Usync,
        )])
        .await;
    assert!(
        matches!(cache.contact_hash_to_lid.get(&key).await, Some(ContactHashEntry::Device(route)) if route.lid().as_ref() == lid)
    );
    assert!(dispatch_picture(&client, hash, "PIC-WARMED-MAPPING").await);
    assert_eq!(picture_targets(&events), [Jid::lid(lid)]);
    assert!(
        matches!(cache.picture_hash_match(hash).await, PictureHashMatch::Verified(owner) if owner.as_ref() == lid)
    );
    assert_eq!(cache.lid_for_contact_hash(hash).await.as_deref(), Some(lid));
}

#[tokio::test]
async fn picture_lookup_uses_the_durable_phone_owner_when_cache_order_is_stale() {
    let first = "111111111111111";
    let second = "111111111111112";
    let phone = "12025550111";
    let new_phone = "12025550112";
    for (stored, cached, expected) in [
        (
            vec![(first, phone, 1), (second, phone, 1)],
            vec![(second, phone, 1), (first, phone, 1)],
            second,
        ),
        (
            vec![(first, phone, 1), (second, new_phone, 3)],
            vec![
                (first, phone, 1),
                (second, phone, 2),
                (second, new_phone, 3),
            ],
            first,
        ),
    ] {
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(
            wacore::store::InMemoryBackend::new(),
        ))
        .await;
        wait_for_lid_pn_startup(&client).await;
        let events = Arc::new(TestEventCollector::default());
        let _subscription = client.subscribe_handler(events.clone());
        let backend = client.persistence_manager.backend();
        let rows: Vec<_> = stored
            .into_iter()
            .map(|(lid, phone, at)| LidPnMappingEntry {
                lid: lid.into(),
                phone_number: phone.into(),
                created_at: at,
                updated_at: at,
                learning_source: "usync".into(),
            })
            .collect();
        backend.put_lid_mappings(&rows).await.unwrap();
        if rows[0].updated_at == rows[1].updated_at {
            client
                .lid_pn_cache
                .warm_up(cached.into_iter().map(|(lid, phone, at)| {
                    LidPnEntry::with_timestamp(lid, phone, at, LearningSource::Usync)
                }))
                .await;
        } else {
            for (lid, phone, at) in cached {
                client
                    .lid_pn_cache
                    .add(&LidPnEntry::with_timestamp(
                        lid,
                        phone,
                        at,
                        LearningSource::Usync,
                    ))
                    .await;
            }
        }
        assert!(
            dispatch_picture(&client, contact_notification_hash(phone), "PIC-STALE-CACHE").await
        );
        assert_eq!(picture_targets(&events), [Jid::lid(expected)]);
    }
}

#[tokio::test]
async fn picture_lookup_resolves_same_second_corrections_with_and_without_a_hash_hint() {
    let old_lid = "111111111111111";
    let new_lid = "111111111111112";
    let phone = "12025550111";
    let other_phone = "12025550112";
    let hash = contact_notification_hash(phone);
    for (alternative_at, retire_old_owner) in [
        (None, false),
        (Some(0), false),
        (Some(1), true),
        (Some(1), false),
    ] {
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(
            wacore::store::InMemoryBackend::new(),
        ))
        .await;
        wait_for_lid_pn_startup(&client).await;
        let events = Arc::new(TestEventCollector::default());
        let _subscription = client.subscribe_handler(events.clone());
        let backend = client.persistence_manager.backend();
        for (lid, at) in alternative_at
            .map(|at| (new_lid, at))
            .into_iter()
            .chain([(old_lid, 1)])
        {
            backend
                .put_lid_mapping(&LidPnMappingEntry {
                    lid: lid.into(),
                    phone_number: phone.into(),
                    created_at: at,
                    updated_at: at,
                    learning_source: "usync".into(),
                })
                .await
                .unwrap();
        }
        let cache = &client.lid_pn_cache;
        for lid in [old_lid, new_lid] {
            cache
                .add(&LidPnEntry::with_timestamp(
                    lid,
                    phone,
                    1,
                    LearningSource::Usync,
                ))
                .await;
        }
        if retire_old_owner {
            cache
                .add(&LidPnEntry::with_timestamp(
                    old_lid,
                    other_phone,
                    2,
                    LearningSource::Usync,
                ))
                .await;
            cache
                .contact_hash_to_lid
                .invalidate(&pack_contact_hash(hash))
                .await;
        }
        assert!(dispatch_picture(&client, hash, "PIC-SAME-SECOND").await);
        let expected = if alternative_at == Some(1) && !retire_old_owner {
            old_lid
        } else {
            new_lid
        };
        assert_eq!(picture_targets(&events), [Jid::lid(expected)]);
    }
}

#[tokio::test]
async fn cold_mapping_hydration_does_not_retire_a_newer_picture_alias() {
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let events = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(events.clone());
    let lid = "111111111111111";
    let old_phone = "12025550111";
    let new_phone = "12025550112";
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&LidPnMappingEntry {
            lid: lid.into(),
            phone_number: old_phone.into(),
            created_at: 1,
            updated_at: 1,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    let cache = &client.lid_pn_cache;
    for (phone, at) in [(old_phone, 1), (new_phone, 2)] {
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
    assert_eq!(
        client
            .get_lid_pn_entry_by_user(lid, true)
            .await
            .unwrap()
            .unwrap()
            .phone_number
            .as_ref(),
        new_phone
    );
    cache.evict_forward_for_tests(new_phone).await;
    client
        .learn_lid_pn_mapping_fast(lid, old_phone, LearningSource::PeerLidMessage, true)
        .await;
    assert!(
        client
            .get_lid_pn_entry_by_user(lid, true)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        dispatch_picture(
            &client,
            contact_notification_hash(new_phone),
            "PIC-AFTER-HYDRATION"
        )
        .await
    );
    assert!(
        dispatch_picture(
            &client,
            contact_notification_hash(old_phone),
            "PIC-OLD-AFTER-HYDRATION"
        )
        .await
    );
    assert_eq!(picture_targets(&events), [Jid::lid(lid)]);
}

#[tokio::test]
async fn picture_hash_recovers_when_many_competing_aliases_retire() {
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let events = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(events.clone());
    let cache = &client.lid_pn_cache;
    let hash = [4, 5, 6];
    let key = pack_contact_hash(hash);
    let first: Arc<str> = "111111111111111".into();
    cache.remember_contact_hash(key, &first, None).await;
    let competing: Vec<(Arc<str>, Arc<str>)> = (0..6)
        .map(|i| {
            (
                format!("test-lid-{i}").into(),
                format!("test-pn-{i}").into(),
            )
        })
        .collect();
    for (lid, phone) in &competing {
        cache
            .remember_contact_hash(key, lid, Some((phone, None)))
            .await;
    }
    assert!(dispatch_picture(&client, hash, "PIC-COLLIDING").await);
    assert!(picture_targets(&events).is_empty());

    let mut entry = cache.contact_hash_details(key).await;
    for (lid, phone) in &competing {
        entry.remove_phone(lid, phone);
    }
    cache.store_picture_details(key, entry).await;
    assert!(dispatch_picture(&client, hash, "PIC-SURVIVING").await);
    assert_eq!(picture_targets(&events), [Jid::lid(first.as_ref())]);
}

#[tokio::test]
async fn picture_hash_after_historical_replay_and_cache_clear_uses_the_durable_owner() {
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let events = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(events.clone());
    let phone = "12025550111";
    let hash = contact_notification_hash(phone);
    let old_lid = "111111111111111";
    let owner = "111111111111112";
    let durable = |lid: &str, timestamp, source: LearningSource| LidPnMappingEntry {
        lid: lid.into(),
        phone_number: phone.into(),
        created_at: timestamp,
        updated_at: timestamp,
        learning_source: source.as_str().into(),
    };
    let old = durable(old_lid, 0, LearningSource::MigrationSyncOld);
    let current = durable(owner, 10, LearningSource::Usync);
    let backend = client.persistence_manager.backend();
    backend
        .put_lid_mappings(&[old.clone(), current.clone()])
        .await
        .unwrap();

    for (id, batch) in [("PIC-REPLAY-SINGLE", false), ("PIC-REPLAY-BATCH", true)] {
        client
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                old_lid,
                phone,
                0,
                LearningSource::MigrationSyncOld,
            ))
            .await;
        if batch {
            backend
                .put_lid_mappings(&[current.clone(), old.clone()])
                .await
                .unwrap();
        } else {
            backend.put_lid_mapping(&old).await.unwrap();
        }
        client.lid_pn_cache.clear().await;
        assert!(dispatch_picture(&client, hash, id).await);
    }
    assert_eq!(picture_targets(&events), [Jid::lid(owner), Jid::lid(owner)]);
}

#[tokio::test]
async fn memory_report_counts_lid_pn_hashes_and_persisted_pairs() {
    let client = create_test_client_with_name("lid_pn_side_maps").await;
    let before = client.memory_report().await;
    assert_eq!(before.lid_pn_contact_hash_entries.entries, 0);
    assert_eq!(before.lid_pn_persisted_entries.entries, 0);

    let entry = LidPnEntry::new(
        "100000000000002".to_string(),
        "19045550180".to_string(),
        LearningSource::Usync,
    );
    client.lid_pn_cache.add(&entry).await;
    client
        .lid_pn_cache
        .mark_persisted(&entry.phone_number, &entry.lid)
        .await;

    let report = client.memory_report().await;
    assert_eq!(
        report.lid_pn_contact_hash_entries.entries, 2,
        "both sides of a pair are hash-indexed"
    );
    assert_eq!(report.lid_pn_persisted_entries.entries, 1);
    assert!(report.lid_pn_contact_hash_entries.bytes > 0);
    assert_eq!(report.lid_pn_persisted_entries.bytes, 0);
    let longer = create_test_client_with_name("lid_pn_long_aliases").await;
    longer
        .lid_pn_cache
        .add(&LidPnEntry::new(
            "1".repeat(32),
            "2".repeat(32),
            LearningSource::Usync,
        ))
        .await;
    assert_eq!(
        report.lid_pn_contact_hash_entries.bytes,
        longer
            .memory_report()
            .await
            .lid_pn_contact_hash_entries
            .bytes,
        "the hash index must not account for strings already charged to the entry map"
    );
    let names: Vec<&str> = report
        .unbounded_counts()
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert!(names.contains(&"lid_pn_contact_hash_entries"));
    assert!(names.contains(&"lid_pn_persisted_entries"));
}

mod rejected_alias;
