use super::*;

const OWN_PN: &str = "13025550101";
const OWN_LID: &str = "100000000000101";
const PEER_PN: &str = "13025550102";
const PEER_LID: &str = "100000000000102";

fn text_msg() -> wa::Message {
    let mut message = wa::Message::default();
    message.conversation = Some("hello".into());
    message
}

/// An IQ client with own PN/LID/account and seeded device lists for the
/// peer PN and self, so a send resolves its fan-out from the registry
/// without a warm-up IQ. No LID mapping and (unless asked) no session for
/// the peer.
async fn pn_recipient_client(
    seed_session: bool,
) -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
    Jid,
) {
    pn_recipient_client_with_cache(seed_session, crate::cache_config::CacheConfig::default()).await
}

async fn pn_recipient_client_with_cache(
    seed_session: bool,
    config: crate::cache_config::CacheConfig,
) -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
    Jid,
) {
    let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
        crate::test_utils::create_test_backend().await,
        Arc::new(crate::runtime_impl::TokioRuntime),
        config,
    )
    .await;
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let own_pn: Jid = format!("{OWN_PN}@s.whatsapp.net").parse().unwrap();
    let own_lid: Jid = format!("{OWN_LID}@lid").parse().unwrap();
    let peer_pn: Jid = format!("{PEER_PN}@s.whatsapp.net").parse().unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(own_pn.clone())))
        .await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(own_lid)))
        .await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetAccount(Some(peer_test_account_proto())))
        .await;
    for user in [Arc::from(PEER_PN), Arc::from(OWN_PN)] {
        client
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user,
                devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();
    }
    client.enter_live_mode_for_tests();
    if seed_session {
        crate::test_utils::seed_peer_session(&client, &peer_pn).await;
    }
    (client, transport, peer_pn)
}

#[tokio::test]
async fn unmigrated_dm_can_send_with_a_native_session_after_retired_alias_lookup() {
    let (client, transport, retired_phone) = pn_recipient_client(false).await;
    retire_peer_alias(&client, &retired_phone).await;
    client
        .persistence_manager
        .backend()
        .store_received_tc_token(
            PEER_LID,
            &wacore::types::byte_roles::TcToken::from_vec(vec![0x81, 0x02, 0xfe]),
            wacore::time::now_secs(),
        )
        .await
        .unwrap();
    crate::test_utils::seed_peer_session(&client, &retired_phone).await;
    let send = spawn_send(&client, retired_phone.clone(), "RETIRED_ALIAS_NATIVE_PHONE");
    let request = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request,
        &lid_answer(&request, &retired_phone, None),
    )
    .await;

    tokio::time::timeout(std::time::Duration::from_secs(5), send)
        .await
        .expect("send must finish with the native session")
        .expect("send task")
        .expect("the retired alias cannot block the native PN session");
    let outgoing = crate::test_utils::decode_sent_iq(&transport, 1).await;
    assert_eq!(outgoing.get().tag, "message");
    assert_eq!(
        outgoing.get().attrs().optional_jid("to"),
        Some(retired_phone)
    );
    assert!(outgoing.get().get_optional_child("tctoken").is_none());
    assert!(outgoing.get().get_optional_child("cstoken").is_none());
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

async fn retire_peer_alias(client: &Client, old_phone: &Jid) {
    for phone in [old_phone.user.as_str(), "13025550109"] {
        client
            .add_lid_pn_mapping(PEER_LID, phone, crate::lid_pn_cache::LearningSource::Usync)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn retired_alias_empty_reply_respects_a_pair_learned_during_lookup() {
    let (client, transport, peer) = pn_recipient_client(false).await;
    retire_peer_alias(&client, &peer).await;
    let lookup = tokio::spawn({
        let client = client.clone();
        let peer = peer.clone();
        async move {
            let (snapshot, revision) = client
                .persistence_manager
                .get_device_snapshot_and_account_revision();
            let scope = client.cold_lid_scope_from_snapshot(&snapshot, revision);
            client.resolve_cached_dm_lid(&peer, PEER_LID, &scope).await
        }
    });
    let request = request_id_of(&transport, 0).await;
    let new_lid = "100000000000103";
    client
        .add_lid_pn_mapping(
            new_lid,
            &peer.user,
            crate::lid_pn_cache::LearningSource::Usync,
        )
        .await
        .unwrap();
    crate::test_utils::answer_iq(&client, &request, &lid_answer(&request, &peer, None)).await;
    assert_eq!(
        lookup.await.unwrap().unwrap(),
        Some(ColdLidOutcome::Resolved(new_lid.into()))
    );
}

#[tokio::test]
async fn native_phone_repair_keeps_eligible_companions_after_an_empty_lid_reply() {
    let (client, transport, peer) = pn_recipient_client(false).await;
    retire_peer_alias(&client, &peer).await;
    let own = Jid::pn(OWN_PN);
    let own_companion = own.with_device(2);
    seed_paired_roster_signer(&client).await;
    let own_list = dm_device_list_answer(&own, Some(2));
    let repair = tokio::spawn({
        let client = client.clone();
        let peer = peer.clone();
        async move {
            let own_lid = Jid::lid(OWN_LID);
            let addressed = DmSentFanout {
                devices: Arc::new(wacore::send::ResolvedDmDevices::new(
                    vec![peer.clone()],
                    &own,
                    Some(&own_lid),
                )),
                primary: None,
            };
            client
                .resolve_missing_dm_devices(
                    &peer,
                    &own,
                    Some(&own_lid),
                    "NATIVE_PHONE_REPAIR",
                    &addressed,
                    &[],
                )
                .await
        }
    });
    let query = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(&client, &query, &lid_answer(&query, &peer, None)).await;
    let (refresh, requested) = dm_roster_query_at(&transport, 1).await;
    assert_eq!(requested, Jid::pn(OWN_PN));
    crate::test_utils::answer_iq(&client, &refresh, &own_list).await;
    let (peer_refresh, requested) = dm_roster_query_at(&transport, 2).await;
    assert_eq!(requested, peer);
    let empty = NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list").build()])
            .build()])
        .build();
    crate::test_utils::answer_iq(&client, &peer_refresh, &empty).await;
    let repair = tokio::time::timeout(std::time::Duration::from_secs(5), repair)
        .await
        .expect("repair finishes after refreshing the roster")
        .expect("repair task")
        .expect("the sender has another device to reach");
    assert_eq!(repair.recipient, peer);
    assert_eq!(repair.uncovered, vec![own_companion]);
}

#[tokio::test]
async fn empty_reply_survives_eviction_of_the_retired_forward_entry() {
    let (client, transport, peer) = pn_recipient_client(false).await;
    retire_peer_alias(&client, &peer).await;
    let lookup = tokio::spawn({
        let client = client.clone();
        let peer = peer.clone();
        async move {
            let (snapshot, revision) = client
                .persistence_manager
                .get_device_snapshot_and_account_revision();
            let scope = client.cold_lid_scope_from_snapshot(&snapshot, revision);
            client.resolve_cached_dm_lid(&peer, PEER_LID, &scope).await
        }
    });
    let request = request_id_of(&transport, 0).await;
    client
        .lid_pn_cache
        .evict_forward_for_tests(&peer.user)
        .await;
    crate::test_utils::answer_iq(&client, &request, &lid_answer(&request, &peer, None)).await;
    assert_eq!(
        lookup.await.unwrap().unwrap(),
        Some(ColdLidOutcome::NativePhone(PEER_LID.into()))
    );
}

#[tokio::test]
async fn native_phone_repair_does_not_replace_the_original_peer_session() {
    let (client, _, peer) = pn_recipient_client(false).await;
    retire_peer_alias(&client, &peer).await;
    let own_companion = Jid::pn(OWN_PN).with_device(2);
    let (snapshot, revision) = client
        .persistence_manager
        .get_device_snapshot_and_account_revision();
    let scope = client.cold_lid_scope_from_snapshot(&snapshot, revision);
    let peer_companion = peer.with_device(3);
    let route = ColdLidOutcome::NativePhone(PEER_LID.into());
    let original = DmOriginalPeer {
        address: Jid::lid(PEER_LID),
        primary: None,
    };
    let eligible = client
        .filter_dm_repair_addressing(
            &peer,
            vec![peer_companion, own_companion.clone()],
            Some(&route),
            Some(&original),
            None,
            &scope,
        )
        .await
        .unwrap();
    assert!(!eligible.has_peer);
    assert_eq!(eligible.devices, vec![own_companion]);
}

#[tokio::test]
async fn repair_can_upgrade_native_phone_sessions_with_a_matching_primary_anchor() {
    let (client, _, peer) = pn_recipient_client(false).await;
    let lid = Jid::lid(PEER_LID);
    crate::test_utils::seed_adv_primary(&client, &peer).await;
    let (snapshot, revision) = client
        .persistence_manager
        .get_device_snapshot_and_account_revision();
    let scope = client.cold_lid_scope_from_snapshot(&snapshot, revision);
    let pn_key = client
        .scoped_dm_primary_key(&peer, &scope)
        .await
        .unwrap()
        .unwrap();
    let epoch = client
        .signal_cache
        .identity_continuity
        .primary_snapshot()
        .unwrap();
    let original = DmOriginalPeer {
        address: peer.clone(),
        primary: Some((pn_key, epoch)),
    };
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::new(
            PEER_LID,
            peer.user.as_str(),
            crate::lid_pn_cache::LearningSource::Usync,
        ))
        .await;
    let wire = peer.with_device(2);
    assert!(
        client
            .dm_repair_lid_upgrade(&peer, &peer, &pn_key, epoch, &scope)
            .await
            .unwrap()
            .is_none()
    );
    crate::test_utils::seed_adv_primary(&client, &lid).await;
    let upgrade = client
        .dm_repair_lid_upgrade(&peer, &peer, &pn_key, epoch, &scope)
        .await
        .unwrap()
        .expect("same primary identity authorizes a new address");
    let with_anchor = client
        .filter_dm_repair_addressing(
            &peer,
            vec![wire.clone()],
            None,
            Some(&original),
            Some(&upgrade),
            &scope,
        )
        .await
        .unwrap();
    assert!(with_anchor.has_peer);
    assert_eq!(with_anchor.devices, vec![wire.clone()]);
    assert_eq!(with_anchor.encryption, vec![lid.with_device(2)]);
    assert_eq!(
        devices_missed_by_send(
            &[wire.clone(), peer.with_device(3)],
            &[wire],
            &[lid.with_device(2), lid.with_device(3), lid.with_device(4)],
            Some(&upgrade),
        ),
        [lid.with_device(2), lid.with_device(4)],
    );
    let _retired = client
        .signal_cache
        .identity_continuity
        .changing_primary([lid.user.as_str()]);
    assert!(!upgrade.identity_is_current(&client));
}

#[tokio::test]
async fn native_phone_refresh_rejects_an_unsigned_roster_without_using_saved_devices() {
    let (client, transport, peer) = pn_recipient_client(false).await;
    retire_peer_alias(&client, &peer).await;
    let own = Jid::pn(OWN_PN);
    let refresh = tokio::spawn({
        let client = client.clone();
        let peer = peer.clone();
        let own = own.clone();
        async move { client.refresh_dm_native_phone_roster(&peer, &own).await }
    });
    let own_request = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(&client, &own_request, &dm_device_list_answer(&own, None)).await;
    let peer_request = request_id_of(&transport, 1).await;
    crate::test_utils::answer_iq(&client, &peer_request, &dm_device_list_answer(&peer, None)).await;
    assert!(refresh.await.unwrap().unwrap().is_empty());
}

#[tokio::test]
async fn native_phone_refresh_requires_a_companion_index_in_the_current_signature() {
    use wacore::store::traits::{DeviceInfo, DeviceListRecord};

    let (client, transport, peer) = pn_recipient_client(false).await;
    retire_peer_alias(&client, &peer).await;
    crate::test_utils::seed_adv_primary(&client, &peer).await;
    client
        .persistence_manager
        .backend()
        .update_device_list(DeviceListRecord {
            user: peer.user.as_str().into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(2, Some(2))].into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: Some(1),
        })
        .await
        .unwrap();

    let own = Jid::pn(OWN_PN);
    let refresh = tokio::spawn({
        let client = client.clone();
        let peer = peer.clone();
        let own = own.clone();
        async move { client.refresh_dm_native_phone_roster(&peer, &own).await }
    });
    let (id, subject) = dm_roster_query_at(&transport, 0).await;
    assert_eq!(subject, own);
    crate::test_utils::answer_iq(&client, &id, &dm_device_list_answer(&own, None)).await;

    let (id, subject) = dm_roster_query_at(&transport, 1).await;
    assert_eq!(subject, peer);
    let reply = dm_device_list_answer_with_indexes(&peer, Some(2), |indexes| {
        indexes.current_index = Some(1);
        indexes.valid_indexes = vec![0, 1];
    });
    crate::test_utils::answer_iq(&client, &id, &reply).await;
    assert_eq!(refresh.await.unwrap().unwrap(), [peer]);
}

async fn seed_paired_roster_signer(client: &Client) {
    let mut account = peer_test_account_proto();
    account.account_signature_key = Some(
        crate::test_utils::adv_test_account()
            .public_key
            .public_key_bytes()
            .to_vec(),
    );
    client
        .persistence_manager
        .process_command(DeviceCommand::SetAccount(Some(account)))
        .await;
}

fn dm_device_list_answer(user: &Jid, companion: Option<u16>) -> Node {
    dm_device_list_answer_with_indexes(user, companion, |_| {})
}

fn dm_device_list_answer_with_indexes(
    user: &Jid,
    companion: Option<u16>,
    update_indexes: impl FnOnce(&mut wa::ADVKeyIndexList),
) -> Node {
    let mut devices = vec![NodeBuilder::new("device").attr("id", "0").build()];
    let mut children = Vec::new();
    if let Some(companion) = companion {
        devices.push(
            NodeBuilder::new("device")
                .attr("id", companion.to_string())
                .attr("key-index", companion.to_string())
                .build(),
        );
        let mut indexes = wa::ADVKeyIndexList::default();
        indexes.raw_id = Some(1);
        indexes.timestamp = Some(wacore::time::now_secs().try_into().unwrap());
        indexes.current_index = Some(u32::from(companion));
        indexes.valid_indexes = vec![0, u32::from(companion)];
        update_indexes(&mut indexes);
        let signature = crate::test_utils::sign_adv_key_index(
            waproto::codec::adv_key_index_list_to_vec(&indexes),
        );
        children.push(
            NodeBuilder::new("key-index-list")
                .attr("ts", indexes.timestamp.unwrap().to_string())
                .bytes(signature.into_vec())
                .build(),
        );
    }
    children.push(NodeBuilder::new("device-list").children(devices).build());
    NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list")
                .children([NodeBuilder::new("user")
                    .attr("jid", user)
                    .children([NodeBuilder::new("devices").children(children).build()])
                    .build()])
                .build()])
            .build()])
        .build()
}

