use super::*;

#[tokio::test(start_paused = true)]
async fn retry_alias_rechecks_after_a_transient_marker_error() {
    use crate::cache_config::{CacheConfig, CacheStores};
    use crate::test_utils::{
        MappingReadFault, create_iq_test_client_with_runtime_and_config, wait_for_lid_pn_startup,
    };
    let store = Arc::new(MappingReadFault::default());
    let config = CacheConfig::default()
        .with_cache_stores(CacheStores::default().with_lid_pn_cache(store.clone()));
    let (client, _) = create_iq_test_client_with_runtime_and_config(
        Arc::new(wacore::store::InMemoryBackend::new()),
        Arc::new(crate::TokioRuntime),
        config,
    )
    .await;
    wait_for_lid_pn_startup(&client).await;
    let alias = RetryAlias {
        pn: "12025550101".into(),
        lid: "100000000000101".into(),
    };
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&wacore::store::traits::LidPnMappingEntry {
            lid: alias.lid.to_string(),
            phone_number: alias.pn.to_string(),
            created_at: 1,
            updated_at: 1,
            learning_source: "usync".into(),
        })
        .await
        .unwrap();
    store.fail_reads("lid_pn_by_pn", Some("retired:12025550101:100000000000101"));
    let group = Jid::group("120363000000000001");
    client
        .get_group_cache()
        .insert(
            group.clone(),
            Arc::new(wacore::client::context::GroupRoutingInfo::new(
                vec![Jid::pn(alias.pn.as_str())],
                wacore::types::message::AddressingMode::Pn,
            )),
        )
        .await;
    let snapshot = client.groups().retry_roster(&group).await.unwrap();
    let attempt = async || {
        let guard = client.lock_group_metadata(&group).await;
        alias::admit(
            &client,
            &group,
            Some(&alias),
            &snapshot,
            guard,
            std::future::ready(Ok(())),
        )
        .await
    };
    let mut check = std::pin::pin!(attempt());
    assert!(futures::poll!(check.as_mut()).is_pending());
    assert!(client.lid_pn_cache.try_lock_mutation().is_some());
    assert!(client.try_group_distribution_lock(&group).await.is_some());
    store.resume_reads();
    assert!(check.await.is_ok());
    store.fail_reads("lid_pn_by_pn", Some("retired:12025550101:100000000000101"));
    assert!(matches!(attempt().await, Err(SendError::Store(_))));
    assert!(client.lid_pn_cache.try_lock_mutation().is_some());
    let mut changed = std::pin::pin!(attempt());
    assert!(futures::poll!(changed.as_mut()).is_pending());
    let guard = client.lock_group_metadata(&group).await;
    client
        .get_group_cache()
        .try_invalidate(&group)
        .await
        .unwrap();
    drop(guard);
    store.resume_reads();
    assert!(changed.await.is_err());
}

#[test]
fn group_history_retry_audience_requires_opt_in() {
    let opted: Jid = "10001@s.whatsapp.net".parse().unwrap();
    let other: Jid = "10002@s.whatsapp.net".parse().unwrap();
    let own: Jid = "10003:1@s.whatsapp.net".parse().unwrap();
    let peer: Jid = "10003:2@s.whatsapp.net".parse().unwrap();
    let metadata = {
        let mut proto = wa::message::MessageHistoryMetadata::default();
        proto.history_receivers = vec![opted.to_string()];
        proto
    };
    assert!(history_retry_recipient_allowed(
        &metadata,
        std::slice::from_ref(&opted),
        Some(&own),
        None
    ));
    assert!(!history_retry_recipient_allowed(
        &metadata,
        std::slice::from_ref(&other),
        Some(&own),
        None
    ));
    assert!(history_retry_recipient_allowed(
        &metadata,
        std::slice::from_ref(&peer),
        Some(&own),
        None
    ));
    assert!(!history_retry_recipient_allowed(
        &metadata,
        std::slice::from_ref(&own),
        Some(&own),
        None
    ));
}

#[test]
fn retry_recipient_and_device_checks_keep_address_families_separate() {
    let phone = Jid::pn_device("15550001111", 3);
    let lid = Jid::lid_device("100000000000111", 3);
    for (sender, peer) in [
        (&phone, Jid::lid_device(phone.user.as_str(), 3)),
        (&lid, Jid::pn_device(lid.user.as_str(), 3)),
    ] {
        assert!(!is_own_account_jid(&peer, Some(&phone), Some(&lid)));
        assert!(!same_user_device(sender, &peer));
        assert!(same_user_device(sender, sender));
        let hosted = sender.with_device_hosting(99, true);
        assert!(is_own_account_jid(&hosted, Some(&phone), Some(&lid)));
        assert!(!same_user_device(sender, &hosted));
    }
}

