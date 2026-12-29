use super::*;

#[tokio::test]
async fn failed_phone_marker_read_does_not_admit_ordinary_peer_repair() {
    let store = Arc::new(crate::test_utils::MappingReadFault::default());
    let config = crate::cache_config::CacheConfig::default().with_cache_stores(
        crate::cache_config::CacheStores::default().with_lid_pn_cache(store.clone()),
    );
    let (client, _, phone) = pn_recipient_client_with_cache(false, config).await;
    let (snapshot, revision) = client
        .persistence_manager
        .get_device_snapshot_and_account_revision();
    let scope = client.cold_lid_scope_from_snapshot(&snapshot, revision);
    let original = DmOriginalPeer {
        address: phone.clone(),
        primary: None,
    };
    for failed in [true, false] {
        if failed {
            store.fail_reads("lid_pn_by_pn", Some(&format!("retired:{PEER_PN}")));
        } else {
            store.resume_reads();
        }
        assert_eq!(
            client
                .resolve_dm_repair_lid(&phone, None, Some(&original), &scope)
                .await
                .unwrap(),
            failed.then_some(ColdLidOutcome::Failed)
        );
    }
}

#[tokio::test]
async fn scheduled_native_repair_keeps_own_companions_when_the_peer_moves_before_preparation() {
    check_scheduled_native_repair(Some(Jid::lid(OWN_LID).with_device(2))).await;
}

#[tokio::test]
async fn scheduled_native_repair_discards_the_queued_peer_on_remap() {
    check_scheduled_native_repair(None).await;
}

async fn check_scheduled_native_repair(own: Option<Jid>) {
    for remap in [true, false] {
        let (client, transport, phone) = pn_recipient_client(false).await;
        retire_peer_alias(&client, &phone).await;
        let peer = phone.with_device(3);
        let uncovered: Vec<_> = std::iter::once(peer.clone()).chain(own.clone()).collect();
        for device in &uncovered {
            crate::test_utils::seed_peer_session(&client, device).await;
        }
        let gate = transport.hold_sends().await;
        let mut barrier = std::pin::pin!(client.send_node(NodeBuilder::new("presence").build()));
        assert!(futures::poll!(barrier.as_mut()).is_pending());
        crate::test_utils::poll_until("blocked presence", || transport.sends_started() == 1).await;
        let id = "SCHEDULED-NATIVE-REPAIR";
        let capture =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id));
        let mut message = wa::Message::default();
        message.protocol_message.get_or_insert_default().r#type =
            Some(wa::message::protocol_message::Type::MESSAGE_UNSCHEDULE);
        let scheduled = ScheduledDmRepair {
            generation: client
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire),
            identity: group_repair::GroupIdentitySnapshot::capture(&client),
            message: Arc::new(message),
            meta: ScheduledDmRepairMeta::Cancel {
                reveal_key_id: "test-reveal".into(),
            },
        };
        let targets = DmRepairTargets {
            recipient: phone.clone(),
            uncovered,
            cold_outcome: Some(ColdLidOutcome::NativePhone(PEER_LID.into())),
            original_peer: Some(DmOriginalPeer {
                address: phone.clone(),
                primary: None,
            }),
            upgrade: None,
        };
        let mut repair = Box::pin(client.resend_scheduled_dm(
            &phone,
            id,
            targets,
            scheduled,
            Arc::new(futures::future::AbortHandle::new_pair().0),
        ));
        let queued = tokio::select! {
            biased;
            result = &mut repair => panic!("repair finished before enqueue: {result:?}"),
            captured = tokio::time::timeout(std::time::Duration::from_secs(5), capture) => captured.unwrap().unwrap(),
        };
        let participants = queued
            .get_optional_child("participants")
            .unwrap()
            .children()
            .unwrap();
        assert_eq!(participants.len(), 1);
        assert_eq!(
            participants[0].attrs().optional_jid("jid").as_ref(),
            Some(own.as_ref().unwrap_or(&peer))
        );
        if remap {
            learn_replacement(&client, PEER_PN).await;
        }
        drop(gate);
        barrier.await.unwrap();
        let result = repair.await;
        let mut delivered = Vec::new();
        for index in 1..transport.sent_count() {
            let sent = crate::test_utils::decode_sent_iq(&transport, index).await;
            let stanza = sent.get();
            assert_eq!(stanza.attrs().optional_string("id").as_deref(), Some(id));
            assert_eq!(stanza.attrs().optional_string("edit").as_deref(), Some("7"));
            let participants = stanza.get_optional_child("participants").unwrap();
            delivered.extend(
                participants
                    .get_children_by_tag("to")
                    .map(|to| to.attrs().optional_jid("jid").unwrap()),
            );
        }
        let expected: Vec<_> = own
            .iter()
            .cloned()
            .chain((!remap).then_some(peer))
            .collect();
        assert_eq!(delivered, expected, "{result:?}");
        assert_eq!(result.is_err(), remap && own.is_none(), "{result:?}");
    }
}