#[tokio::test]
async fn failed_phone_cache_read_keeps_a_server_confirmed_native_session() {
    let store = Arc::new(crate::test_utils::MappingReadFault::default());
    let config = crate::cache_config::CacheConfig::default().with_cache_stores(
        crate::cache_config::CacheStores::default().with_lid_pn_cache(store.clone()),
    );
    let (client, transport, phone) = pn_recipient_client_with_cache(true, config).await;
    store.fail_reads("lid_pn_by_pn", Some(&phone.user));
    let send = spawn_send(&client, phone.clone(), "NATIVE_PHONE_CACHE_UNAVAILABLE");
    let id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(&client, &id, &lid_answer(&id, &phone, None)).await;
    tokio::time::timeout(std::time::Duration::from_secs(5), send)
        .await
        .expect("an existing verified PN session needs no prekey lookup")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn failed_phone_cache_read_keeps_own_companion_repair() {
    let store = Arc::new(crate::test_utils::MappingReadFault::default());
    let config = crate::cache_config::CacheConfig::default().with_cache_stores(
        crate::cache_config::CacheStores::default().with_lid_pn_cache(store.clone()),
    );
    let (client, transport, peer) = pn_recipient_client_with_cache(false, config).await;
    let own = Jid::pn(OWN_PN);
    let companion = own.with_device(2);
    seed_paired_roster_signer(&client).await;
    store.fail_reads("lid_pn_by_pn", Some(&peer.user));
    let repair = tokio::spawn({
        let client = client.clone();
        let peer = peer.clone();
        let own = own.clone();
        async move {
            let addressed = DmSentFanout {
                devices: Arc::new(wacore::send::ResolvedDmDevices::new(
                    vec![peer.clone()],
                    &own,
                    None,
                )),
                primary: None,
            };
            client
                .resolve_missing_dm_devices(
                    &peer,
                    &own,
                    None,
                    "CACHE_UNAVAILABLE_REPAIR",
                    &addressed,
                    &[],
                )
                .await
        }
    });
    let (id, requested) = dm_roster_query_at(&transport, 0).await;
    assert_eq!(requested, own);
    let own_roster = dm_device_list_answer(&own, Some(2));
    crate::test_utils::answer_iq(&client, &id, &own_roster).await;
    let targets = tokio::time::timeout(std::time::Duration::from_secs(5), repair)
        .await
        .unwrap()
        .unwrap()
        .expect("the sender roster can still refresh");
    assert_eq!(targets.uncovered, [companion]);
    assert_eq!(transport.sent_count(), 1);
}

#[tokio::test]
async fn cold_status_sender_roster_queries_the_paired_phone() {
    assert_status_sender_phone_query(StatusSenderChange::None).await;
}

#[tokio::test]
async fn cold_status_sender_roster_cannot_publish_after_repairing() {
    assert_status_sender_phone_query(StatusSenderChange::Repaired).await;
}

#[tokio::test]
async fn cold_status_sender_roster_retries_after_registry_change() {
    assert_status_sender_phone_query(StatusSenderChange::Registry).await;
}

#[tokio::test]
async fn cold_status_sender_roster_uses_committed_devices_after_cache_failure() {
    assert_status_sender_phone_query(StatusSenderChange::CacheWrite).await;
}

#[tokio::test]
async fn cold_status_sender_roster_cannot_publish_after_linked_device_changes() {
    assert_status_sender_phone_query(StatusSenderChange::Device).await;
}

#[tokio::test]
async fn cold_status_sender_roster_rereads_saved_devices_after_omitted_retry() {
    assert_status_sender_phone_query(StatusSenderChange::OmittedRetry).await;
}

#[tokio::test]
async fn cold_status_sender_roster_releases_read_when_paired_device_changes() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
    let enabled = Arc::new(AtomicBool::new(false));
    let (_release, gate) = async_channel::unbounded();
    let (entered, parked) = async_channel::unbounded();
    backend.gate_method = "get_devices_batch";
    backend.gate_enabled = Some(enabled.clone());
    backend.gate = Some(gate);
    backend.entered = Some(entered);
    let (client, transport) =
        crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn(OWN_PN).with_device(1);
    let lid = Jid::lid(OWN_LID).with_device(1);
    for command in [
        DeviceCommand::SetId(Some(phone.clone())),
        DeviceCommand::SetLid(Some(lid.clone())),
    ] {
        client.persistence_manager.process_command(command).await;
    }

    let revision = client
        .persistence_manager
        .lock_published_snapshot()
        .account_revision();
    let lookup = tokio::spawn({
        let client = client.clone();
        let phone = phone.clone();
        let lid = lid.clone();
        async move {
            client
                .resolve_status_sender_devices(StatusSender {
                    phone: &phone,
                    lid: &lid,
                    revision,
                })
                .await
        }
    });
    let id = request_id_of(&transport, 0).await;
    enabled.store(true, Ordering::Release);
    crate::test_utils::answer_iq(&client, &id, &omitted_status_roster_answer()).await;
    tokio::time::timeout(std::time::Duration::from_secs(5), parked.recv())
        .await
        .expect("omitted sender lookup reads the saved roster")
        .unwrap();

    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(lid.with_device(4))))
        .await;
    let error = tokio::time::timeout(std::time::Duration::from_secs(5), lookup)
        .await
        .expect("device correction cancels a stalled roster read")
        .unwrap()
        .unwrap_err();
    assert!(matches!(
        error.kind(),
        crate::usync::DeviceSyncErrorKind::StaleDeviceResponse
    ));
    drop(
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.device_topology.lock_registry(),
        )
        .await
        .expect("cancelled roster read releases registry admission"),
    );
}

fn omitted_status_roster_answer() -> Node {
    NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list").build()])
            .build()])
        .build()
}

#[tokio::test]
async fn cold_status_sender_roster_rejects_phone_device_replaced_before_query() {
    assert_status_sender_phone_query(StatusSenderChange::BeforeQueryPhoneDevice).await;
}

#[tokio::test]
async fn cold_status_sender_roster_rejects_account_replaced_before_query() {
    assert_status_sender_phone_query(StatusSenderChange::BeforeQueryAccount).await;
}

#[tokio::test]
async fn cold_status_sender_roster_uses_host_cache_after_omitted_retry() {
    assert_status_sender_phone_query(StatusSenderChange::OmittedRetryHostCache).await;
}

#[derive(Clone, Copy)]
enum StatusSenderChange {
    None,
    Repaired,
    Device,
    Registry,
    OmittedRetry,
    CacheWrite,
    BeforeQueryPhoneDevice,
    BeforeQueryAccount,
    OmittedRetryHostCache,
}

async fn assert_status_sender_phone_query(change: StatusSenderChange) {
    let use_host_cache = matches!(
        change,
        StatusSenderChange::CacheWrite | StatusSenderChange::OmittedRetryHostCache
    );
    let durable_read_fails = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let failing_cache =
        use_host_cache.then(|| Arc::new(crate::test_utils::FailingCacheStore::default()));
    let (client, transport) = match &failing_cache {
        Some(cache) => {
            let config = crate::cache_config::CacheConfig::default().with_cache_stores(
                crate::cache_config::CacheStores::default()
                    .with_device_registry_cache(cache.clone()),
            );
            let backend: Arc<dyn wacore::store::traits::Backend> =
                if matches!(change, StatusSenderChange::OmittedRetryHostCache) {
                    let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
                    backend.fail_before_method =
                        Some(("get_devices_batch", durable_read_fails.clone()));
                    Arc::new(backend)
                } else {
                    crate::test_utils::create_test_backend().await
                };
            crate::test_utils::create_iq_test_client_with_runtime_and_config(
                backend,
                Arc::new(crate::runtime_impl::TokioRuntime),
                config,
            )
            .await
        }
        None => crate::test_utils::create_iq_test_client().await,
    };
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn(OWN_PN).with_device(1);
    let lid = Jid::lid(OWN_LID).with_device(1);
    for command in [
        DeviceCommand::SetId(Some(phone.clone())),
        DeviceCommand::SetLid(Some(lid.clone())),
    ] {
        client.persistence_manager.process_command(command).await;
    }
    crate::test_utils::seed_adv_primary(&client, &phone).await;
    let wire_phone = phone.to_non_ad();
    let revision = client
        .persistence_manager
        .lock_published_snapshot()
        .account_revision();
    if let Some(command) = match change {
        StatusSenderChange::BeforeQueryPhoneDevice => {
            Some(DeviceCommand::SetId(Some(phone.with_device(4))))
        }
        StatusSenderChange::BeforeQueryAccount => {
            Some(DeviceCommand::SetAccount(Some(peer_test_account_proto())))
        }
        _ => None,
    } {
        client.persistence_manager.process_command(command).await;
        let info = wacore::client::context::GroupRoutingInfo::with_lid_to_pn_map(
            vec![lid.to_non_ad()],
            AddressingMode::Lid,
            [(lid.user.clone(), wire_phone)].into_iter().collect(),
        );
        let error = client
            .resolve_status_skdm_targets(
                "status@broadcast",
                &info,
                StatusSender {
                    phone: &phone,
                    lid: &lid,
                    revision,
                },
                crate::cache::Freshness::Refresh,
                true,
            )
            .await
            .unwrap_err();
        assert!(matches!(
            error.kind(),
            crate::usync::DeviceSyncErrorKind::StaleDeviceResponse
        ));
        assert_eq!(transport.sent_count(), 0);
        return;
    }
    let result = tokio::spawn({
        let client = client.clone();
        let phone = phone.clone();
        let lid = lid.clone();
        async move {
            client
                .resolve_status_sender_devices(StatusSender {
                    phone: &phone,
                    lid: &lid,
                    revision,
                })
                .await
        }
    });
    let iq = crate::test_utils::decode_sent_iq(&transport, 0).await;
    let usync = iq.get().get_optional_child("usync").unwrap();
    let list = usync.get_optional_child("list").unwrap();
    let requested: Vec<_> = list
        .children()
        .unwrap()
        .iter()
        .map(|user| user.attrs().optional_jid("jid").unwrap())
        .collect();
    assert_eq!(requested.as_slice(), std::slice::from_ref(&wire_phone));
    let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
    let new_lid = Jid::lid("100000000000197");
    match change {
        StatusSenderChange::Repaired => {
            client
                .persistence_manager
                .process_command(DeviceCommand::SetLid(Some(new_lid.clone())))
                .await;
        }
        StatusSenderChange::Registry => {
            let guard = client.device_topology.lock_registry().await;
            client
                .device_topology
                .record_registry(&guard, [phone.user.as_str()]);
        }
        StatusSenderChange::Device => {
            client
                .persistence_manager
                .process_command(DeviceCommand::SetLid(Some(lid.with_device(4))))
                .await;
        }
        StatusSenderChange::OmittedRetry | StatusSenderChange::OmittedRetryHostCache => {
            use wacore::store::traits::{DeviceInfo, DeviceListRecord};

            client
                .update_device_list(DeviceListRecord {
                    user: lid.user.as_str().into(),
                    devices: [DeviceInfo::new(0, None), DeviceInfo::new(2, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                })
                .await
                .unwrap();
        }
        StatusSenderChange::CacheWrite => failing_cache
            .as_ref()
            .unwrap()
            .fail_set
            .store(true, std::sync::atomic::Ordering::Release),
        StatusSenderChange::None
        | StatusSenderChange::BeforeQueryPhoneDevice
        | StatusSenderChange::BeforeQueryAccount => {}
    }
    let answer = dm_device_list_answer(&wire_phone, Some(2));
    crate::test_utils::answer_iq(&client, &id, &answer).await;
    match change {
        StatusSenderChange::Registry => {
            let retry = request_id_of(&transport, 1).await;
            crate::test_utils::answer_iq(&client, &retry, &answer).await;
        }
        StatusSenderChange::OmittedRetry | StatusSenderChange::OmittedRetryHostCache => {
            let retry = request_id_of(&transport, 1).await;
            if matches!(change, StatusSenderChange::OmittedRetryHostCache) {
                durable_read_fails.store(true, std::sync::atomic::Ordering::Release);
            }
            crate::test_utils::answer_iq(&client, &retry, &omitted_status_roster_answer()).await;
        }
        _ => {}
    }
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), result)
        .await
        .expect("the PN query resolves the sender's status roster")
        .unwrap();
    if matches!(
        change,
        StatusSenderChange::Repaired | StatusSenderChange::Device
    ) {
        assert!(result.is_err());
        for address in [&phone, &lid, &new_lid] {
            assert!(
                client
                    .get_native_devices_from_registry(address)
                    .await
                    .is_none()
            );
        }
        return;
    }
    let devices = result.unwrap();
    assert!(devices.contains(&lid.with_device(2)));
    assert!(devices.iter().all(|device| device.is_same_chat_as(&lid)));
}

#[tokio::test]
async fn lid_retry_phone_hint_stops_when_its_durable_read_outlives_the_connection() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
    let enabled = Arc::new(AtomicBool::new(false));
    let (_release, gate) = async_channel::unbounded();
    let (entered, parked) = async_channel::unbounded();
    backend.gate_method = "get_pn_mapping";
    backend.gate_enabled = Some(enabled.clone());
    backend.gate = Some(gate);
    backend.entered = Some(entered);
    let (client, _) =
        crate::test_utils::create_iq_test_client_with_backend(Arc::new(backend)).await;
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    client
        .add_lid_pn_mapping(
            PEER_LID,
            PEER_PN,
            crate::lid_pn_cache::LearningSource::Usync,
        )
        .await
        .unwrap();

    enabled.store(true, Ordering::Release);
    let lookup = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .resolve_current_peer_recipient_pn(&Jid::lid(PEER_LID))
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), parked.recv())
        .await
        .expect("the hint reads the durable verdict")
        .unwrap();
    client.notify_connection_shutdown();
    let result = tokio::time::timeout(Duration::from_secs(5), lookup)
        .await
        .expect("the hint lookup stops before the backend resumes")
        .unwrap();
    assert!(matches!(
        result,
        Err(SendError::Client(ClientError::StaleConnectionGeneration))
    ));
}

async fn request_id_of(
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    index: usize,
) -> String {
    let iq = crate::test_utils::decode_sent_iq(transport, index).await;
    iq.get()
        .attrs()
        .optional_string("id")
        .expect("the IQ carries an id")
        .into_owned()
}

async fn dm_roster_query_at(
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    index: usize,
) -> (String, Jid) {
    let decoded = crate::test_utils::decode_sent_iq(transport, index).await;
    let node = decoded.get();
    assert_eq!(node.tag, "iq");
    assert_eq!(
        node.attrs().optional_string("xmlns").as_deref(),
        Some("usync")
    );
    let usync = node.get_optional_child("usync").unwrap();
    assert!(
        usync
            .get_optional_child("query")
            .and_then(|query| query.get_optional_child("devices"))
            .is_some()
    );
    let list = usync.get_optional_child("list").unwrap();
    let mut users = list.get_children_by_tag("user");
    let user = users.next().unwrap().attrs().optional_jid("jid").unwrap();
    assert!(users.next().is_none());
    (
        node.attrs().optional_string("id").unwrap().into_owned(),
        user,
    )
}

/// A usync `<lid>` answer for `peer`: a mapping when `lid` is set, an
/// answered-but-empty result when it is not.
fn lid_answer(request_id: &str, peer: &Jid, lid: Option<&str>) -> Node {
    let lid_node = match lid {
        Some(lid) => NodeBuilder::new("lid")
            .attr("val", format!("{lid}@lid"))
            .build(),
        None => NodeBuilder::new("lid").build(),
    };
    NodeBuilder::new("iq")
        .attr("id", request_id)
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list")
                .children([NodeBuilder::new("user")
                    .attr("jid", peer.to_string())
                    .children([lid_node])
                    .build()])
                .build()])
            .build()])
        .build()
}

/// A usync answer carrying a per-user `<lid>` error for `peer`: the server
/// answered the IQ but refused this user, which is a failed lookup for the
/// number, not an answered-empty mapping.
fn lid_error_answer(request_id: &str, peer: &Jid) -> Node {
    let lid_node = NodeBuilder::new("lid")
        .children([NodeBuilder::new("error")
            .attr("code", "500")
            .attr("text", "server")
            .build()])
        .build();
    NodeBuilder::new("iq")
        .attr("id", request_id)
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list")
                .children([NodeBuilder::new("user")
                    .attr("jid", peer.to_string())
                    .children([lid_node])
                    .build()])
                .build()])
            .build()])
        .build()
}

fn iq_error_answer(request_id: &str, code: &str, text: &str) -> Node {
    NodeBuilder::new("iq")
        .attr("id", request_id)
        .attr("type", "error")
        .children([NodeBuilder::new("error")
            .attr("code", code)
            .attr("text", text)
            .build()])
        .build()
}

fn spawn_send(
    client: &Arc<Client>,
    peer: Jid,
    id: &str,
) -> tokio::task::JoinHandle<Result<Option<RecipientFanout>, SendError>> {
    let client = client.clone();
    let id = id.to_string();
    tokio::spawn(async move {
        client
            .send_message_impl(
                peer,
                &text_msg(),
                SendPipelineOptions {
                    request_id: Some(&id),
                    ..Default::default()
                },
            )
            .await
    })
}

#[tokio::test]
async fn cold_lid_query_reports_whether_the_server_answered() {
    // Answered with a LID.
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    let query = {
        let client = client.clone();
        let peer = peer_pn.clone();
        let (device, account_revision) = client
            .persistence_manager
            .get_device_snapshot_and_account_revision();
        tokio::spawn(async move {
            let scope = client.cold_lid_scope_from_snapshot(&device, account_revision);
            client.cold_query_lid_for_pn(&peer, &scope).await
        })
    };
    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, Some(PEER_LID)),
    )
    .await;
    assert_eq!(
        query.await.expect("query task").expect("cold query"),
        ColdLidOutcome::Resolved(PEER_LID.into())
    );

    // Answered with no LID.
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    let query = {
        let client = client.clone();
        let peer = peer_pn.clone();
        let (device, account_revision) = client
            .persistence_manager
            .get_device_snapshot_and_account_revision();
        tokio::spawn(async move {
            let scope = client.cold_lid_scope_from_snapshot(&device, account_revision);
            client.cold_query_lid_for_pn(&peer, &scope).await
        })
    };
    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, None),
    )
    .await;
    assert_eq!(
        query.await.expect("query task").expect("cold query"),
        ColdLidOutcome::AnsweredNoLid
    );

    // The query itself failed.
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    let query = {
        let client = client.clone();
        let peer = peer_pn.clone();
        let (device, account_revision) = client
            .persistence_manager
            .get_device_snapshot_and_account_revision();
        tokio::spawn(async move {
            let scope = client.cold_lid_scope_from_snapshot(&device, account_revision);
            client.cold_query_lid_for_pn(&peer, &scope).await
        })
    };
    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &iq_error_answer(&request_id, "500", "server"),
    )
    .await;
    assert_eq!(
        query.await.expect("query task").expect("cold query"),
        ColdLidOutcome::Failed
    );

    // Answered with a per-user error: still a failed lookup, never the
    // answered-empty outcome the typed gate keys on.
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    let query = {
        let client = client.clone();
        let peer = peer_pn.clone();
        let (device, account_revision) = client
            .persistence_manager
            .get_device_snapshot_and_account_revision();
        tokio::spawn(async move {
            let scope = client.cold_lid_scope_from_snapshot(&device, account_revision);
            client.cold_query_lid_for_pn(&peer, &scope).await
        })
    };
    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_error_answer(&request_id, &peer_pn),
    )
    .await;
    assert_eq!(
        query.await.expect("query task").expect("cold query"),
        ColdLidOutcome::Failed
    );
}