#[tokio::test]
async fn status_retry_cannot_warm_a_primary_in_the_other_namespace() {
    use crate::sender_key_device_cache::SenderKeyDeviceMap;
    let client = crate::test_utils::create_test_client().await;
    let phone = Jid::pn("15550001111");
    let lid = Jid::lid(phone.user.as_str());
    let own = lid.with_device(3);
    let devices = [
        phone.clone(),
        lid.clone(),
        lid.with_device(2),
        phone.with_device(2),
    ];
    let map = SenderKeyDeviceMap::from_db_rows(&[
        (phone.to_string(), true),
        (phone.with_device(2).to_string(), true),
        (lid.with_device(2).to_string(), true),
    ]);
    let needs = client.filter_skdm_targets("status@broadcast", &devices, &map, &own);
    assert_eq!(needs, [lid.clone(), lid.with_device(2)]);
}

#[tokio::test]
async fn group_retry_forgets_the_phone_route_even_when_signal_uses_a_lid() {
    let client = crate::test_utils::create_test_client().await;
    let chat = Jid::group("120363000000000006");
    let group = chat.to_string();
    for (pn, lid) in [
        ("15550001111", "15550001111"),
        ("15550002222", "100000000000222"),
    ] {
        client
            .add_lid_pn_mapping(lid, pn, crate::lid_pn_cache::LearningSource::Usync)
            .await
            .unwrap();
        let requester = Jid::pn_device(pn, 3);
        let resolved = Jid::lid_device(lid, 3);
        client
            .persistence_manager
            .set_sender_key_status(&group, &[(requester.to_string().as_str(), true)])
            .await
            .unwrap();
        let info = RetryChatInfo {
            chat: chat.clone(),
            requester: requester.clone(),
            original_from: chat.clone(),
            recipient: None,
            is_bot: false,
            is_fbid_bot_retry: false,
        };
        client
            .mark_requester_for_fresh_skdm(
                &info,
                &resolved,
                Some(&wacore::client::context::GroupRoutingInfo::new(
                    Vec::new(),
                    wacore::types::message::AddressingMode::Pn,
                )),
            )
            .await;
        let rows = client
            .persistence_manager
            .get_sender_key_devices(&group)
            .await
            .unwrap();
        let map = crate::sender_key_device_cache::SenderKeyDeviceMap::from_db_rows(&rows);
        assert_eq!(map.key_status(&requester), Some(false));
    }
}

#[test]
fn group_retry_policy_requires_exact_listed_device_and_current_participant() {
    let own: Jid = "10003:1@s.whatsapp.net".parse().unwrap();
    let own_companion: Jid = "10003:2@s.whatsapp.net".parse().unwrap();
    let listed: Jid = "10001:2@s.whatsapp.net".parse().unwrap();
    let listed_user_participant: Jid = "10001@s.whatsapp.net".parse().unwrap();
    let unlisted_new_device: Jid = "10001:9@s.whatsapp.net".parse().unwrap();
    let participants = [listed_user_participant.clone()];

    // The verified own-account classification needs no stored evidence.
    assert!(group_retry_authorized(
        std::slice::from_ref(&own_companion),
        Some(&own),
        None,
        None,
        false,
        false,
    ));
    assert!(group_retry_authorized(
        std::slice::from_ref(&listed),
        Some(&own),
        None,
        Some(&participants),
        true,
        true,
    ));
    // Evidence bound to different content under the same key never transfers.
    assert!(!group_retry_authorized(
        std::slice::from_ref(&listed),
        Some(&own),
        None,
        Some(&participants),
        true,
        false,
    ));
    // Absence of evidence, and absence of current routing, never authorize.
    assert!(!group_retry_authorized(
        std::slice::from_ref(&listed),
        Some(&own),
        None,
        Some(&participants),
        false,
        true,
    ));
    assert!(!group_retry_authorized(
        std::slice::from_ref(&listed),
        Some(&own),
        None,
        None,
        true,
        true,
    ));
    // A new device of a listed user is not the listed device: the scan
    // does not bind it, so no hit reaches the policy.
    assert!(!group_retry_authorized(
        std::slice::from_ref(&unlisted_new_device),
        Some(&own),
        None,
        Some(&participants),
        false,
        true,
    ));
    // Listing alone does not survive leaving the group.
    assert!(!group_retry_authorized(
        std::slice::from_ref(&listed),
        Some(&own),
        None,
        Some(&[Jid::pn("10009")]),
        true,
        true,
    ));
    // The sending device never passes through the evidence branch.
    let sending_listed: Jid = "10003:1@s.whatsapp.net".parse().unwrap();
    assert!(!group_retry_authorized(
        std::slice::from_ref(&sending_listed),
        Some(&own),
        None,
        Some(&[own.to_non_ad()]),
        true,
        true,
    ));
}