#[tokio::test]
async fn native_phone_publication_repair_excludes_a_remapped_peer_once_prepared() {
    use wacore::socket::noise_socket::SendObserver;

    let (client, _, phone) = pn_recipient_client(false).await;
    retire_peer_alias(&client, &phone).await;
    let (snapshot, revision) = client
        .persistence_manager
        .get_device_snapshot_and_account_revision();
    let scope = client.cold_lid_scope_from_snapshot(&snapshot, revision);
    let original = DmOriginalPeer {
        address: phone.clone(),
        primary: None,
    };
    let outcome = ColdLidOutcome::NativePhone(PEER_LID.into());
    let repair = client
        .filter_dm_repair_addressing(
            &phone,
            vec![phone.with_device(2)],
            Some(&outcome),
            Some(&original),
            None,
            &scope,
        )
        .await
        .unwrap();
    let fence = DmRepairFence::Native(repair.native.as_deref().unwrap());
    let observer = DmRepairFence::observer(&client, Some(fence))
        .await
        .unwrap()
        .unwrap();
    assert!(observer.requires_single_write());
    assert!(observer.permits_write());
    learn_replacement(&client, PEER_PN).await;
    assert!(observer.should_discard());
    assert!(!observer.permits_write());
    assert!(DmRepairFence::observer(&client, Some(fence)).await.is_err());
}

async fn learn_replacement(client: &Client, phone: &str) {
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
            "100000000000103",
            phone,
            client.runtime.wall_time_secs() + 100,
            crate::lid_pn_cache::LearningSource::Usync,
        ))
        .await;
    assert_eq!(
        client.lid_pn_cache.get_current_lid(phone).await.as_deref(),
        Some("100000000000103")
    );
}

#[tokio::test]
async fn native_phone_publication_rechecks_after_waiting_for_sessions() {
    let (client, transport, phone) = pn_recipient_client(false).await;
    retire_peer_alias(&client, &phone).await;
    crate::test_utils::seed_peer_session(&client, &phone).await;
    let lock = client
        .session_lock_for(phone.to_protocol_address().as_str())
        .await;
    let held = lock.lock_arc().await;
    let refs = Arc::strong_count(&lock);
    let id = "NATIVE-SESSION-REMAP";
    let send = spawn_send(&client, phone.clone(), id);
    let query = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(&client, &query, &lid_answer(&query, &phone, None)).await;
    wait_for_lock_waiter(&lock, refs).await;
    learn_replacement(&client, PEER_PN).await;
    drop(held);
    let result = send.await.unwrap();
    assert_eq!(transport.sent_count(), 1, "{result:?}");
    assert!(result.is_err());
    assert!(!client.response_waiters_guard().contains_key(id));
}

#[tokio::test]
async fn native_phone_publication_checks_only_its_own_number_in_the_writer() {
    for remap in [false, true] {
        let (client, transport, phone) = pn_recipient_client(false).await;
        retire_peer_alias(&client, &phone).await;
        crate::test_utils::seed_peer_session(&client, &phone).await;
        let id = "NATIVE-QUEUED-REMAP";
        let send = spawn_send(&client, phone.clone(), id);
        let query = request_id_of(&transport, 0).await;
        let gate = transport.hold_sends().await;
        let mut barrier = std::pin::pin!(client.send_node(NodeBuilder::new("presence").build()));
        assert!(futures::poll!(barrier.as_mut()).is_pending());
        crate::test_utils::poll_until("blocked presence", || transport.sends_started() == 2).await;
        let mut capture =
            client.wait_for_sent_node(crate::client::NodeFilter::tag("message").attr("id", id));
        crate::test_utils::answer_iq(&client, &query, &lid_answer(&query, &phone, None)).await;
        crate::test_utils::poll_until("queued phone send", || {
            matches!(capture.try_recv(), Ok(Some(_)))
        })
        .await;
        learn_replacement(&client, if remap { PEER_PN } else { "13025550104" }).await;
        drop(gate);
        barrier.await.unwrap();
        let result = send.await.unwrap();
        assert_eq!(
            transport.sent_count(),
            if remap { 2 } else { 3 },
            "{result:?}"
        );
        assert_eq!(result.is_err(), remap);
        if remap {
            assert!(!client.response_waiters_guard().contains_key(id));
        }
    }
}