/// Answered-empty with no PN session fails typed before any prekey IQ.
#[tokio::test]
async fn pn_recipient_answered_no_lid_without_session_fails_typed_before_prekey_fetch() {
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    let send = spawn_send(&client, peer_pn.clone(), "PN_NO_LID_SEND");

    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, None),
    )
    .await;

    let err = send
        .await
        .expect("send task")
        .expect_err("answered-empty without a session must not reach the prekey fetch");
    assert!(
        matches!(err, SendError::RecipientNoLid(ref jid) if *jid == peer_pn),
        "expected RecipientNoLid, got {err:?}"
    );
    assert_eq!(
        transport.sent_count(),
        1,
        "only the LID lookup IQ may be on the wire; no encrypt IQ was issued"
    );
}

/// A failed LID lookup is transient: the historical PN fallback runs, so
/// the send reaches the prekey fetch exactly as it did before.
#[tokio::test]
async fn pn_recipient_failed_lid_lookup_keeps_the_pn_fallback() {
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    let send = spawn_send(&client, peer_pn.clone(), "PN_LID_LOOKUP_FAILED");

    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &iq_error_answer(&request_id, "500", "server"),
    )
    .await;

    // The fallback issues the prekey fetch in the PN namespace.
    let fetch_iq = crate::test_utils::decode_sent_iq(&transport, 1).await;
    assert_eq!(
        fetch_iq.get().attrs().optional_string("xmlns").as_deref(),
        Some("encrypt"),
        "a failed lookup must still reach the prekey fetch"
    );
    let fetch_id = fetch_iq
        .get()
        .attrs()
        .optional_string("id")
        .expect("the prekey fetch carries an id")
        .into_owned();
    crate::test_utils::answer_iq(
        &client,
        &fetch_id,
        &iq_error_answer(&fetch_id, "400", "bad-request"),
    )
    .await;

    let err = send
        .await
        .expect("send task")
        .expect_err("the fetch was refused");
    assert!(
        matches!(err, SendError::Iq(IqError::ServerError { code: 400, .. })),
        "the fallback failure stays an IQ error, not RecipientNoLid: {err:?}"
    );
}

/// Answered-empty with an existing PN session keeps sending: the typed
/// gate must not fire when the ensure step would be a no-op.
#[tokio::test]
async fn pn_recipient_answered_no_lid_with_existing_session_proceeds() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;
    let send = spawn_send(&client, peer_pn.clone(), "PN_NO_LID_SESSION");

    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, None),
    )
    .await;

    // Past the gate the seeded session covers the fan-out, so the send
    // goes out instead of returning RecipientNoLid.
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), send)
        .await
        .expect("the send must finish past the LID gate")
        .expect("send task");
    assert!(
        result.is_ok(),
        "an existing PN session must keep the send working: {result:?}"
    );
}

/// A per-user `<lid>` error is a failed lookup, so the sender keeps the PN
/// fallback exactly like a whole-IQ failure instead of failing typed.
#[tokio::test]
async fn pn_recipient_lid_user_error_keeps_the_pn_fallback() {
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    let send = spawn_send(&client, peer_pn.clone(), "PN_LID_USER_ERROR");

    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_error_answer(&request_id, &peer_pn),
    )
    .await;

    // The fallback issues the prekey fetch in the PN namespace.
    let fetch_iq = crate::test_utils::decode_sent_iq(&transport, 1).await;
    assert_eq!(
        fetch_iq.get().attrs().optional_string("xmlns").as_deref(),
        Some("encrypt"),
        "a per-user lookup error must still reach the prekey fetch"
    );
    let fetch_id = fetch_iq
        .get()
        .attrs()
        .optional_string("id")
        .expect("the prekey fetch carries an id")
        .into_owned();
    crate::test_utils::answer_iq(
        &client,
        &fetch_id,
        &iq_error_answer(&fetch_id, "400", "bad-request"),
    )
    .await;

    let err = send
        .await
        .expect("send task")
        .expect_err("the fetch was refused");
    assert!(
        matches!(err, SendError::Iq(IqError::ServerError { code: 400, .. })),
        "the fallback failure stays an IQ error, not RecipientNoLid: {err:?}"
    );
}

/// Own companions in the fan-out resolve to LID from the pairing-time
/// mapping and must not bypass the gate: only the recipient's devices
/// decide whether a PN prekey fetch would be spent.
#[tokio::test]
async fn pn_recipient_answered_no_lid_with_own_lid_companion_still_fails_typed() {
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    // Own companion device, LID-addressed through the pairing-time mapping.
    client
        .add_lid_pn_mapping(OWN_LID, OWN_PN, crate::lid_pn_cache::LearningSource::Usync)
        .await
        .unwrap();
    client
        .update_device_list(wacore::store::traits::DeviceListRecord {
            user: Arc::from(OWN_PN),
            devices: [
                wacore::store::traits::DeviceInfo::new(0, None),
                wacore::store::traits::DeviceInfo::new(1, None),
            ]
            .into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        })
        .await
        .unwrap();

    let send = spawn_send(&client, peer_pn.clone(), "PN_NO_LID_OWN_COMPANION");
    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, None),
    )
    .await;

    let err = send
        .await
        .expect("send task")
        .expect_err("the recipient still has no session and no LID");
    assert!(
        matches!(err, SendError::RecipientNoLid(ref jid) if *jid == peer_pn),
        "expected RecipientNoLid, got {err:?}"
    );
    assert_eq!(
        transport.sent_count(),
        1,
        "only the LID lookup IQ may be on the wire; no encrypt IQ was issued"
    );
}

/// The gate covers the whole fan-out: a session for the primary alone does
/// not stop the companion's PN prekey fetch, so the typed failure fires.
#[tokio::test]
async fn pn_recipient_answered_no_lid_with_sessionless_companion_fails_typed() {
    let (client, transport, peer_pn) = pn_recipient_client(false).await;
    client
        .update_device_list(wacore::store::traits::DeviceListRecord {
            user: Arc::from(PEER_PN),
            devices: [
                wacore::store::traits::DeviceInfo::new(0, None),
                wacore::store::traits::DeviceInfo::new(1, None),
            ]
            .into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        })
        .await
        .unwrap();
    crate::test_utils::seed_peer_session(&client, &peer_pn).await;

    let send = spawn_send(&client, peer_pn.clone(), "PN_NO_LID_COMPANION");

    let request_id = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, None),
    )
    .await;

    let err = send
        .await
        .expect("send task")
        .expect_err("a sessionless companion still needs the refused PN fetch");
    assert!(
        matches!(err, SendError::RecipientNoLid(ref jid) if *jid == peer_pn),
        "expected RecipientNoLid, got {err:?}"
    );
    assert_eq!(
        transport.sent_count(),
        1,
        "only the LID lookup IQ may be on the wire; no encrypt IQ was issued"
    );
}

fn spawn_public_send(
    client: &Arc<Client>,
    peer: Jid,
    id: &str,
) -> tokio::task::JoinHandle<Result<SendResult, SendError>> {
    let client = client.clone();
    let id = id.to_string();
    tokio::spawn(async move {
        let request = SendRequest::new(&peer, wa::Message::text("hello")).with_options(
            SendOptions::default().with_message_id(crate::MessageId::new(&id).unwrap()),
        );
        client.send(request).await
    })
}

/// Count of usync IQs on the wire. Each of these sends issues no other
/// usync query, so this counts cold LID lookups across the capture.
async fn count_lid_queries(
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
) -> usize {
    let mut queries = 0;
    for index in 0..transport.sent_count() {
        let iq = crate::test_utils::decode_sent_iq(transport, index).await;
        let node = iq.get();
        if node.tag.as_ref() == "iq"
            && node.attrs().optional_string("xmlns").as_deref() == Some("usync")
        {
            queries += 1;
        }
    }
    queries
}

async fn finish_send(
    send: tokio::task::JoinHandle<Result<SendResult, SendError>>,
) -> Result<SendResult, SendError> {
    tokio::time::timeout(std::time::Duration::from_secs(5), send)
        .await
        .expect("the send must finish")
        .expect("send task")
}

/// Answer the leader only after the second caller joined its lookup.
async fn wait_for_lid_joiner(client: &Client) {
    crate::test_utils::poll_until("a second send to join the lid flight", || {
        client
            .adv_bootstrap()
            .lid_flights
            .lock()
            .unwrap()
            .values()
            .any(|flight| flight.joined.load(std::sync::atomic::Ordering::Relaxed))
    })
    .await;
}

/// Two simultaneous public sends to the same unmapped PN peer share the
/// one live cold LID lookup and both succeed on its answer. The next
/// sequential send asks again: sharing ends with the fetch, so nothing
/// about an empty answer is remembered.
#[tokio::test]
async fn concurrent_public_sends_share_one_cold_lid_query() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;

    let send1 = spawn_public_send(&client, peer_pn.clone(), "CONC_LID_1");
    // Response barrier: the leader's query is on the wire and stays
    // unanswered until the second send has joined its flight.
    let request_id = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "CONC_LID_2");
    wait_for_lid_joiner(&client).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, None),
    )
    .await;

    let first = finish_send(send1).await;
    let second = finish_send(send2).await;
    assert!(first.is_ok(), "leader send must succeed: {first:?}");
    assert!(second.is_ok(), "joined send must succeed: {second:?}");
    assert_eq!(
        count_lid_queries(&transport).await,
        1,
        "two overlapping sends spent one cold lid query in total"
    );

    // Sequential send: the flight is gone, so the lookup runs again.
    let index = transport.sent_count();
    let send3 = spawn_public_send(&client, peer_pn.clone(), "CONC_LID_3");
    let request_id = request_id_of(&transport, index).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, None),
    )
    .await;
    let third = finish_send(send3).await;
    assert!(third.is_ok(), "sequential send must succeed: {third:?}");
    assert_eq!(
        count_lid_queries(&transport).await,
        2,
        "the sequential send fetched fresh instead of reusing a verdict"
    );
}

/// A failed shared lookup is shared as failed: both sends keep the PN
/// fallback and succeed on their warm sessions, for one query total.
#[tokio::test]
async fn concurrent_public_sends_share_a_failed_cold_lid_query() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;

    let send1 = spawn_public_send(&client, peer_pn.clone(), "CONC_LID_FAIL_1");
    let request_id = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "CONC_LID_FAIL_2");
    wait_for_lid_joiner(&client).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &iq_error_answer(&request_id, "500", "server"),
    )
    .await;

    let first = finish_send(send1).await;
    let second = finish_send(send2).await;
    assert!(first.is_ok(), "leader send must fall back: {first:?}");
    assert!(second.is_ok(), "joined send must fall back: {second:?}");
    assert_eq!(count_lid_queries(&transport).await, 1);
}

/// Cancelling the leader mid-fetch hands the lookup to the joiner: its
/// lease retires the flight unpublished, the joiner claims a fresh one
/// and its fetch is the second query on the wire.
#[tokio::test]
async fn cancelled_lid_leader_hands_the_fetch_to_its_joiner() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;

    let send1 = spawn_public_send(&client, peer_pn.clone(), "CONC_LID_CANCEL_1");
    let _leader_query = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "CONC_LID_CANCEL_2");
    wait_for_lid_joiner(&client).await;

    send1.abort();
    let joiner_query = request_id_of(&transport, 1).await;
    crate::test_utils::answer_iq(
        &client,
        &joiner_query,
        &lid_answer(&joiner_query, &peer_pn, None),
    )
    .await;

    let second = finish_send(send2).await;
    assert!(second.is_ok(), "joiner must complete the fetch: {second:?}");
    match send1.await {
        Err(err) if err.is_cancelled() => {}
        other => panic!("leader task should be cancelled, got {other:?}"),
    }
    assert_eq!(
        count_lid_queries(&transport).await,
        2,
        "one aborted fetch and one takeover fetch"
    );
}

async fn message_to(
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    id: &str,
) -> Jid {
    for index in 0..transport.sent_count() {
        let frame = crate::test_utils::decode_sent_iq(transport, index).await;
        let node = frame.get();
        if node.tag.as_ref() == "message"
            && node.attrs().optional_string("id").as_deref() == Some(id)
        {
            return node.attrs().optional_jid("to").expect("message carries to");
        }
    }
    panic!("no message frame with id {id}");
}

/// Tc-token bytes on the named message stanza, positively locating the
/// required frame first so an absent frame cannot pass as no token.
async fn message_tctoken_content(
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    id: &str,
) -> Option<Vec<u8>> {
    for index in 0..transport.sent_count() {
        let frame = crate::test_utils::decode_sent_iq(transport, index).await;
        let node = frame.get();
        if node.tag.as_ref() == "message"
            && node.attrs().optional_string("id").as_deref() == Some(id)
        {
            return node
                .get_optional_child("tctoken")
                .and_then(|token| token.content_bytes())
                .map(<[u8]>::to_vec);
        }
    }
    panic!("no message frame with id {id}");
}

/// Same-generation shutdown while a joiner waits: the waiter stops on
/// the retired connection instead of proceeding on the PN fallback. No
/// further IQ reaches the wire from either send.
#[tokio::test]
async fn lid_joiner_stops_on_same_generation_shutdown() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_SHUTDOWN_1");
    let _leader_query = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_SHUTDOWN_2");
    wait_for_lid_joiner(&client).await;

    client.notify_connection_shutdown();
    let second = finish_send(send2).await;
    assert!(
        matches!(
            second,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "joiner must stop on the retired connection, got {second:?}"
    );
    assert_eq!(
        transport.sent_count(),
        1,
        "neither send may proceed to a fallback IQ after retirement"
    );

    send1.abort();
    let _ = send1.await;
}

/// Generation change plus leader cancellation: the original joiner
/// stops with the stale-connection error. It must not silently restart
/// under the new generation, and no second fetch goes out for it.
#[tokio::test]
async fn lid_joiner_stops_when_generation_moves_and_leader_cancelled() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_GEN_1");
    let _leader_query = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_GEN_2");
    wait_for_lid_joiner(&client).await;

    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    send1.abort();

    let second = finish_send(send2).await;
    assert!(
        matches!(
            second,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "joiner must stop on the moved generation, got {second:?}"
    );
    match send1.await {
        Err(err) if err.is_cancelled() => {}
        other => panic!("leader task should be cancelled, got {other:?}"),
    }
    assert_eq!(
        transport.sent_count(),
        1,
        "no reclaim fetch and no message for the old sends"
    );
}

/// Account replacement under the same generation while the old fetch
/// is still in flight: both original sends observe the snapshot change
/// and stop with the stale-connection error before any answer arrives,
/// no mapping is learned, and neither old send issues another IQ or
/// message. A genuinely new public send under the replacement account
/// then resolves and learns the mapping correctly.
#[tokio::test]
async fn lid_sends_stop_on_account_replacement_without_learning() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_ACCT_1");
    let _leader_query = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_ACCT_2");
    wait_for_lid_joiner(&client).await;

    let other_pn: Jid = "13025550109@s.whatsapp.net".parse().unwrap();
    let other_lid: Jid = "100000000000109@lid".parse().unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(other_pn)))
        .await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(other_lid)))
        .await;
    client
        .update_device_list(wacore::store::traits::DeviceListRecord {
            user: Arc::from("13025550109"),
            devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        })
        .await
        .unwrap();

    let first = finish_send(send1).await;
    let second = finish_send(send2).await;
    assert!(
        matches!(
            first,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "leader must stop on the replaced account, got {first:?}"
    );
    assert!(
        matches!(
            second,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "joiner must stop on the replaced account, got {second:?}"
    );
    assert_eq!(
        client.lid_pn_cache.get_current_lid(&peer_pn.user).await,
        None,
        "no mapping may be learned for the replaced account"
    );
    assert_eq!(
        transport.sent_count(),
        1,
        "no replacement IQ and no message for either old caller"
    );

    // A genuinely new send under the replacement account proceeds under
    // its own fresh scope, learns the mapping, and succeeds.
    let peer_lid: Jid = format!("{PEER_LID}@lid").parse().unwrap();
    crate::test_utils::seed_peer_session(&client, &peer_lid).await;
    let index = transport.sent_count();
    let send3 = spawn_public_send(&client, peer_pn.clone(), "LID_ACCT_NEW");
    let fresh_query = request_id_of(&transport, index).await;
    crate::test_utils::answer_iq(
        &client,
        &fresh_query,
        &lid_answer(&fresh_query, &peer_pn, Some(PEER_LID)),
    )
    .await;
    let third = finish_send(send3).await;
    assert!(third.is_ok(), "fresh send must succeed: {third:?}");
    assert_eq!(
        client
            .lid_pn_cache
            .get_current_lid(&peer_pn.user)
            .await
            .as_deref(),
        Some(PEER_LID),
        "the fresh send learns the mapping under its own scope"
    );
    assert_eq!(count_lid_queries(&transport).await, 2);
}

/// Retirement by generation move, with and without the old connection
/// signal firing first: a resolving answer that arrives after the move
/// is never learned, both original sends stop stale, and neither
/// issues a replacement IQ or a message.
#[tokio::test]
async fn lid_sends_stop_on_generation_retirement_without_learning() {
    for reset_signal in [false, true] {
        let (client, transport, peer_pn) = pn_recipient_client(true).await;

        let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_RETIRE_1");
        let leader_query = request_id_of(&transport, 0).await;
        let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_RETIRE_2");
        wait_for_lid_joiner(&client).await;

        if reset_signal {
            client.notify_connection_shutdown();
        }
        client
            .connection_generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);

        crate::test_utils::answer_iq(
            &client,
            &leader_query,
            &lid_answer(&leader_query, &peer_pn, Some(PEER_LID)),
        )
        .await;

        let first = finish_send(send1).await;
        let second = finish_send(send2).await;
        assert!(
            matches!(
                first,
                Err(SendError::Client(ClientError::StaleConnectionGeneration))
            ),
            "reset_signal={reset_signal}: leader must stop stale, got {first:?}"
        );
        assert!(
            matches!(
                second,
                Err(SendError::Client(ClientError::StaleConnectionGeneration))
            ),
            "reset_signal={reset_signal}: joiner must stop stale, got {second:?}"
        );
        assert_eq!(
            client.lid_pn_cache.get_current_lid(&peer_pn.user).await,
            None,
            "reset_signal={reset_signal}: the retiring answer must not be learned"
        );
        assert_eq!(
            transport.sent_count(),
            1,
            "reset_signal={reset_signal}: no replacement IQ and no message"
        );
    }
}