#[tokio::test]
async fn cache_missed_group_retry_cools_only_the_rows_the_group_sends_to() {
    use wacore::types::message::AddressingMode;
    let phone = Jid::pn("15550002222");
    let lid = Jid::lid("100000000000222");
    let same_digits = Jid::lid(phone.user.as_str());
    for (id, mode, lid, requester, phone_stays_warm) in [
        ("MISSPNGROUP", AddressingMode::Pn, &lid, &lid, false),
        (
            "MISSSAMEDIGITS",
            AddressingMode::Pn,
            &same_digits,
            &same_digits,
            false,
        ),
        ("MISSLIDGROUP", AddressingMode::Lid, &lid, &phone, true),
    ] {
        let client = tests::retry_repair_client("retry_cache_miss_roster").await;
        let group = Jid::group("120363021033254961");
        client
            .add_lid_pn_mapping(
                &lid.user,
                &phone.user,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .unwrap();
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(wacore::client::context::GroupRoutingInfo::new(
                    vec![requester.clone()],
                    mode,
                )),
            )
            .await;
        let rows = [phone.to_string(), lid.to_string()];
        client
            .persistence_manager
            .set_sender_key_status(
                &group.to_string(),
                &rows.each_ref().map(|row| (row.as_str(), true)),
            )
            .await
            .unwrap();

        // The message was never stored, so the receipt takes the miss path.
        tests::drive_group_retry(&client, &group, &requester.to_string(), id, false).await;

        let rows = client
            .persistence_manager
            .get_sender_key_devices(&group.to_string())
            .await
            .unwrap();
        let map = crate::sender_key_device_cache::SenderKeyDeviceMap::from_db_rows(&rows);
        assert_eq!(map.key_status(lid), Some(false), "{id}");
        assert_eq!(map.key_status(&phone), Some(phone_stays_warm), "{id}");
    }
}

#[tokio::test]
async fn retry_targets_include_the_current_phone_when_the_roster_is_stale() {
    let client = crate::test_utils::create_test_client().await;
    let group = Jid::group("120363021033254962");
    let lid = Jid::lid_device("100000000000333", 3);
    let old = Jid::pn("15550003333");
    let current = Jid::pn_device("15550004444", 3);
    client
        .add_lid_pn_mapping(
            &lid.user,
            &current.user,
            crate::lid_pn_cache::LearningSource::Usync,
        )
        .await
        .unwrap();
    let mut roster = wacore::client::context::GroupRoutingInfo::new(
        Vec::new(),
        wacore::types::message::AddressingMode::Pn,
    );
    roster.set_lid_to_pn_map([(lid.user.clone(), old.clone())].into_iter().collect());

    // A delayed retry can still arrive from the old number.
    let old = old.with_device(3);
    for wire in [&lid, &old] {
        let targets = sender_key::targets(&client, &group, wire, &lid, Some(&roster)).await;
        assert_eq!(
            targets.as_slice(),
            [lid.clone(), old.clone(), current.clone()]
        );
    }

    // A stalled mapping write costs only the phone it would have resolved.
    let stalled = client.lid_pn_cache.lock_mutation().await;
    tokio::time::pause();
    let targets = sender_key::targets(&client, &group, &old, &lid, Some(&roster)).await;
    assert_eq!(targets.as_slice(), [lid, old]);
    drop(stalled);
}

struct StalledGroupStore(std::sync::atomic::AtomicBool);

#[async_trait::async_trait]
impl crate::cache_store::CacheStore for StalledGroupStore {
    async fn get(&self, _: &str, _: &str) -> crate::cache_store::CacheResult<Option<Vec<u8>>> {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
        std::future::pending().await
    }

    async fn set(
        &self,
        _: &str,
        _: &str,
        _: &[u8],
        _: Option<std::time::Duration>,
    ) -> crate::cache_store::CacheResult<()> {
        Ok(())
    }

    async fn delete(&self, _: &str, _: &str) -> crate::cache_store::CacheResult<()> {
        Ok(())
    }

    async fn clear(&self, _: &str) -> crate::cache_store::CacheResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_stalled_group_store_cannot_hold_a_cache_missed_repair() {
    let store = Arc::new(StalledGroupStore(false.into()));
    let mut config = crate::cache_config::CacheConfig::default();
    config.cache_stores.group_cache = Some(store.clone());
    let client = crate::test_utils::create_test_client_with_config(
        "retry_stalled_group_store",
        Arc::new(crate::test_utils::MockHttpClient),
        config,
    )
    .await;
    let read = || store.0.load(std::sync::atomic::Ordering::Relaxed);
    tokio::time::pause();

    // Status has no roster, so its repair must not read the store at all.
    let status = Jid::status_broadcast();
    assert!(sender_key::cached_roster(&client, &status).await.is_none());
    assert!(!read());

    let group = Jid::group("120363021033254963");
    assert!(sender_key::cached_roster(&client, &group).await.is_none());
    assert!(read());
}