#[tokio::test]
async fn migrated_repair_rechecks_the_original_phone_before_refreshing_companions() {
    check_migrated_repair(false).await;
}

#[tokio::test]
async fn migrated_repair_keeps_sender_companions_when_phone_lookup_fails() {
    check_migrated_repair(true).await;
}

async fn check_migrated_repair(fail_lookup: bool) {
    let (client, transport, phone) = pn_recipient_client(false).await;
    retire_peer_alias(&client, &phone).await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLidMigrated(true))
        .await;
    let companion = phone.with_device(2);
    crate::test_utils::seed_peer_session(&client, &companion).await;
    crate::test_utils::seed_adv_primary(&client, &phone).await;
    let own = Jid::pn(OWN_PN);
    seed_paired_roster_signer(&client).await;
    let repair = tokio::spawn({
        let client = client.clone();
        let phone = phone.clone();
        let own = own.clone();
        async move {
            let lid = Jid::lid(OWN_LID);
            let devices =
                wacore::send::ResolvedDmDevices::new(vec![phone.clone()], &own, Some(&lid));
            assert!(
                devices
                    .signal_addressing_or_init(
                        client.dm_signal_addressing(vec![phone.clone()]).await
                    )
                    .is_ok()
            );
            let addressed = DmSentFanout {
                devices: Arc::new(devices),
                primary: None,
            };
            client
                .resolve_missing_dm_devices(
                    &phone,
                    &own,
                    Some(&lid),
                    "REPAIR-PHONE",
                    &addressed,
                    &[],
                )
                .await
        }
    });
    let query = request_id_of(&transport, 0).await;
    let first = crate::test_utils::decode_sent_iq(&transport, 0).await;
    assert!(
        first
            .get()
            .get_optional_child("usync")
            .unwrap()
            .get_optional_child("query")
            .unwrap()
            .get_optional_child("lid")
            .is_some()
    );
    if fail_lookup {
        crate::test_utils::answer_iq(&client, &query, &iq_error_answer(&query, "500", "server"))
            .await;
        let (id, requested) = dm_roster_query_at(&transport, 1).await;
        assert_eq!(requested, own);
        crate::test_utils::answer_iq(&client, &id, &dm_device_list_answer(&own, Some(2))).await;
        let targets = repair.await.unwrap().unwrap();
        assert_eq!(targets.uncovered, [own.with_device(2)]);
        assert_eq!(transport.sent_count(), 2);
        return;
    }
    crate::test_utils::answer_iq(&client, &query, &lid_answer(&query, &phone, None)).await;
    for (i, subject, device) in [(1, &own, None), (2, &phone, Some(2))] {
        let (id, requested) = dm_roster_query_at(&transport, i).await;
        assert_eq!(&requested, subject);
        crate::test_utils::answer_iq(&client, &id, &dm_device_list_answer(subject, device)).await;
    }
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), repair)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(result.recipient, phone);
    assert_eq!(result.uncovered, [companion]);
    assert_eq!(
        result.cold_outcome,
        Some(ColdLidOutcome::NativePhone(PEER_LID.into()))
    );
}

#[tokio::test]
async fn historical_owner_restores_lid_session_routing_without_migration() {
    let (client, transport, phone) = pn_recipient_client(false).await;
    let lid = Jid::lid(PEER_LID);
    let backend = client.persistence_manager.backend();
    backend
        .put_lid_mapping(&wacore::store::traits::LidPnMappingEntry {
            lid: PEER_LID.into(),
            phone_number: PEER_PN.into(),
            created_at: -1,
            updated_at: -1,
            learning_source: crate::lid_pn_cache::LearningSource::MigrationSyncOld
                .as_str()
                .into(),
        })
        .await
        .unwrap();
    crate::test_utils::seed_peer_session(&client, &lid).await;
    for _ in 0..2 {
        client.lid_pn_cache.clear().await;
        let (snapshot, revision) = client
            .persistence_manager
            .get_device_snapshot_and_account_revision();
        client
            .resolve_cold_lid_for_dm_send(&phone, &snapshot, revision)
            .await
            .unwrap();
        assert_eq!(client.resolve_dm_wire_jid(&phone).await, phone);
        assert_eq!(client.resolve_encryption_jid(&phone).await, lid);
        assert!(
            !client
                .lid_pn_cache
                .has_pending_discovery_migration(PEER_PN, PEER_LID)
                .await
        );
        assert!(backend.get_devices(PEER_PN).await.unwrap().is_some());
        assert_eq!(
            backend
                .get_lid_mapping(PEER_LID)
                .await
                .unwrap()
                .unwrap()
                .updated_at,
            -1
        );
    }
    assert_eq!(transport.sent_count(), 0);
}