/// A resolving answer shared through the flight reaches both sends:
/// on a migrated account both stanzas go out on the LID wire address.
#[tokio::test]
async fn concurrent_public_sends_share_resolving_lookup_to_lid_wire() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLidMigrated(true))
        .await;
    let peer_lid: Jid = format!("{PEER_LID}@lid").parse().unwrap();
    crate::test_utils::seed_peer_session(&client, &peer_lid).await;

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_WIRE_1");
    let request_id = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_WIRE_2");
    wait_for_lid_joiner(&client).await;
    crate::test_utils::answer_iq(
        &client,
        &request_id,
        &lid_answer(&request_id, &peer_pn, Some(PEER_LID)),
    )
    .await;

    let first = finish_send(send1).await;
    let second = finish_send(send2).await;
    assert!(first.is_ok(), "leader send must succeed: {first:?}");
    assert!(second.is_ok(), "joined send must succeed: {second:?}");
    assert_eq!(count_lid_queries(&transport).await, 1);
    assert_eq!(message_to(&transport, "LID_WIRE_1").await, peer_lid);
    assert_eq!(message_to(&transport, "LID_WIRE_2").await, peer_lid);
}

/// Steady state after bursts: two overlapping pairs drain the flight
/// map completely, and the second burst reuses the same table instead
/// of growing retained state again.
#[tokio::test]
async fn lid_flight_map_returns_to_steady_state_after_two_bursts() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;
    let registry = Arc::clone(client.adv_bootstrap());

    let mut capacities = Vec::new();
    let mut retained = Vec::new();
    for burst in ["A", "B"] {
        let index = transport.sent_count();
        let send1 = spawn_public_send(&client, peer_pn.clone(), &format!("LID_RETAIN_{burst}1"));
        let request_id = request_id_of(&transport, index).await;
        let send2 = spawn_public_send(&client, peer_pn.clone(), &format!("LID_RETAIN_{burst}2"));
        wait_for_lid_joiner(&client).await;
        crate::test_utils::answer_iq(
            &client,
            &request_id,
            &lid_answer(&request_id, &peer_pn, None),
        )
        .await;
        assert!(finish_send(send1).await.is_ok());
        assert!(finish_send(send2).await.is_ok());

        let capacity = {
            let flights = registry.lid_flights.lock().unwrap();
            assert!(
                flights.is_empty(),
                "burst {burst} must drain the flight map"
            );
            flights.capacity()
        };
        capacities.push(capacity);
        retained.push(registry.retained_bytes());
    }
    assert_eq!(
        capacities[0], capacities[1],
        "second burst reuses the drained table at the same capacity"
    );
    assert_eq!(
        retained[0], retained[1],
        "retained registry bytes are steady after two bursts"
    );
}

/// Same setup as [`pn_recipient_client`] on a caller-owned backend, for
/// tests that park or inspect persistence.
async fn pn_recipient_client_on_backend(
    backend: Arc<dyn wacore::store::traits::Backend>,
) -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
    Jid,
) {
    pn_recipient_client_with_runtime_backend(backend, Arc::new(crate::TokioRuntime)).await
}

async fn pn_recipient_client_with_runtime_backend(
    backend: Arc<dyn wacore::store::traits::Backend>,
    runtime: Arc<dyn wacore::runtime::Runtime>,
) -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
    Jid,
) {
    let (client, transport) =
        crate::test_utils::create_iq_test_client_with_runtime(backend, runtime).await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let own_pn: Jid = format!("{OWN_PN}@s.whatsapp.net").parse().unwrap();
    let own_lid: Jid = format!("{OWN_LID}@lid").parse().unwrap();
    let peer_pn: Jid = format!("{PEER_PN}@s.whatsapp.net").parse().unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(own_pn.clone())))
        .await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(own_lid)))
        .await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetAccount(Some(peer_test_account_proto())))
        .await;
    for user in [Arc::from(PEER_PN), Arc::from(OWN_PN)] {
        client
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user,
                devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();
    }
    client.enter_live_mode_for_tests();
    crate::test_utils::seed_peer_session(&client, &peer_pn).await;
    (client, transport, peer_pn)
}

/// Runtime decorator counting detached spawns, so a test can prove the
/// learn worker was submitted before moving the account. Mirrors
/// `ClockedRuntime` forwarding.
struct SpawnCountingRuntime {
    inner: Arc<dyn wacore::runtime::Runtime>,
    detached: Arc<portable_atomic::AtomicU64>,
    completed: Arc<portable_atomic::AtomicU64>,
}

#[cfg(not(target_arch = "wasm32"))]
type GateBlockingJob = Box<dyn FnOnce() + Send + 'static>;
#[cfg(target_arch = "wasm32")]
type GateBlockingJob = Box<dyn FnOnce() + 'static>;

impl wacore::runtime::Runtime for SpawnCountingRuntime {
    #[cfg(not(target_arch = "wasm32"))]
    fn try_spawn_detached(&self, future: wacore::runtime::BoxFuture<'static, ()>) -> bool {
        self.spawn_detached(future);
        true
    }
    fn crypto_provider(
        &self,
    ) -> Option<Arc<dyn wacore::libsignal::crypto::SymmetricCryptoProvider>> {
        self.inner.crypto_provider()
    }

    #[cfg(feature = "instance-clock")]
    fn clock(&self) -> Option<&Arc<dyn wacore::time::Clock>> {
        self.inner.clock()
    }

    fn spawn(
        &self,
        future: wacore::runtime::BoxFuture<'static, ()>,
    ) -> wacore::runtime::AbortHandle {
        self.inner.spawn(future)
    }

    fn spawn_detached(&self, future: wacore::runtime::BoxFuture<'static, ()>) {
        self.detached
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let completed = self.completed.clone();
        self.inner.spawn_detached(Box::pin(async move {
            future.await;
            completed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
    }

    fn sleep(&self, duration: std::time::Duration) -> wacore::runtime::BoxFuture<'static, ()> {
        self.inner.sleep(duration)
    }

    fn spawn_blocking(&self, job: GateBlockingJob) -> wacore::runtime::BoxFuture<'static, ()> {
        self.inner.spawn_blocking(job)
    }

    fn yield_now(&self) -> Option<wacore::runtime::BoxFuture<'static, ()>> {
        self.inner.yield_now()
    }

    fn yield_frequency(&self) -> u32 {
        self.inner.yield_frequency()
    }
}

fn counting_runtime() -> (
    Arc<dyn wacore::runtime::Runtime>,
    Arc<portable_atomic::AtomicU64>,
    Arc<portable_atomic::AtomicU64>,
) {
    let detached = Arc::new(portable_atomic::AtomicU64::new(0));
    let completed = Arc::new(portable_atomic::AtomicU64::new(0));
    let runtime = Arc::new(SpawnCountingRuntime {
        inner: Arc::new(crate::TokioRuntime),
        detached: detached.clone(),
        completed: completed.clone(),
    });
    (runtime, detached, completed)
}

/// Worker-completion barrier: `finish_send` only proves the send
/// stopped, not that the detached learn worker resumed past its gate
/// and reached the mutation point under test. Capture the detached
/// spawn count after the worker is parked, then wait until every
/// detached task spawned up to that point has completed — a single
/// completion past a completed-count baseline could be an unrelated
/// detached task finishing while the worker is still parked.
async fn wait_learn_worker_completed(completed: &Arc<portable_atomic::AtomicU64>, spawned: u64) {
    crate::test_utils::poll_until("lid learn worker completed", || {
        completed.load(std::sync::atomic::Ordering::SeqCst) >= spawned
    })
    .await;
}

/// The mapping learn behind a resolving cold lookup runs in a detached
/// worker that queues on the mapping mutation lock. Holding that lock
/// across the answer stops the worker at admission. Releasing it after
/// the account changed, or after the connection retired, must not let
/// the queued worker learn anything: both attached sends stop stale,
/// no in-memory or backend mapping appears, no session migration runs,
/// and no replacement query goes out for the old callers.
#[tokio::test]
async fn queued_lid_worker_drops_write_when_scope_moves_before_admission() {
    for retire_signal in [false, true] {
        let detached = Arc::new(portable_atomic::AtomicU64::new(0));
        let runtime = Arc::new(SpawnCountingRuntime {
            inner: Arc::new(crate::TokioRuntime),
            detached: detached.clone(),
            completed: Arc::new(portable_atomic::AtomicU64::new(0)),
        });
        let (client, transport, peer_pn) = pn_recipient_client_with_runtime_backend(
            Arc::new(wacore::store::InMemoryBackend::new()),
            runtime,
        )
        .await;
        let peer_lid: Jid = format!("{PEER_LID}@lid").parse().unwrap();
        let backend = client.persistence_manager.backend();

        let mutation = client.lid_pn_cache.lock_mutation().await;
        let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_QUEUE_1");
        let leader_query = request_id_of(&transport, 0).await;
        let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_QUEUE_2");
        wait_for_lid_joiner(&client).await;
        // Deterministic barrier: the mutation lock has been held since
        // before either send spawned, the joiner is attached, and no
        // mapping exists yet. After the reply, wait until the detached
        // learn worker has actually been submitted (spawn counter past
        // the pre-reply baseline) before moving anything. Admission
        // remains impossible until the held lock drops below, so the
        // worker is provably queued at admission when the scope moves.
        assert_eq!(
            client.lid_pn_cache.get_current_lid(&peer_pn.user).await,
            None,
            "no mapping may exist before the reply"
        );
        let detached_baseline = detached.load(std::sync::atomic::Ordering::SeqCst);
        crate::test_utils::answer_iq(
            &client,
            &leader_query,
            &lid_answer(&leader_query, &peer_pn, Some(PEER_LID)),
        )
        .await;
        crate::test_utils::poll_until("lid learn worker submitted", || {
            detached.load(std::sync::atomic::Ordering::SeqCst) > detached_baseline
        })
        .await;

        let (first, second) = if retire_signal {
            client.notify_connection_shutdown();
            // Both callers must stop on the retired signal before the
            // held mutation lock is released, not after admission.
            let first = finish_send(send1).await;
            let second = finish_send(send2).await;
            drop(mutation);
            (first, second)
        } else {
            let other_pn: Jid = "13025550109@s.whatsapp.net".parse().unwrap();
            let other_lid: Jid = "100000000000109@lid".parse().unwrap();
            client
                .persistence_manager
                .process_command(DeviceCommand::SetId(Some(other_pn)))
                .await;
            client
                .persistence_manager
                .process_command(DeviceCommand::SetLid(Some(other_lid)))
                .await;
            // Identity change alone must also wake both callers before
            // the held mutation lock is released, not after admission.
            let first = finish_send(send1).await;
            let second = finish_send(send2).await;
            drop(mutation);
            (first, second)
        };
        assert!(
            matches!(
                first,
                Err(SendError::Client(ClientError::StaleConnectionGeneration))
            ),
            "retire_signal={retire_signal}: leader must stop stale, got {first:?}"
        );
        assert!(
            matches!(
                second,
                Err(SendError::Client(ClientError::StaleConnectionGeneration))
            ),
            "retire_signal={retire_signal}: joiner must stop stale, got {second:?}"
        );
        assert_eq!(
            client.lid_pn_cache.get_current_lid(&peer_pn.user).await,
            None,
            "retire_signal={retire_signal}: queued worker must not record in memory"
        );
        assert!(
            backend.get_lid_mapping(PEER_LID).await.unwrap().is_none(),
            "retire_signal={retire_signal}: queued worker must not persist"
        );
        let snapshot = client.persistence_manager.get_device_snapshot();
        assert!(
            !client
                .signal_cache
                .has_session(&peer_lid.to_protocol_address(), &*snapshot.backend)
                .await
                .unwrap(),
            "retire_signal={retire_signal}: no session migration for the old caller"
        );
        assert_eq!(
            transport.sent_count(),
            1,
            "retire_signal={retire_signal}: no replacement query or message"
        );

        // A genuinely new send under the current account and connection
        // proceeds with its own fresh scope and learns normally. Seed the
        // swapped account's own device list the fixture only seeded for
        // the original account, so fan-out resolution needs no extra IQ.
        if retire_signal {
            client.reset_connection_shutdown();
        } else {
            client
                .update_device_list(wacore::store::traits::DeviceListRecord {
                    user: Arc::from("13025550109"),
                    devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                    timestamp: wacore::time::now_secs(),
                    phash: None,
                    raw_id: None,
                })
                .await
                .unwrap();
        }
        let index = transport.sent_count();
        let fresh = spawn_public_send(&client, peer_pn.clone(), "LID_QUEUE_FRESH");
        let fresh_query = request_id_of(&transport, index).await;
        crate::test_utils::answer_iq(
            &client,
            &fresh_query,
            &lid_answer(&fresh_query, &peer_pn, Some(PEER_LID)),
        )
        .await;
        let fresh = finish_send(fresh).await;
        assert!(
            fresh.is_ok(),
            "retire_signal={retire_signal}: fresh send must succeed: {fresh:?}"
        );
        assert_eq!(
            client
                .lid_pn_cache
                .get_current_lid(&peer_pn.user)
                .await
                .as_deref(),
            Some(PEER_LID),
            "retire_signal={retire_signal}: fresh send learns under its own scope"
        );
    }
}

/// An unrelated snapshot publish while the flight is parked must not
/// retire either caller. The wait stays armed through the publish, the
/// answer still lands, and both sends succeed and learn the mapping.
#[tokio::test]
async fn lid_flight_survives_unrelated_snapshot_change() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_UNREL_1");
    let leader_query = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_UNREL_2");
    wait_for_lid_joiner(&client).await;

    client
        .persistence_manager
        .process_command(DeviceCommand::SetPushName(
            "unrelated snapshot change".into(),
        ))
        .await;

    crate::test_utils::answer_iq(
        &client,
        &leader_query,
        &lid_answer(&leader_query, &peer_pn, Some(PEER_LID)),
    )
    .await;
    let first = finish_send(send1).await;
    let second = finish_send(send2).await;
    assert!(
        first.is_ok(),
        "leader must survive the unrelated publish: {first:?}"
    );
    assert!(
        second.is_ok(),
        "joiner must survive the unrelated publish: {second:?}"
    );
    assert_eq!(
        client
            .lid_pn_cache
            .get_current_lid(&peer_pn.user)
            .await
            .as_deref(),
        Some(PEER_LID),
        "the flight still learns after the unrelated publish"
    );
}

/// Rapid account round trip A to B and back to A while both callers are
/// parked on the in-flight query, before either repolls: the original
/// sends must still stop stale. Equality with the captured identity at
/// repoll time is not enough, because the account moved away and back
/// under the fetch. No answer is sent, so only the identity wake can
/// finish either caller.
#[tokio::test]
async fn lid_sends_stop_on_account_round_trip_before_answer() {
    let (client, transport, peer_pn) = pn_recipient_client(true).await;
    let original = client.persistence_manager.get_device_snapshot();
    let original_pn = original.pn.clone();
    let original_lid = original.lid.clone();
    drop(original);

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_RT_1");
    let _leader_query = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_RT_2");
    wait_for_lid_joiner(&client).await;

    let other_pn: Jid = "13025550109@s.whatsapp.net".parse().unwrap();
    let other_lid: Jid = "100000000000109@lid".parse().unwrap();
    for command in [
        DeviceCommand::SetId(Some(other_pn)),
        DeviceCommand::SetLid(Some(other_lid)),
        DeviceCommand::SetId(original_pn),
        DeviceCommand::SetLid(original_lid),
    ] {
        client.persistence_manager.process_command(command).await;
    }

    let first = finish_send(send1).await;
    let second = finish_send(send2).await;
    assert!(
        matches!(
            first,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "leader must stop stale on the round trip, got {first:?}"
    );
    assert!(
        matches!(
            second,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "joiner must stop stale on the round trip, got {second:?}"
    );
    assert_eq!(
        client.lid_pn_cache.get_current_lid(&peer_pn.user).await,
        None,
        "no mapping may be learned for the round-tripped sends"
    );
    assert_eq!(transport.sent_count(), 1, "only the original query");
}

/// Queued detached worker plus an account round trip: the reply queues
/// the learn worker on the held mapping lock under account A, both
/// callers stop stale on the move to B, and the account returns to A
/// under the same generation before the lock releases. The detached
/// worker has no listener, so only its captured account revision can
/// keep it from learning and persisting after admission finally runs.
/// The counting runtime completion receipt after release is the
/// barrier that admission ran.
#[tokio::test]
async fn queued_lid_worker_drops_write_on_account_round_trip_before_admission() {
    let detached = Arc::new(portable_atomic::AtomicU64::new(0));
    let completed = Arc::new(portable_atomic::AtomicU64::new(0));
    let runtime = Arc::new(SpawnCountingRuntime {
        inner: Arc::new(crate::TokioRuntime),
        detached: detached.clone(),
        completed: completed.clone(),
    });
    let (client, transport, peer_pn) = pn_recipient_client_with_runtime_backend(
        Arc::new(wacore::store::InMemoryBackend::new()),
        runtime,
    )
    .await;
    let backend = client.persistence_manager.backend();

    let mutation = client.lid_pn_cache.lock_mutation().await;
    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_QRT_1");
    let leader_query = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_QRT_2");
    wait_for_lid_joiner(&client).await;
    let detached_baseline = detached.load(std::sync::atomic::Ordering::SeqCst);
    crate::test_utils::answer_iq(
        &client,
        &leader_query,
        &lid_answer(&leader_query, &peer_pn, Some(PEER_LID)),
    )
    .await;
    crate::test_utils::poll_until("lid learn worker submitted", || {
        detached.load(std::sync::atomic::Ordering::SeqCst) > detached_baseline
    })
    .await;
    let spawned_baseline = detached.load(std::sync::atomic::Ordering::SeqCst);

    let own_pn: Jid = format!("{OWN_PN}@s.whatsapp.net").parse().unwrap();
    let own_lid: Jid = format!("{OWN_LID}@lid").parse().unwrap();
    let other_pn: Jid = "13025550109@s.whatsapp.net".parse().unwrap();
    let other_lid: Jid = "100000000000109@lid".parse().unwrap();
    for command in [
        DeviceCommand::SetId(Some(other_pn)),
        DeviceCommand::SetLid(Some(other_lid)),
        DeviceCommand::SetId(Some(own_pn)),
        DeviceCommand::SetLid(Some(own_lid)),
    ] {
        client.persistence_manager.process_command(command).await;
    }

    let first = finish_send(send1).await;
    let second = finish_send(send2).await;
    assert!(
        matches!(
            first,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "leader must stop stale on the round trip, got {first:?}"
    );
    assert!(
        matches!(
            second,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "joiner must stop stale on the round trip, got {second:?}"
    );

    drop(mutation);
    // Completion barrier: admission is impossible until the lock drops,
    // and the counting runtime records the detached worker finishing.
    crate::test_utils::poll_until("queued lid worker completed", || {
        completed.load(std::sync::atomic::Ordering::SeqCst) >= spawned_baseline
    })
    .await;
    assert_eq!(
        client.lid_pn_cache.get_current_lid(&peer_pn.user).await,
        None,
        "queued worker must not record after the round trip"
    );
    assert!(
        backend.get_lid_mapping(PEER_LID).await.unwrap().is_none(),
        "queued worker must not persist after the round trip"
    );
    assert_eq!(transport.sent_count(), 1, "only the original query");
}

/// A learn already admitted and parked inside the backend put holds
/// device ownership across record+persist, so a paired-identity change
/// (SetId/SetLid) cannot complete until the put lands. Aborting the
/// caller while parked does not strand the write: after release the
/// admitted put completes coherently in cache and backend, and only
/// then does the queued identity change apply.
#[tokio::test]
async fn admitted_lid_put_serializes_identity_change_until_persist_lands() {
    use crate::store::release::tests::ProbeBackend;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let (release, gate) = async_channel::unbounded();
    let (entered, arrived) = async_channel::unbounded();
    probe.gate_method = "put_lid_mapping";
    probe.gate_once = true;
    probe.gate = Some(gate);
    probe.entered = Some(entered);
    let (client, transport, peer_pn) = pn_recipient_client_on_backend(Arc::new(probe)).await;

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_PARK_1");
    let leader_query = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &leader_query,
        &lid_answer(&leader_query, &peer_pn, Some(PEER_LID)),
    )
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
        .await
        .expect("learn worker must reach the parked put")
        .unwrap();
    assert_eq!(
        client
            .lid_pn_cache
            .get_current_lid(&peer_pn.user)
            .await
            .as_deref(),
        Some(PEER_LID),
        "admission (record) happened before the parked persist"
    );

    // Paired-identity commands serialize on device ownership, which
    // the admitted learn holds across the parked put. The swap task
    // therefore cannot complete until the gate releases, however often
    // the scheduler runs it meanwhile.
    let other_pn: Jid = "13025550109@s.whatsapp.net".parse().unwrap();
    let other_lid: Jid = "100000000000109@lid".parse().unwrap();
    let swap_client = client.clone();
    let mut swap = Box::pin(async move {
        swap_client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(other_pn)))
            .await;
        swap_client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(other_lid)))
            .await;
    });
    // Manually poll the pinned swap future: each poll advances the
    // command machinery, and it must stay Pending on device ownership
    // for as long as the admitted put is parked.
    for _ in 0..64 {
        assert!(
            matches!(futures::poll!(swap.as_mut()), std::task::Poll::Pending),
            "identity change completed while the admitted put was parked"
        );
        tokio::task::yield_now().await;
    }

    send1.abort();
    release.send(()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), swap)
        .await
        .expect("identity change must complete after the put lands");
    match send1.await {
        Err(err) if err.is_cancelled() => {}
        other => panic!("leader task should be cancelled, got {other:?}"),
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if raw.get_lid_mapping(PEER_LID).await.unwrap().is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("admitted put must complete coherently after release");
    assert_eq!(
        client
            .lid_pn_cache
            .get_current_lid(&peer_pn.user)
            .await
            .as_deref(),
        Some(PEER_LID),
        "admitted write lands coherently despite caller cancellation"
    );
}

/// Delayed migrations wait on registry and session locks after the put.
/// Holding one of those locks parks the migration behind the admitted
/// write. Moving the account while it waits must stop the migration at
/// its next mutation point: no LID registry record, no moved session,
/// and the original send stops stale. The admitted mapping itself (the
/// put that already landed) is not part of the migration and stays.
#[tokio::test]
async fn delayed_migration_stops_at_mutation_point_after_account_move() {
    for hold_session_lock in [false, true] {
        let (runtime, detached, completed) = counting_runtime();
        let (client, transport, peer_pn) = pn_recipient_client_with_runtime_backend(
            Arc::new(wacore::store::InMemoryBackend::new()),
            runtime,
        )
        .await;
        let peer_lid: Jid = format!("{PEER_LID}@lid").parse().unwrap();
        let backend = client.persistence_manager.backend();

        let registry_guard;
        let session_guard;
        if hold_session_lock {
            let lock = client
                .session_lock_for(peer_pn.to_protocol_address().as_str())
                .await;
            session_guard = Some(lock.lock_arc().await);
            registry_guard = None;
        } else {
            registry_guard = Some(client.device_topology.lock_registry().await);
            session_guard = None;
        }

        let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_MIGRATE_1");
        let leader_query = request_id_of(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &leader_query,
            &lid_answer(&leader_query, &peer_pn, Some(PEER_LID)),
        )
        .await;

        // Parked means: the put landed (backend mapping present), the
        // send is still inside the learn, and the migration target is
        // still absent. The held lock makes that state stable until
        // this test releases it.
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let put_landed = backend.get_lid_mapping(PEER_LID).await.unwrap().is_some();
                let migrated = if hold_session_lock {
                    let snapshot = client.persistence_manager.get_device_snapshot();
                    client
                        .signal_cache
                        .has_session(&peer_lid.to_protocol_address(), &*snapshot.backend)
                        .await
                        .unwrap()
                } else {
                    backend.get_devices(PEER_LID).await.unwrap().is_some()
                };
                if put_landed && !migrated && !send1.is_finished() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("migration must park behind the held lock after the put");
        let spawned_baseline = detached.load(std::sync::atomic::Ordering::SeqCst);

        let other_pn: Jid = "13025550109@s.whatsapp.net".parse().unwrap();
        let other_lid: Jid = "100000000000109@lid".parse().unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(other_pn)))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(other_lid)))
            .await;
        drop(registry_guard);
        drop(session_guard);

        let first = finish_send(send1).await;
        wait_learn_worker_completed(&completed, spawned_baseline).await;
        assert!(
            matches!(
                first,
                Err(SendError::Client(ClientError::StaleConnectionGeneration))
            ),
            "hold_session_lock={hold_session_lock}: send must stop stale, got {first:?}"
        );
        if hold_session_lock {
            let snapshot = client.persistence_manager.get_device_snapshot();
            assert!(
                !client
                    .signal_cache
                    .has_session(&peer_lid.to_protocol_address(), &*snapshot.backend)
                    .await
                    .unwrap(),
                "session migration must not move the PN session after the move"
            );
        } else {
            assert!(
                backend.get_devices(PEER_LID).await.unwrap().is_none(),
                "registry migration must not publish a LID record after the move"
            );
        }
        assert_eq!(
            transport.sent_count(),
            1,
            "hold_session_lock={hold_session_lock}: no replacement query or message"
        );
    }
}

/// Registry migration parked after its backend update lands, then the
/// connection retires: the admitted backend write stands, so the
/// topology change must still be recorded even though the scope check
/// stops the cache insert. Without the bump, memos keyed to the old
/// generation keep serving the pre-migration registry state. The stale
/// cached aliases must also be evicted so the next connection's
/// cache-first lookup reloads the durable rows.
#[tokio::test]
async fn registry_migration_records_topology_when_retired_after_backend_update() {
    use crate::store::release::tests::ProbeBackend;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let (release, gate) = async_channel::unbounded();
    let (entered, arrived) = async_channel::unbounded();
    probe.gate_method = "after:update_device_list_with_account_type";
    probe.gate_once = true;
    probe.gate = Some(gate);
    probe.entered = Some(entered);
    // Arm the gate only after setup seeding, which writes device lists
    // through the same backend method.
    let arm_gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
    probe.gate_enabled = Some(arm_gate.clone());
    let (client, transport, peer_pn) = pn_recipient_client_on_backend(Arc::new(probe)).await;
    // Seed the winner/loser pair the migration arbitrates between: a
    // newer PN roster in the backend (with companion 7) that the cache
    // has not seen, and an older visible LID roster in cache+backend.
    let peer_lid: Jid = format!("{PEER_LID}@lid").parse().unwrap();
    let now = wacore::time::now_secs();
    raw.update_device_list(wacore::store::traits::DeviceListRecord {
        user: Arc::from(PEER_PN),
        devices: [
            wacore::store::traits::DeviceInfo::new(0, None),
            wacore::store::traits::DeviceInfo::new(7, None),
        ]
        .into(),
        timestamp: now + 100,
        phash: None,
        raw_id: None,
    })
    .await
    .unwrap();
    client
        .update_device_list(wacore::store::traits::DeviceListRecord {
            user: Arc::from(PEER_LID),
            devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
            timestamp: now - 100,
            phash: None,
            raw_id: None,
        })
        .await
        .unwrap();
    arm_gate.store(true, std::sync::atomic::Ordering::Release);

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_TOPO_1");
    let leader_query = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &leader_query,
        &lid_answer(&leader_query, &peer_pn, Some(PEER_LID)),
    )
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
        .await
        .expect("registry migration must reach the parked update")
        .unwrap();
    // Captured at the park: the learn's own topology record is already
    // in, so any later bump can only come from the migration write
    // path under test.
    let topology_before = client.device_topology.current();

    client.notify_connection_shutdown();
    release.send(()).await.unwrap();

    let first = finish_send(send1).await;
    assert!(
        matches!(
            first,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "send must stop stale after retirement, got {first:?}"
    );
    let lid_row = raw
        .get_devices(PEER_LID)
        .await
        .unwrap()
        .expect("the admitted backend update stands");
    assert!(
        lid_row.devices.iter().any(|device| device.device_id() == 7),
        "persisted LID row carries the newer PN roster"
    );
    let pn_row = raw
        .get_devices(PEER_PN)
        .await
        .unwrap()
        .expect("durable PN row is retained");
    assert!(
        pn_row.devices.iter().any(|device| device.device_id() == 7),
        "the stale stop must not delete the durable PN row"
    );
    assert_ne!(
        client.device_topology.current(),
        topology_before,
        "the admitted backend write must still record its topology change"
    );
    let replacement = Arc::new(crate::transport::mock::CapturingMockTransport::new());
    crate::test_utils::install_iq_test_socket(&client, replacement.clone());
    client.reset_connection_shutdown();
    crate::test_utils::authenticate_iq_test_client(&client);
    let lid_devices = client
        .get_devices_from_registry(&peer_lid)
        .await
        .expect("LID registry lookup");
    assert!(
        lid_devices.contains(&peer_lid.with_device(7)),
        "next LID lookup must see the newer roster, got {lid_devices:?}"
    );
    let pn_devices = client
        .get_devices_from_registry(&peer_pn)
        .await
        .expect("PN registry lookup");
    assert!(
        pn_devices.contains(&peer_pn.with_device(7)),
        "next PN lookup must see the newer durable roster, got {pn_devices:?}"
    );
    assert_eq!(replacement.sent_count(), 0);
}