#[tokio::test]
async fn migrated_dm_uses_only_the_native_session_after_an_empty_live_reply() {
    let (client, transport, phone) = pn_recipient_client(false).await;
    retire_peer_alias(&client, &phone).await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLidMigrated(true))
        .await;
    crate::test_utils::seed_peer_session(&client, &phone).await;
    let send = spawn_send(&client, phone.clone(), "RETIRED-NATIVE");
    let id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(&client, &id, &lid_answer(&id, &phone, None)).await;
    tokio::time::timeout(std::time::Duration::from_secs(5), send)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let message = crate::test_utils::decode_sent_iq(&transport, 1).await;
    assert_eq!(message.get().tag, "message");
    assert_eq!(message.get().attrs().optional_jid("to"), Some(phone));
    assert_eq!(transport.sent_count(), 2);
}

#[tokio::test]
async fn unmigrated_dm_requeries_the_number_behind_a_retired_alias() {
    let (client, transport, retired_phone) = pn_recipient_client(false).await;
    let lid = Jid::lid(PEER_LID);
    retire_peer_alias(&client, &retired_phone).await;
    assert!(!client.is_lid_migrated().await);
    let route = tokio::spawn({
        let client = client.clone();
        let retired_phone = retired_phone.clone();
        let lid = lid.clone();
        async move {
            let (snapshot, revision) = client
                .persistence_manager
                .get_device_snapshot_and_account_revision();
            let scope = client.cold_lid_scope_from_snapshot(&snapshot, revision);
            client
                .resolve_cached_dm_lid(&retired_phone, &lid.user, &scope)
                .await
        }
    });
    let request = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request,
        &lid_answer(&request, &retired_phone, None),
    )
    .await;
    assert_eq!(
        route.await.unwrap().unwrap(),
        Some(ColdLidOutcome::NativePhone(lid.user.clone()))
    );

    client
        .persistence_manager
        .process_command(DeviceCommand::SetLidMigrated(true))
        .await;
    let (snapshot, revision) = client
        .persistence_manager
        .get_device_snapshot_and_account_revision();
    let scope = client.cold_lid_scope_from_snapshot(&snapshot, revision);
    assert_eq!(
        client
            .resolve_cached_dm_lid(&retired_phone, &lid.user, &scope)
            .await
            .unwrap(),
        Some(ColdLidOutcome::RetiredAlias(lid.user))
    );
}

#[tokio::test]
async fn migrated_dm_requeries_a_retired_phone_with_no_durable_owner() {
    let (client, transport, phone) = pn_recipient_client(false).await;
    retire_peer_alias(&client, &phone).await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLidMigrated(true))
        .await;
    let (snapshot, revision) = client
        .persistence_manager
        .get_device_snapshot_and_account_revision();
    let lookup = tokio::spawn({
        let client = client.clone();
        let phone = phone.clone();
        async move {
            client
                .resolve_cold_lid_for_dm_send(&phone, &snapshot, revision)
                .await
        }
    });
    let request = request_id_of(&transport, 0).await;
    let next = "100000000000103";
    crate::test_utils::answer_iq(&client, &request, &lid_answer(&request, &phone, Some(next)))
        .await;
    assert_eq!(
        lookup.await.unwrap().unwrap(),
        Some(ColdLidOutcome::Resolved(next.into()))
    );
}

#[tokio::test]
async fn empty_live_answer_cannot_authorize_a_retired_chat() {
    let (client, _, phone) = pn_recipient_client(false).await;
    retire_peer_alias(&client, &phone).await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLidMigrated(true))
        .await;
    let (snapshot, revision) = client
        .persistence_manager
        .get_device_snapshot_and_account_revision();
    let scope = client.cold_lid_scope_from_snapshot(&snapshot, revision);
    let wire = client.resolve_dm_wire_jid(&phone).await;
    assert_eq!(wire, Jid::lid(PEER_LID));
    let devices = std::slice::from_ref(&wire);
    let route = client
        .confirm_dm_phone_route(
            &phone,
            &wire,
            Some(&ColdLidOutcome::AnsweredNoLid),
            devices,
            devices,
            &scope,
        )
        .await;
    assert!(route.is_err());
}