/// Tc-token migration parked inside its LID store: a replacement PN
/// token arriving during the park must survive. The migration may
/// only delete the exact PN token it read.
#[tokio::test]
async fn tc_token_migration_preserves_replacement_pn_token() {
    use crate::store::release::tests::ProbeBackend;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let (release, gate) = async_channel::unbounded();
    let (entered, arrived) = async_channel::unbounded();
    probe.gate_method = "after:store_received_tc_token";
    probe.gate = Some(gate);
    probe.entered = Some(entered);
    let (client, _transport, _peer_pn) = pn_recipient_client_on_backend(Arc::new(probe)).await;

    // Persist the pair first so the re-learn below takes the token
    // repair path, then file the token migration will move.
    client
        .add_lid_pn_mapping(
            PEER_LID,
            PEER_PN,
            crate::lid_pn_cache::LearningSource::Usync,
        )
        .await
        .unwrap();
    raw.store_received_tc_token(
        PEER_PN,
        &wacore::types::byte_roles::TcToken::from_vec(b"old-token".to_vec()),
        1000,
    )
    .await
    .unwrap();

    let relearn = {
        let client = client.clone();
        tokio::spawn(async move {
            client
                .add_lid_pn_mappings(
                    vec![(PEER_LID.to_string(), PEER_PN.to_string())],
                    crate::lid_pn_cache::LearningSource::Usync,
                )
                .await
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
        .await
        .expect("token migration must reach the parked LID store")
        .unwrap();
    raw.store_received_tc_token(
        PEER_PN,
        &wacore::types::byte_roles::TcToken::from_vec(b"new-token".to_vec()),
        2000,
    )
    .await
    .unwrap();
    release.send(()).await.unwrap();

    let relearn = tokio::time::timeout(std::time::Duration::from_secs(5), relearn)
        .await
        .expect("relearn must finish")
        .expect("learn task");
    assert!(relearn.is_ok(), "relearn must succeed: {relearn:?}");

    let pn_token = raw.get_tc_token(PEER_PN).await.unwrap().expect("PN token");
    assert_eq!(
        pn_token.token.as_slice(),
        b"new-token",
        "replacement PN token must survive the migration cleanup"
    );
    let lid_token = raw
        .get_tc_token(PEER_LID)
        .await
        .unwrap()
        .expect("LID token");
    assert_eq!(lid_token.token.as_slice(), b"old-token");

    // Second park: only the sender timestamp changes on the PN row
    // while the LID store is parked. That alone must also stop the
    // delete, since touch writes can replace just that field.
    let relearn2 = {
        let client = client.clone();
        tokio::spawn(async move {
            client
                .add_lid_pn_mappings(
                    vec![(PEER_LID.to_string(), PEER_PN.to_string())],
                    crate::lid_pn_cache::LearningSource::Usync,
                )
                .await
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
        .await
        .expect("second token migration must reach the parked LID store")
        .unwrap();
    raw.touch_tc_token_sender_timestamp(PEER_PN, 2222)
        .await
        .unwrap();
    release.send(()).await.unwrap();

    let relearn2 = tokio::time::timeout(std::time::Duration::from_secs(5), relearn2)
        .await
        .expect("second relearn must finish")
        .expect("learn task");
    assert!(
        relearn2.is_ok(),
        "second relearn must succeed: {relearn2:?}"
    );
    let pn_token = raw.get_tc_token(PEER_PN).await.unwrap().expect("PN token");
    assert_eq!(pn_token.token.as_slice(), b"new-token");
    assert_eq!(
        pn_token.sender_timestamp,
        Some(2222),
        "sender-timestamp-only replacement must survive the migration cleanup"
    );
}

/// Session identity migration parked on the LID destination read: the
/// PN identity read hits the seeded cache, so the gated backend read
/// is the destination one. Retiring the connection during that read
/// must stop the identity move at the destination arm, leaving the PN
/// identity in place and writing no LID identity. (The session record
/// move earlier in the same iteration is admitted work and not
/// asserted here.)
#[tokio::test]
async fn session_identity_migration_stops_when_retired_during_lid_read() {
    use crate::store::release::tests::ProbeBackend;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let (release, gate) = async_channel::unbounded();
    let (entered, arrived) = async_channel::unbounded();
    probe.gate_method = "load_identity";
    probe.gate_once = true;
    probe.gate = Some(gate);
    probe.entered = Some(entered);
    let arm_gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
    probe.gate_enabled = Some(arm_gate.clone());
    let (runtime, detached, completed) = counting_runtime();
    let (client, transport, peer_pn) =
        pn_recipient_client_with_runtime_backend(Arc::new(probe), runtime).await;
    let peer_lid: Jid = format!("{PEER_LID}@lid").parse().unwrap();
    let pn_addr = peer_pn.to_protocol_address();
    let lid_addr = peer_lid.to_protocol_address();
    assert!(
        client
            .signal_cache
            .get_identity(&pn_addr, raw.as_ref())
            .await
            .unwrap()
            .is_some(),
        "seeded PN identity must be readable before arming the gate"
    );
    // The seed sits in the dirty cache; flush it so the durable
    // asserts below measure the migration, not the seed's flush state.
    client.signal_cache.flush(raw.as_ref()).await.unwrap();
    assert!(
        raw.load_identity(pn_addr.as_str()).await.unwrap().is_some(),
        "seeded PN identity must be durable before arming the gate"
    );
    arm_gate.store(true, std::sync::atomic::Ordering::Release);

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_IDENT_1");
    let leader_query = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &leader_query,
        &lid_answer(&leader_query, &peer_pn, Some(PEER_LID)),
    )
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
        .await
        .expect("identity migration must reach the parked destination read")
        .unwrap();
    let spawned_baseline = detached.load(std::sync::atomic::Ordering::SeqCst);

    client.notify_connection_shutdown();
    release.send(()).await.unwrap();

    let first = finish_send(send1).await;
    assert!(
        matches!(
            first,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "send must stop stale after retirement, got {first:?}"
    );
    wait_learn_worker_completed(&completed, spawned_baseline).await;
    assert!(
        client
            .signal_cache
            .get_identity(&pn_addr, raw.as_ref())
            .await
            .unwrap()
            .is_some(),
        "PN identity must remain in cache after retirement during the LID read"
    );
    assert!(
        client
            .signal_cache
            .get_identity(&lid_addr, raw.as_ref())
            .await
            .unwrap()
            .is_none(),
        "no LID identity may reach the cache after retirement"
    );
    assert!(
        raw.load_identity(pn_addr.as_str()).await.unwrap().is_some(),
        "PN identity must remain durable after retirement"
    );
    assert!(
        raw.load_identity(lid_addr.as_str())
            .await
            .unwrap()
            .is_none(),
        "no LID identity may be written after retirement"
    );
}

/// A `load_identity` failure in the cold learn's discovery migration
/// keeps the pair pending. The next send finds the pair in cache,
/// resumes the migration without another usync query, and completes
/// the identity move.
#[tokio::test]
async fn identity_load_failure_resumes_on_next_send_without_a_second_lid_query() {
    use crate::store::release::tests::ProbeBackend;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    probe.fail_before_method = Some(("load_identity", fail.clone()));
    let (client, transport, peer_pn) =
        pn_recipient_client_with_runtime_backend(Arc::new(probe), Arc::new(crate::TokioRuntime))
            .await;
    let peer_lid: Jid = format!("{PEER_LID}@lid").parse().unwrap();
    let pn_addr = peer_pn.to_protocol_address();
    let lid_addr = peer_lid.to_protocol_address();
    let backend = client.persistence_manager.backend();
    // The seeded PN identity is durable and cached. The destination
    // read is not cached, so the armed failure lands inside the
    // migration's identity step.
    client.signal_cache.flush(backend.as_ref()).await.unwrap();
    let seeded_identity = raw
        .load_identity(pn_addr.as_str())
        .await
        .unwrap()
        .expect("seeded PN identity is durable");
    fail.store(true, std::sync::atomic::Ordering::Release);

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_IDENT_RESUME_1");
    let leader_query = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &leader_query,
        &lid_answer(&leader_query, &peer_pn, Some(PEER_LID)),
    )
    .await;
    // The outcome does not matter here. The scoped learn is awaited by
    // the cold query, so its migration verdict is final by now.
    let _ = finish_send(send1).await;
    let (current, persisted, pending) = client
        .lid_pn_cache
        .get_current_lid_and_persisted(PEER_PN)
        .await
        .expect("the cold learn cached the pair");
    assert_eq!(current.as_str(), PEER_LID);
    assert!(persisted, "the mapping itself is durable");
    assert!(pending, "the failed identity migration must stay pending");
    assert_eq!(raw.load_identity(lid_addr.as_str()).await.unwrap(), None);

    fail.store(false, std::sync::atomic::Ordering::Release);
    let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_IDENT_RESUME_2");
    let second = finish_send(send2).await;
    assert!(second.is_ok(), "the resumed send must succeed: {second:?}");
    assert_eq!(
        count_lid_queries(&transport).await,
        1,
        "resuming from cache must not re-query the mapping"
    );
    let (_, _, pending) = client
        .lid_pn_cache
        .get_current_lid_and_persisted(PEER_PN)
        .await
        .expect("the pair stays cached");
    assert!(!pending, "the resumed migration clears pending");
    assert_eq!(
        raw.load_identity(lid_addr.as_str()).await.unwrap(),
        Some(seeded_identity),
        "the resume moves the seeded identity"
    );
    assert_eq!(raw.load_identity(pn_addr.as_str()).await.unwrap(), None);
}

/// Session migration parked inside its checkout backend read, then the
/// connection retires: the stale return must restore the checkout so a
/// later PN checkout succeeds with the original record and no LID
/// session is written. The probe `has_session` read is failed first so
/// it cannot warm the cache and bypass the gated checkout read; the
/// failure flag flips while the checkout read is parked.
#[tokio::test]
async fn session_checkout_restored_when_retired_before_put() {
    use crate::store::release::tests::ProbeBackend;

    // Donor session bytes, persisted so the target client starts with a
    // cold session cache and its checkout really reads the backend.
    let donor = pn_recipient_client(true).await.0;
    let donor_backend = donor.persistence_manager.backend();
    donor
        .signal_cache
        .flush(donor_backend.as_ref())
        .await
        .unwrap();
    let peer_pn: Jid = format!("{PEER_PN}@s.whatsapp.net").parse().unwrap();
    let peer_lid: Jid = format!("{PEER_LID}@lid").parse().unwrap();
    let pn_addr = peer_pn.to_protocol_address();
    let lid_addr = peer_lid.to_protocol_address();
    let stored = donor_backend
        .get_session(pn_addr.as_str())
        .await
        .unwrap()
        .expect("donor session persisted");

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    raw.put_session(pn_addr.as_str(), &stored).await.unwrap();
    let (release, gate) = async_channel::unbounded();
    let (entered, arrived) = async_channel::unbounded();
    probe.gate_method = "get_session";
    probe.gate = Some(gate);
    probe.entered = Some(entered);
    let fail_reads = Arc::new(std::sync::atomic::AtomicBool::new(true));
    probe.fail_before_method = Some(("get_session", fail_reads.clone()));
    let arm_gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
    probe.gate_enabled = Some(arm_gate.clone());
    let (runtime, detached, completed) = counting_runtime();
    let (client, transport) =
        crate::test_utils::create_iq_test_client_with_runtime(Arc::new(probe), runtime).await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let own_pn: Jid = format!("{OWN_PN}@s.whatsapp.net").parse().unwrap();
    let own_lid: Jid = format!("{OWN_LID}@lid").parse().unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(own_pn.clone())))
        .await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(own_lid)))
        .await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetAccount(Some(peer_test_account_proto())))
        .await;
    for user in [Arc::from(PEER_PN), Arc::from(OWN_PN)] {
        client
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user,
                devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();
    }
    client.enter_live_mode_for_tests();
    arm_gate.store(true, std::sync::atomic::Ordering::Release);

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_CO_1");
    let leader_query = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &leader_query,
        &lid_answer(&leader_query, &peer_pn, Some(PEER_LID)),
    )
    .await;
    // First park: the discovery probe read, which fails after release
    // and therefore cannot warm the cache for the checkout.
    tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
        .await
        .expect("probe read must park")
        .unwrap();
    release.send(()).await.unwrap();
    // Second park: the checkout read itself.
    tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
        .await
        .expect("checkout read must park")
        .unwrap();
    fail_reads.store(false, std::sync::atomic::Ordering::Release);
    arm_gate.store(false, std::sync::atomic::Ordering::Release);
    let spawned_baseline = detached.load(std::sync::atomic::Ordering::SeqCst);
    client.notify_connection_shutdown();
    release.send(()).await.unwrap();

    let first = finish_send(send1).await;
    assert!(
        matches!(
            first,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "send must stop stale after retirement, got {first:?}"
    );
    wait_learn_worker_completed(&completed, spawned_baseline).await;
    let backend = client.persistence_manager.backend();
    let (record, checkout) = client
        .signal_cache
        .checkout_session(&pn_addr, backend.as_ref())
        .await
        .expect("PN session must be checkoutable again after the stale return");
    let record = record.expect("original PN session record");
    assert_eq!(record.serialize().unwrap(), stored.to_vec());
    assert!(
        raw.get_session(lid_addr.as_str()).await.unwrap().is_none(),
        "no LID session may be written after retirement"
    );
    assert!(
        !client
            .signal_cache
            .has_session(&lid_addr, backend.as_ref())
            .await
            .unwrap(),
        "no LID session may reach the cache after retirement"
    );
    let _ = client
        .signal_cache
        .restore_session_from_checkout(&pn_addr, record, checkout, true);
    drop(donor);
}

/// Seed the migration winner/loser pair: a newer PN roster ([0, 7]) in
/// the backend only, and an older LID roster ([0]) visible in cache.
async fn seed_registry_winner_loser(
    client: &Arc<Client>,
    raw: &Arc<dyn wacore::store::traits::Backend>,
) {
    let now = wacore::time::now_secs();
    raw.update_device_list(wacore::store::traits::DeviceListRecord {
        user: Arc::from(PEER_PN),
        devices: [
            wacore::store::traits::DeviceInfo::new(0, None),
            wacore::store::traits::DeviceInfo::new(7, None),
        ]
        .into(),
        timestamp: now + 100,
        phash: None,
        raw_id: None,
    })
    .await
    .unwrap();
    let older_lid = wacore::store::traits::DeviceListRecord {
        user: Arc::from(PEER_LID),
        devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
        timestamp: now - 100,
        phash: None,
        raw_id: None,
    };
    raw.update_device_list(older_lid.clone()).await.unwrap();
    let guard = client.device_topology.lock_registry().await;
    client
        .device_registry_cache
        .try_insert(
            &guard,
            Arc::clone(&older_lid.user),
            Arc::new(older_lid),
            [PEER_LID, PEER_PN],
        )
        .await
        .unwrap();
}

/// Success control for the winner/loser seeding: no retirement, the
/// migration installs the newer roster under the LID and deletes the
/// PN row, and lookups see companion 7.
#[tokio::test]
async fn registry_migration_success_installs_newer_roster_and_deletes_pn() {
    let (client, _transport, _peer_pn) = pn_recipient_client(true).await;
    let peer_lid: Jid = format!("{PEER_LID}@lid").parse().unwrap();
    let raw = client.persistence_manager.backend();
    seed_registry_winner_loser(&client, &raw).await;

    client
        .add_lid_pn_mapping(
            PEER_LID,
            PEER_PN,
            crate::lid_pn_cache::LearningSource::Usync,
        )
        .await
        .unwrap();
    assert!(
        raw.get_devices(PEER_PN).await.unwrap().is_none(),
        "successful migration deletes the PN row"
    );
    let lid_devices = client
        .get_devices_from_registry(&peer_lid)
        .await
        .expect("LID registry lookup");
    assert!(lid_devices.contains(&peer_lid.with_device(7)));
}

/// Pre-admission control: retirement lands before the migration write,
/// while it is parked on the first backend read. No LID write happens,
/// the durable PN roster stays intact, and the cached older LID roster
/// remains the correct answer.
#[tokio::test]
async fn registry_migration_retired_before_update_writes_nothing() {
    use crate::store::release::tests::ProbeBackend;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let (release, gate) = async_channel::unbounded();
    let (entered, arrived) = async_channel::unbounded();
    probe.gate_method = "get_devices";
    probe.gate_once = true;
    probe.gate = Some(gate);
    probe.entered = Some(entered);
    let arm_gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
    probe.gate_enabled = Some(arm_gate.clone());
    let (client, transport, peer_pn) = pn_recipient_client_on_backend(Arc::new(probe)).await;
    let peer_lid: Jid = format!("{PEER_LID}@lid").parse().unwrap();
    seed_registry_winner_loser(&client, &raw).await;
    arm_gate.store(true, std::sync::atomic::Ordering::Release);

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_REG_PRE");
    let leader_query = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &leader_query,
        &lid_answer(&leader_query, &peer_pn, Some(PEER_LID)),
    )
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
        .await
        .expect("registry migration must reach the parked read")
        .unwrap();

    client.notify_connection_shutdown();
    release.send(()).await.unwrap();

    let first = finish_send(send1).await;
    assert!(
        matches!(
            first,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "send must stop stale after retirement, got {first:?}"
    );
    let lid_row = raw
        .get_devices(PEER_LID)
        .await
        .unwrap()
        .expect("older LID row remains");
    assert!(
        !lid_row.devices.iter().any(|device| device.device_id() == 7),
        "no LID write may land after pre-admission retirement"
    );
    let pn_row = raw
        .get_devices(PEER_PN)
        .await
        .unwrap()
        .expect("durable PN row remains");
    assert!(pn_row.devices.iter().any(|device| device.device_id() == 7));
    let lid_devices = client
        .get_devices_from_registry(&peer_lid)
        .await
        .expect("LID registry lookup");
    assert!(
        !lid_devices.contains(&peer_lid.with_device(7)),
        "cached older LID roster is still correct when nothing was written"
    );
}

/// After-commit failure branch: the backend update lands but reports
/// an error. Both cached aliases must be evicted so the next lookup
/// reloads the committed durable rows instead of the older rosters.
#[tokio::test]
async fn registry_migration_after_commit_failure_evicts_stale_cache() {
    use crate::store::release::tests::ProbeBackend;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    // Preset before setup: seeding below writes device rows through
    // the raw backend and direct cache inserts, never through the
    // gated update method.
    probe.fail_after_method = Some("update_device_list");
    let (client, _transport) =
        crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let own_pn: Jid = format!("{OWN_PN}@s.whatsapp.net").parse().unwrap();
    let own_lid: Jid = format!("{OWN_LID}@lid").parse().unwrap();
    let peer_pn: Jid = format!("{PEER_PN}@s.whatsapp.net").parse().unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(own_pn.clone())))
        .await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(own_lid)))
        .await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetAccount(Some(peer_test_account_proto())))
        .await;
    {
        let guard = client.device_topology.lock_registry().await;
        for user in [Arc::from(PEER_PN), Arc::from(OWN_PN)] {
            let record = wacore::store::traits::DeviceListRecord {
                user: Arc::clone(&user),
                devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            };
            raw.update_device_list(record.clone()).await.unwrap();
            client
                .device_registry_cache
                .try_insert(&guard, user, Arc::new(record), [PEER_PN, PEER_LID])
                .await
                .unwrap();
        }
    }
    client.enter_live_mode_for_tests();
    crate::test_utils::seed_peer_session(&client, &peer_pn).await;
    let peer_lid: Jid = format!("{PEER_LID}@lid").parse().unwrap();
    seed_registry_winner_loser(&client, &raw).await;

    // Drive the migration through the plain durable learn. Its worker
    // swallows the migration backend error, so the learn still succeeds.
    client
        .add_lid_pn_mapping(
            PEER_LID,
            PEER_PN,
            crate::lid_pn_cache::LearningSource::Usync,
        )
        .await
        .unwrap();
    let lid_row = raw
        .get_devices(PEER_LID)
        .await
        .unwrap()
        .expect("committed LID row");
    assert!(
        lid_row.devices.iter().any(|device| device.device_id() == 7),
        "the after-commit write landed in the backend"
    );
    let lid_devices = client
        .get_devices_from_registry(&peer_lid)
        .await
        .expect("LID registry lookup");
    assert!(
        lid_devices.contains(&peer_lid.with_device(7)),
        "next LID lookup must reload the committed roster, got {lid_devices:?}"
    );
    let pn_devices = client
        .get_devices_from_registry(&peer_pn)
        .await
        .expect("PN registry lookup");
    assert!(
        pn_devices.contains(&peer_pn.with_device(7)),
        "next PN lookup must reload the durable roster, got {pn_devices:?}"
    );
}

/// Cache store that parks the first armed PN-namespace read, so a test
/// can move the account while the DM branch's cache lookup is in
/// flight. Delegates everything to an in-process map.
struct GatedCacheStore {
    inner: std::sync::Mutex<std::collections::HashMap<(String, String), Vec<u8>>>,
    armed: Arc<std::sync::atomic::AtomicBool>,
    gets: portable_atomic::AtomicU64,
    entered: async_channel::Sender<()>,
    release: async_channel::Receiver<()>,
}

#[async_trait::async_trait]
impl crate::cache_store::CacheStore for GatedCacheStore {
    async fn get(
        &self,
        namespace: &str,
        key: &str,
    ) -> crate::cache_store::CacheResult<Option<Vec<u8>>> {
        // Park only the second armed read: send preparation reads the
        // peer mapping once before the DM branch snapshot is taken, so
        // the branch lookup is the second armed read.
        let get_no = (namespace == "lid_pn_by_pn"
            && self.armed.load(std::sync::atomic::Ordering::SeqCst))
        .then(|| self.gets.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1);
        if get_no == Some(2) {
            let _ = self.entered.send(()).await;
            let _ = self.release.recv().await;
        }
        Ok(self
            .inner
            .lock()
            .unwrap()
            .get(&(namespace.to_string(), key.to_string()))
            .cloned())
    }

    async fn set(
        &self,
        namespace: &str,
        key: &str,
        value: &[u8],
        _ttl: Option<std::time::Duration>,
    ) -> crate::cache_store::CacheResult<()> {
        self.inner
            .lock()
            .unwrap()
            .insert((namespace.to_string(), key.to_string()), value.to_vec());
        Ok(())
    }

    async fn delete(&self, namespace: &str, key: &str) -> crate::cache_store::CacheResult<()> {
        self.inner
            .lock()
            .unwrap()
            .remove(&(namespace.to_string(), key.to_string()));
        Ok(())
    }

    async fn clear(&self, namespace: &str) -> crate::cache_store::CacheResult<()> {
        self.inner
            .lock()
            .unwrap()
            .retain(|(ns, _), _| ns != namespace);
        Ok(())
    }
}

#[tokio::test]
async fn bounded_alias_cache_distinguishes_related_writes_during_pair_reads() {
    use crate::client::PairVerdict;
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};
    use std::sync::atomic::Ordering;

    for (changed_phone, expected) in [
        ("15555550169", PairVerdict::Current),
        (PEER_PN, PairVerdict::Unknown),
    ] {
        let (release, gate) = async_channel::unbounded();
        let (entered, arrived) = async_channel::unbounded();
        let store = Arc::new(GatedCacheStore {
            inner: std::sync::Mutex::new(std::collections::HashMap::new()),
            armed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            gets: portable_atomic::AtomicU64::new(0),
            entered,
            release: gate,
        });
        let mut config = crate::cache_config::CacheConfig::default();
        config.cache_stores.lid_pn_cache = Some(store.clone());
        let (client, _) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(wacore::store::InMemoryBackend::new()),
            Arc::new(crate::TokioRuntime),
            config,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                PEER_LID,
                PEER_PN,
                100,
                LearningSource::Usync,
            ))
            .await;

        store.armed.store(true, Ordering::SeqCst);
        assert!(
            client
                .lid_pn_cache
                .get_entry_by_phone(PEER_PN)
                .await
                .is_some()
        );
        let verdict = tokio::spawn({
            let client = client.clone();
            async move { client.pair_verdict(PEER_PN, PEER_LID).await }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
            .await
            .unwrap()
            .unwrap();
        client
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                "100000000000169",
                changed_phone,
                200,
                LearningSource::Usync,
            ))
            .await;
        release.send(()).await.unwrap();
        assert_eq!(verdict.await.unwrap(), expected);
    }
}

/// The DM branch reads its device snapshot, then awaits the cache
/// lookup. Replacing the account LID while that read is parked must
/// stop the send before any query: the lookup scope is bound to the
/// snapshot the branch started with, not to whatever account is live
/// when the cold query runs. A fresh send under the new account then
/// resolves and learns normally.
#[tokio::test]
async fn dm_send_binds_lookup_to_branch_snapshot_not_live_account() {
    let (release, gate) = async_channel::unbounded();
    let (entered, arrived) = async_channel::unbounded();
    let store = Arc::new(GatedCacheStore {
        inner: std::sync::Mutex::new(std::collections::HashMap::new()),
        armed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        gets: portable_atomic::AtomicU64::new(0),
        entered,
        release: gate,
    });
    let mut config = crate::cache_config::CacheConfig::default();
    config.cache_stores.lid_pn_cache = Some(store.clone());
    let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
        Arc::new(wacore::store::InMemoryBackend::new()),
        Arc::new(crate::TokioRuntime),
        config,
    )
    .await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let own_pn: Jid = format!("{OWN_PN}@s.whatsapp.net").parse().unwrap();
    let own_lid: Jid = format!("{OWN_LID}@lid").parse().unwrap();
    let peer_pn: Jid = format!("{PEER_PN}@s.whatsapp.net").parse().unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetId(Some(own_pn.clone())))
        .await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(own_lid)))
        .await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetAccount(Some(peer_test_account_proto())))
        .await;
    for user in [Arc::from(PEER_PN), Arc::from(OWN_PN)] {
        client
            .update_device_list(wacore::store::traits::DeviceListRecord {
                user,
                devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
                timestamp: wacore::time::now_secs(),
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();
    }
    client.enter_live_mode_for_tests();
    crate::test_utils::seed_peer_session(&client, &peer_pn).await;
    store.armed.store(true, std::sync::atomic::Ordering::SeqCst);

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_SNAP_1");
    tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
        .await
        .expect("cache lookup must park at the gate")
        .unwrap();

    let other_lid: Jid = "100000000000109@lid".parse().unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLid(Some(other_lid.clone())))
        .await;
    release.send(()).await.unwrap();

    let first = finish_send(send1).await;
    assert!(
        matches!(
            first,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "send bound to the old snapshot must stop stale, got {first:?}"
    );
    assert_eq!(
        transport.sent_count(),
        0,
        "no stale query or stanza may be issued for the old snapshot"
    );
    assert_eq!(
        client.lid_pn_cache.get_current_lid(&peer_pn.user).await,
        None,
        "nothing may be learned for the old snapshot"
    );

    client
        .update_device_list(wacore::store::traits::DeviceListRecord {
            user: other_lid.user.as_str().into(),
            devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        })
        .await
        .unwrap();
    let index = transport.sent_count();
    let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_SNAP_2");
    let fresh_query = request_id_of(&transport, index).await;
    crate::test_utils::answer_iq(
        &client,
        &fresh_query,
        &lid_answer(&fresh_query, &peer_pn, Some(PEER_LID)),
    )
    .await;
    let second = finish_send(send2).await;
    assert!(
        second.is_ok(),
        "fresh send under B must succeed: {second:?}"
    );
    assert_eq!(
        client
            .lid_pn_cache
            .get_current_lid(&peer_pn.user)
            .await
            .as_deref(),
        Some(PEER_LID),
        "fresh send learns under its own scope"
    );
}

/// Leader and joiner both stop on retirement before a held mapping
/// lock is released: the leader's fetch wait races the same shutdown
/// signal the joiner races, instead of parking until admission.
#[tokio::test]
async fn lid_leader_and_joiner_stop_on_retirement_before_lock_release() {
    let (runtime, detached, completed) = counting_runtime();
    let (client, transport, peer_pn) = pn_recipient_client_with_runtime_backend(
        Arc::new(wacore::store::InMemoryBackend::new()),
        runtime,
    )
    .await;

    let mutation = client.lid_pn_cache.lock_mutation().await;
    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_LDR_1");
    let leader_query = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_LDR_2");
    wait_for_lid_joiner(&client).await;
    let detached_baseline = detached.load(std::sync::atomic::Ordering::SeqCst);
    crate::test_utils::answer_iq(
        &client,
        &leader_query,
        &lid_answer(&leader_query, &peer_pn, Some(PEER_LID)),
    )
    .await;
    // Prove the learn worker was submitted and is queued behind the
    // held mutation lock before retiring, so admission rejection —
    // not a leader that never submitted — is what the cache assert
    // below exercises.
    crate::test_utils::poll_until("lid learn worker submitted", || {
        detached.load(std::sync::atomic::Ordering::SeqCst) > detached_baseline
    })
    .await;
    let spawned_baseline = detached.load(std::sync::atomic::Ordering::SeqCst);

    client.notify_connection_shutdown();
    let first = finish_send(send1).await;
    let second = finish_send(send2).await;
    assert!(
        matches!(
            first,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "leader must stop on retirement before lock release, got {first:?}"
    );
    assert!(
        matches!(
            second,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "joiner must stop on retirement before lock release, got {second:?}"
    );
    assert_eq!(transport.sent_count(), 1, "only the original query");

    drop(mutation);
    wait_learn_worker_completed(&completed, spawned_baseline).await;
    assert_eq!(
        client.lid_pn_cache.get_current_lid(&peer_pn.user).await,
        None,
        "queued worker must not record after admission rejection"
    );
}

/// Parked backend put plus retirement: leader and joiner both stop
/// stale before the gate releases, and the already admitted write
/// still completes coherently afterwards (the detached worker is
/// never cancelled by the leader's exit).
#[tokio::test]
async fn lid_leader_and_joiner_stop_on_retirement_during_parked_put() {
    use crate::store::release::tests::ProbeBackend;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let (release, gate) = async_channel::unbounded();
    let (entered, arrived) = async_channel::unbounded();
    probe.gate_method = "put_lid_mapping";
    probe.gate_once = true;
    probe.gate = Some(gate);
    probe.entered = Some(entered);
    let arm_gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
    probe.gate_enabled = Some(arm_gate.clone());
    let (client, transport, peer_pn) = pn_recipient_client_on_backend(Arc::new(probe)).await;
    arm_gate.store(true, std::sync::atomic::Ordering::Release);

    let send1 = spawn_public_send(&client, peer_pn.clone(), "LID_PARKRET_1");
    let leader_query = request_id_of(&transport, 0).await;
    let send2 = spawn_public_send(&client, peer_pn.clone(), "LID_PARKRET_2");
    wait_for_lid_joiner(&client).await;
    crate::test_utils::answer_iq(
        &client,
        &leader_query,
        &lid_answer(&leader_query, &peer_pn, Some(PEER_LID)),
    )
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
        .await
        .expect("learn worker must reach the parked put")
        .unwrap();

    client.notify_connection_shutdown();
    let first = finish_send(send1).await;
    let second = finish_send(send2).await;
    assert!(
        matches!(
            first,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "leader must stop on retirement before put release, got {first:?}"
    );
    assert!(
        matches!(
            second,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "joiner must stop on retirement before put release, got {second:?}"
    );
    assert_eq!(transport.sent_count(), 1, "only the original query");

    release.send(()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if raw.get_lid_mapping(PEER_LID).await.unwrap().is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("admitted put must complete coherently after release");
    assert_eq!(
        client
            .lid_pn_cache
            .get_current_lid(&peer_pn.user)
            .await
            .as_deref(),
        Some(PEER_LID),
        "the admitted write lands despite both callers stopping"
    );
}

/// Gated backend client ready for a first scoped learn that parks in
/// its persist put, with a PN tc token already filed.
async fn parked_first_learn_setup() -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
    Jid,
    Arc<dyn wacore::store::traits::Backend>,
    async_channel::Sender<()>,
    async_channel::Receiver<()>,
) {
    let (client, transport, peer_pn, raw, release, arrived, _, _) =
        parked_first_learn_setup_inner(false).await;
    (client, transport, peer_pn, raw, release, arrived)
}

/// Same setup, additionally parking the token write that follows the put.
async fn parked_first_learn_setup_gated_token() -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
    Jid,
    Arc<dyn wacore::store::traits::Backend>,
    async_channel::Sender<()>,
    async_channel::Receiver<()>,
    async_channel::Sender<()>,
    async_channel::Receiver<()>,
) {
    let (client, transport, peer_pn, raw, release, arrived, token_release, token_arrived) =
        parked_first_learn_setup_inner(true).await;
    (
        client,
        transport,
        peer_pn,
        raw,
        release,
        arrived,
        token_release.expect("token gate configured"),
        token_arrived.expect("token gate configured"),
    )
}

#[allow(clippy::type_complexity)]
async fn parked_first_learn_setup_inner(
    gate_token_write: bool,
) -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
    Jid,
    Arc<dyn wacore::store::traits::Backend>,
    async_channel::Sender<()>,
    async_channel::Receiver<()>,
    Option<async_channel::Sender<()>>,
    Option<async_channel::Receiver<()>>,
) {
    use crate::store::release::tests::ProbeBackend;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let (release, gate) = async_channel::unbounded();
    let (entered, arrived) = async_channel::unbounded();
    probe.gate_method = "put_lid_mapping";
    probe.gate_once = true;
    probe.gate = Some(gate);
    probe.entered = Some(entered);
    let arm_gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
    probe.gate_enabled = Some(arm_gate.clone());
    let mut token_release = None;
    let mut token_arrived = None;
    let mut arm_token_gate = None;
    if gate_token_write {
        let (release2, gate2) = async_channel::unbounded();
        let (entered2, arrived2) = async_channel::unbounded();
        probe.second_gate_method = "store_received_tc_token";
        probe.second_gate_once = true;
        probe.second_gate = Some(gate2);
        probe.second_entered = Some(entered2);
        let arm_token = Arc::new(std::sync::atomic::AtomicBool::new(false));
        probe.second_gate_enabled = Some(arm_token.clone());
        token_release = Some(release2);
        token_arrived = Some(arrived2);
        arm_token_gate = Some(arm_token);
    }
    let (client, transport, peer_pn) = pn_recipient_client_on_backend(Arc::new(probe)).await;
    raw.store_received_tc_token(
        PEER_PN,
        &wacore::types::byte_roles::TcToken::from_vec(b"old-token".to_vec()),
        wacore::time::now_secs(),
    )
    .await
    .unwrap();
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLidMigrated(true))
        .await;
    // Seed the LID-side registry record and session a migrated account
    // would already have, so the fresh send resolves without a warmup
    // IQ even when the migration batch itself is skipped on retirement.
    let peer_lid: Jid = format!("{PEER_LID}@lid").parse().unwrap();
    client
        .update_device_list(wacore::store::traits::DeviceListRecord {
            user: Arc::from(PEER_LID),
            devices: [wacore::store::traits::DeviceInfo::new(0, None)].into(),
            timestamp: wacore::time::now_secs(),
            phash: None,
            raw_id: None,
        })
        .await
        .unwrap();
    crate::test_utils::seed_peer_session(&client, &peer_lid).await;
    arm_gate.store(true, std::sync::atomic::Ordering::Release);
    if let Some(arm_token) = &arm_token_gate {
        arm_token.store(true, std::sync::atomic::Ordering::Release);
    }
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLidMigrated(true))
        .await;
    let raw_backend: Arc<dyn wacore::store::traits::Backend> = raw;
    (
        client,
        transport,
        peer_pn,
        raw_backend,
        release,
        arrived,
        token_release,
        token_arrived,
    )
}

async fn park_first_learn(
    client: &Arc<Client>,
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    peer_pn: &Jid,
    id: &str,
    arrived: &mut async_channel::Receiver<()>,
) -> tokio::task::JoinHandle<Result<SendResult, SendError>> {
    let send1 = spawn_public_send(client, peer_pn.clone(), id);
    let leader_query = request_id_of(transport, transport.sent_count().saturating_sub(1)).await;
    crate::test_utils::answer_iq(
        client,
        &leader_query,
        &lid_answer(&leader_query, peer_pn, Some(PEER_LID)),
    )
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
        .await
        .expect("learn worker must reach the parked put")
        .unwrap();
    send1
}

/// Same-account reconnect after a parked first learn: retirement lands
/// during the admitted put. The token repair belonging to the admitted
/// pair completes inside the ownership reservation. A send issued
/// during the park still goes out without the token; only the next
/// send after the repair attaches it under its LID, with no repeated
/// LID query.
#[tokio::test]
async fn scoped_first_learn_token_survives_same_account_reconnect() {
    let (client, transport, peer_pn, raw, release, mut arrived) = parked_first_learn_setup().await;
    let sender_ts = wacore::time::now_secs();
    raw.touch_tc_token_sender_timestamp(PEER_PN, sender_ts)
        .await
        .unwrap();
    let send1 = park_first_learn(
        &client,
        &transport,
        &peer_pn,
        "LID_TOK_RECON_1",
        &mut arrived,
    )
    .await;

    client.notify_connection_shutdown();
    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::Acquire);
    client.reset_connection_shutdown();

    // A fresh send arriving during the still-parked write completes on
    // the already-recorded mapping: no query, and no token yet because
    // the repair has not run. It does not wait on the parked put.
    let queries_before = count_lid_queries(&transport).await;
    let during = spawn_public_send(&client, peer_pn.clone(), "LID_TOK_DURING");
    let during = finish_send(during).await;
    assert!(
        during.is_ok(),
        "fresh send during park must succeed: {during:?}"
    );
    assert_eq!(
        count_lid_queries(&transport).await,
        queries_before,
        "fresh send during park needs no LID query"
    );
    assert_eq!(
        message_tctoken_content(&transport, "LID_TOK_DURING").await,
        None,
        "token attaches only after the admitted repair lands"
    );

    // The original send stops stale before the put is released; the
    // detached worker is not cancelled by that exit.
    let first = finish_send(send1).await;
    assert!(
        matches!(
            first,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "original send must stop stale after retirement, got {first:?}"
    );
    release.send(()).await.unwrap();
    // Completion barrier: the worker holds the mutation guard through
    // persist and the inline repair, so reacquiring it proves both are
    // done, regardless of when the stale send returned.
    {
        let guard = client.lid_pn_cache.lock_mutation().await;
        drop(guard);
    }
    let lid_token = raw
        .get_tc_token(PEER_LID)
        .await
        .unwrap()
        .expect("token repaired to LID by the admitted learn");
    assert_eq!(lid_token.token.as_slice(), b"old-token");
    assert_eq!(
        lid_token.sender_timestamp,
        Some(sender_ts),
        "sender timestamp copied along with the token bytes"
    );
    assert!(
        raw.get_tc_token(PEER_PN).await.unwrap().is_some(),
        "retirement during the repair leaves the PN copy in place"
    );

    let fresh = spawn_public_send(&client, peer_pn.clone(), "LID_TOK_FRESH");
    let result = finish_send(fresh).await;
    assert!(result.is_ok(), "fresh send must succeed: {result:?}");
    assert_eq!(
        count_lid_queries(&transport).await,
        queries_before,
        "fresh send needs no LID query"
    );
    assert_eq!(
        message_tctoken_content(&transport, "LID_TOK_FRESH").await,
        Some(b"old-token".to_vec()),
        "fresh send attaches the repaired LID tc token"
    );
    // The copied sender timestamp is in the current bucket, so the fresh
    // send scheduled no redundant issuance. Assert the scheduling
    // predicate itself: a spawned issuance task may not have run yet when
    // the send returns, so frame counts alone prove nothing here.
    let tc_config = client.tc_token_config().await;
    assert!(
        !wacore::iq::tctoken::should_send_new_tc_token_with_at(
            lid_token.sender_timestamp,
            &tc_config,
            sender_ts,
        ),
        "copied sender bucket must suppress same-bucket reissuance"
    );
}

/// Sender-only variant of the reconnect control: the PN row carries no
/// token bytes, only a current sender timestamp. Retirement during the
/// admitted put must not strand that bucket on the PN key. The repair
/// copies the timestamp to the LID row, leaves the PN row in place
/// (retirement still gates the delete), and a fresh send needs no LID
/// query and schedules no issuance.
#[tokio::test]
async fn scoped_first_learn_sender_only_token_survives_same_account_reconnect() {
    let (client, transport, peer_pn, raw, release, mut arrived) = parked_first_learn_setup().await;
    raw.delete_tc_token(PEER_PN).await.unwrap();
    let sender_ts = wacore::time::now_secs();
    raw.touch_tc_token_sender_timestamp(PEER_PN, sender_ts)
        .await
        .unwrap();
    let send1 = park_first_learn(
        &client,
        &transport,
        &peer_pn,
        "LID_TOK_SENDER_1",
        &mut arrived,
    )
    .await;

    client.notify_connection_shutdown();
    client
        .connection_generation
        .fetch_add(1, std::sync::atomic::Ordering::Acquire);
    client.reset_connection_shutdown();
    let first = finish_send(send1).await;
    assert!(
        matches!(
            first,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ),
        "original send must stop stale after retirement, got {first:?}"
    );
    release.send(()).await.unwrap();
    {
        let guard = client.lid_pn_cache.lock_mutation().await;
        drop(guard);
    }
    let lid_token = raw
        .get_tc_token(PEER_LID)
        .await
        .unwrap()
        .expect("sender timestamp copied to LID by the admitted learn");
    assert!(
        lid_token.token.is_empty(),
        "sender-only row carries no token bytes"
    );
    assert_eq!(
        lid_token.sender_timestamp,
        Some(sender_ts),
        "sender timestamp copied along with the admitted repair"
    );
    assert!(
        raw.get_tc_token(PEER_PN).await.unwrap().is_some(),
        "retirement during the repair leaves the PN row in place"
    );

    let queries_before = count_lid_queries(&transport).await;
    let fresh = spawn_public_send(&client, peer_pn.clone(), "LID_TOK_SENDER_FRESH");
    let result = finish_send(fresh).await;
    assert!(result.is_ok(), "fresh send must succeed: {result:?}");
    assert_eq!(
        count_lid_queries(&transport).await,
        queries_before,
        "fresh send needs no LID query"
    );
    assert_eq!(
        message_tctoken_content(&transport, "LID_TOK_SENDER_FRESH").await,
        None,
        "sender-only row attaches no token bytes"
    );
    let tc_config = client.tc_token_config().await;
    assert!(
        !wacore::iq::tctoken::should_send_new_tc_token_with_at(
            lid_token.sender_timestamp,
            &tc_config,
            sender_ts,
        ),
        "copied sender bucket must suppress same-bucket reissuance"
    );
}

/// Changed-account control: the identity swap queues behind device
/// ownership while the admitted learn is parked first in its put and
/// then in the token write that follows it, so the token repair
/// completes under the original account first and the swap applies
/// only afterwards. Each park is witnessed directly: ownership try-lock
/// fails and the swap future is still Pending, with no waiting loop.
#[tokio::test]
async fn scoped_first_learn_token_repairs_before_identity_swap_lands() {
    let (client, _transport, _peer_pn, raw, release, arrived, token_release, token_arrived) =
        parked_first_learn_setup_gated_token().await;
    let original_pn = client.persistence_manager.get_device_snapshot().pn.clone();
    let scope = client.cold_lid_scope();
    let relearn = {
        let client = client.clone();
        tokio::spawn(async move {
            client
                .add_lid_pn_mapping_scoped(
                    PEER_LID,
                    PEER_PN,
                    crate::lid_pn_cache::LearningSource::Usync,
                    scope,
                )
                .await
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
        .await
        .expect("relearn must reach the parked put")
        .unwrap();

    let other_pn: Jid = "13025550109@s.whatsapp.net".parse().unwrap();
    let other_lid: Jid = "100000000000109@lid".parse().unwrap();
    let swap_client = client.clone();
    let swap_pn = other_pn.clone();
    let mut swap = Box::pin(async move {
        swap_client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(swap_pn)))
            .await;
        swap_client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(other_lid)))
            .await;
    });
    assert!(
        matches!(futures::poll!(swap.as_mut()), std::task::Poll::Pending),
        "identity swap completed while the admitted put held ownership"
    );
    assert!(
        client
            .persistence_manager
            .try_lock_device_ownership()
            .is_none(),
        "put park must hold device ownership"
    );
    assert_eq!(
        client.persistence_manager.get_device_snapshot().pn,
        original_pn,
        "swap must not land during the put park"
    );

    release.send(()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), token_arrived.recv())
        .await
        .expect("relearn must reach the parked token write")
        .unwrap();
    assert!(
        matches!(futures::poll!(swap.as_mut()), std::task::Poll::Pending),
        "identity swap completed while the token write held ownership"
    );
    assert!(
        client
            .persistence_manager
            .try_lock_device_ownership()
            .is_none(),
        "token-write park must still hold device ownership"
    );
    assert_eq!(
        client.persistence_manager.get_device_snapshot().pn,
        original_pn,
        "swap must not land during the token-write park"
    );

    token_release.send(()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), swap)
        .await
        .expect("swap must complete after the admitted repair lands");
    let relearn = tokio::time::timeout(std::time::Duration::from_secs(5), relearn)
        .await
        .expect("relearn must finish")
        .expect("learn task");
    assert!(relearn.is_ok(), "admitted relearn completes: {relearn:?}");
    let lid_token = raw
        .get_tc_token(PEER_LID)
        .await
        .unwrap()
        .expect("token repaired under the original account");
    assert_eq!(lid_token.token.as_slice(), b"old-token");
    assert_eq!(
        client.persistence_manager.get_device_snapshot().pn,
        Some(other_pn),
        "swap applied only after the admitted repair"
    );
}

/// Remap control: a second scoped learn remaps the PN to a different
/// LID behind the parked first learn. A replacement PN token filed
/// during the park must end up moved by the first repair, not lost.
#[tokio::test]
async fn scoped_first_learn_token_survives_remap_behind_parked_put() {
    const PEER_LID2: &str = "100000000000103";
    let (client, _transport, _peer_pn, raw, release, arrived) = parked_first_learn_setup().await;
    let scope = client.cold_lid_scope();
    let relearn = {
        let client = client.clone();
        tokio::spawn(async move {
            client
                .add_lid_pn_mapping_scoped(
                    PEER_LID,
                    PEER_PN,
                    crate::lid_pn_cache::LearningSource::Usync,
                    scope,
                )
                .await
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
        .await
        .expect("first learn must reach the parked put")
        .unwrap();
    raw.store_received_tc_token(
        PEER_PN,
        &wacore::types::byte_roles::TcToken::from_vec(b"new-token".to_vec()),
        wacore::time::now_secs() + 10,
    )
    .await
    .unwrap();
    let remap_scope = client.cold_lid_scope();
    let remap = {
        let client = client.clone();
        tokio::spawn(async move {
            client
                .add_lid_pn_mapping_scoped(
                    PEER_LID2,
                    PEER_PN,
                    crate::lid_pn_cache::LearningSource::Usync,
                    remap_scope,
                )
                .await
        })
    };
    release.send(()).await.unwrap();

    let relearn = tokio::time::timeout(std::time::Duration::from_secs(5), relearn)
        .await
        .expect("first learn must finish")
        .expect("learn task");
    assert!(relearn.is_ok(), "first learn completes: {relearn:?}");
    let remap = tokio::time::timeout(std::time::Duration::from_secs(5), remap)
        .await
        .expect("remap learn must finish")
        .expect("learn task");
    assert!(remap.is_ok(), "remap learn completes: {remap:?}");
    let lid_token = raw
        .get_tc_token(PEER_LID)
        .await
        .unwrap()
        .expect("replacement token moved to the first LID");
    assert_eq!(lid_token.token.as_slice(), b"new-token");
    assert!(
        raw.get_tc_token(PEER_PN).await.unwrap().is_none(),
        "PN token row moved, not duplicated or lost"
    );
    assert!(
        raw.get_tc_token(PEER_LID2).await.unwrap().is_none(),
        "remap learn carries no token repair of its own"
    );
}

/// Exactly one token repair per scoped pair: the inline repair under
/// ownership moves the admitted token and deliberately preserves a
/// replacement filed during its store. The post-migration token loop
/// must not run again for the same pair and delete that replacement.
#[tokio::test]
async fn scoped_relearn_repairs_token_exactly_once() {
    use crate::store::release::tests::ProbeBackend;

    let (mut probe, _) = ProbeBackend::new();
    let raw = probe.backend.clone();
    let (release, gate) = async_channel::unbounded();
    let (entered, arrived) = async_channel::unbounded();
    probe.gate_method = "after:store_received_tc_token";
    probe.gate_once = true;
    probe.gate = Some(gate);
    probe.entered = Some(entered);
    let arm_gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
    probe.gate_enabled = Some(arm_gate.clone());
    let (client, _transport, _peer_pn) = pn_recipient_client_on_backend(Arc::new(probe)).await;
    client
        .add_lid_pn_mapping(
            PEER_LID,
            PEER_PN,
            crate::lid_pn_cache::LearningSource::Usync,
        )
        .await
        .unwrap();
    raw.store_received_tc_token(
        PEER_PN,
        &wacore::types::byte_roles::TcToken::from_vec(b"old-token".to_vec()),
        wacore::time::now_secs(),
    )
    .await
    .unwrap();
    arm_gate.store(true, std::sync::atomic::Ordering::Release);

    let scope = client.cold_lid_scope();
    let relearn = {
        let client = client.clone();
        tokio::spawn(async move {
            client
                .add_lid_pn_mapping_scoped(
                    PEER_LID,
                    PEER_PN,
                    crate::lid_pn_cache::LearningSource::Usync,
                    scope,
                )
                .await
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), arrived.recv())
        .await
        .expect("token repair must reach the parked store")
        .unwrap();
    raw.store_received_tc_token(
        PEER_PN,
        &wacore::types::byte_roles::TcToken::from_vec(b"new-token".to_vec()),
        wacore::time::now_secs() + 10,
    )
    .await
    .unwrap();
    release.send(()).await.unwrap();

    let relearn = tokio::time::timeout(std::time::Duration::from_secs(5), relearn)
        .await
        .expect("relearn must finish")
        .expect("learn task");
    assert!(relearn.is_ok(), "scoped relearn completes: {relearn:?}");
    let pn_token = raw
        .get_tc_token(PEER_PN)
        .await
        .unwrap()
        .expect("replacement PN token survives");
    assert_eq!(pn_token.token.as_slice(), b"new-token");
    let lid_token = raw
        .get_tc_token(PEER_LID)
        .await
        .unwrap()
        .expect("admitted copy under LID");
    assert_eq!(lid_token.token.as_slice(), b"old-token");
}

#[tokio::test]
async fn dm_alias_roster_proof_stops_when_the_account_retires() {
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};
    use crate::store::release::tests::ProbeBackend;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use wacore::store::traits::{DeviceInfo, DeviceListRecord};

    for warm in [false, true] {
        let (mut backend, _) = ProbeBackend::new();
        let enabled = Arc::new(AtomicBool::new(false));
        let (_release, gate) = async_channel::bounded(1);
        let (entered, parked) = async_channel::bounded(1);
        backend.gate_method = "get_devices_batch";
        // The cold resolver reads the paired sender before verifying the
        // peer alias's memo evidence.
        backend.gate_skip = usize::from(!warm);
        backend.gate_enabled = Some(Arc::clone(&enabled));
        backend.gate = Some(gate);
        backend.entered = Some(entered);
        let (client, transport, peer) = pn_recipient_client_on_backend(Arc::new(backend)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        let peer_lid = Jid::lid(PEER_LID);
        client
            .lid_pn_cache
            .add(&LidPnEntry::with_timestamp(
                PEER_LID,
                PEER_PN,
                100,
                LearningSource::Usync,
            ))
            .await;
        client
            .update_device_list(DeviceListRecord {
                user: PEER_LID.into(),
                devices: [DeviceInfo::new(0, None)].into(),
                timestamp: 100,
                phash: None,
                raw_id: None,
            })
            .await
            .unwrap();
        crate::test_utils::seed_peer_session(&client, &peer_lid).await;
        if warm {
            tokio::time::timeout(
                Duration::from_secs(5),
                spawn_public_send(&client, peer.clone(), "ALIAS_MEMO_WARM"),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap();
            assert!(client.dm_devices_memo.get(&peer).await.is_some());
        }

        let previous_queries = count_lid_queries(&transport).await;
        enabled.store(true, Ordering::Release);
        let send = spawn_public_send(&client, peer, "ALIAS_MEMO_RETIRE");
        tokio::time::timeout(Duration::from_secs(5), parked.recv())
            .await
            .unwrap()
            .unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(Jid::lid("100000000001889"))))
            .await;
        let result = tokio::time::timeout(Duration::from_secs(5), send)
            .await
            .expect("the retired DM stops while storage remains parked")
            .unwrap();
        assert!(matches!(
            result,
            Err(SendError::Client(ClientError::StaleConnectionGeneration))
        ));
        assert_eq!(count_lid_queries(&transport).await, previous_queries);
        let mut messages = 0;
        for index in 0..transport.sent_count() {
            let frame = crate::test_utils::decode_sent_iq(&transport, index).await;
            if frame.get().tag.as_ref() == "message" {
                messages += 1;
            }
        }
        assert_eq!(messages, usize::from(warm));
    }
}
