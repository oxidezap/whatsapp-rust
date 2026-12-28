use super::sender_retirement::{
    group_roster_reply, publish_sender, seed_peer_alias, signed_roster_row,
};
use super::*;
use crate::features::status::StatusSendOptions;
use crate::send::{SendError, SendResult};
use wacore::proto_helpers::MessageBuilderExt;

fn start_status_refresh(
    client: &Arc<Client>,
    recipients: Vec<Jid>,
) -> tokio::task::JoinHandle<Result<SendResult, SendError>> {
    let client = Arc::clone(client);
    tokio::spawn(async move {
        client
            .send_status_message(
                waproto::whatsapp::Message::text("strict audience"),
                &recipients,
                StatusSendOptions::default()
                    .with_device_freshness(crate::cache::Freshness::Refresh),
            )
            .await
    })
}

fn primary_row(user: &Jid) -> wacore_binary::Node {
    NodeBuilder::new("user")
        .attr("jid", user)
        .children([NodeBuilder::new("devices")
            .children([NodeBuilder::new("device-list")
                .children([NodeBuilder::new("device").attr("id", "0").build()])
                .build()])
            .build()])
        .build()
}

fn invalid_signed_row(user: &Jid) -> wacore_binary::Node {
    let valid = signed_key_index_bytes(vec![1], 1);
    let mut envelope = waproto::codec::adv_signed_key_index_list_decode(valid.as_slice()).unwrap();
    envelope.account_signature.as_mut().unwrap()[0] ^= 1;
    let invalid = crate::SignedKeyIndexBytes::from_vec(
        waproto::codec::adv_signed_key_index_list_to_vec(&envelope),
    );
    adv_wire_response_with_device(user, invalid, 8)
        .get_optional_child("usync")
        .unwrap()
        .get_optional_child("list")
        .unwrap()
        .children()
        .unwrap()[0]
        .clone()
}

async fn reply(
    client: &Arc<Client>,
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    frame: usize,
    rows: Vec<wacore_binary::Node>,
) -> Vec<Jid> {
    let request = decode_sent_iq(transport, frame).await;
    let id = request.get().attrs().optional_string("id").unwrap();
    let users = request
        .get()
        .get_optional_child("usync")
        .unwrap()
        .get_optional_child("list")
        .unwrap()
        .children()
        .unwrap()
        .iter()
        .map(|row| row.attrs().optional_jid("jid").unwrap())
        .collect();
    answer_iq(client, &id, &group_roster_reply(rows)).await;
    users
}

fn assert_missing_recipient(result: Result<SendResult, SendError>, recipient: &Jid) {
    assert!(
        matches!(
            result,
            Err(SendError::DeviceSync(error))
                if matches!(error.kind(), DeviceSyncErrorKind::EmptyDeviceListForUser(user) if user == recipient)
        ),
        "expected missing primary for {recipient}"
    );
}

#[tokio::test]
async fn strict_status_refresh_rejects_a_recipient_lost_to_a_storage_collision() {
    for recover_identity in [false, true] {
        let (client, transport) = create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let phone = Jid::pn("15550103301");
        let lid = Jid::lid("100000000000301");
        let peer = Jid::lid(phone.user.clone());
        let recovering = Jid::lid("100000000000302");
        publish_sender(&client, &phone, &lid).await;
        seed_adv_primary(&client, &recovering).await;
        let mut audience = vec![peer.clone()];
        let mut rows = vec![primary_row(&phone), primary_row(&peer)];
        if recover_identity {
            audience.push(recovering.clone());
            rows.push(invalid_signed_row(&recovering));
        }
        let refresh = start_status_refresh(&client, audience);
        reply(&client, &transport, 0, rows).await;
        if recover_identity {
            let subjects = reply(
                &client,
                &transport,
                1,
                vec![signed_roster_row(&recovering, 8)],
            )
            .await;
            assert_eq!(subjects.as_slice(), std::slice::from_ref(&recovering));
            let subjects = reply(
                &client,
                &transport,
                2,
                vec![
                    primary_row(&phone),
                    primary_row(&peer),
                    signed_roster_row(&recovering, 8),
                ],
            )
            .await;
            assert!(subjects.contains(&peer));
            assert!(subjects.contains(&recovering));
        }
        let result = tokio::time::timeout(Duration::from_secs(5), refresh)
            .await
            .unwrap()
            .unwrap();
        assert_missing_recipient(result, &peer);
        assert_eq!(transport.sent_count(), if recover_identity { 3 } else { 1 });
    }
}

#[tokio::test]
async fn strict_status_refresh_does_not_count_a_discarded_echo_for_another_lid() {
    let (client, transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103303");
    let lid = Jid::lid("100000000000303");
    let peer_phone = Jid::pn("15550103304");
    let expected_lid = Jid::lid("100000000000304");
    let echoed_lid = Jid::lid("100000000000305");
    publish_sender(&client, &phone, &lid).await;
    seed_peer_alias(&client, &peer_phone, &expected_lid).await;
    seed_adv_primary(&client, &echoed_lid).await;
    let mut saved = registry_record_with_device(&echoed_lid, 7);
    saved.timestamp = 1_800_000_000;
    saved.phash = Some(mark_signed_phash(None));
    client
        .persistence_manager
        .backend()
        .update_device_list(saved)
        .await
        .unwrap();

    let refresh = start_status_refresh(&client, vec![peer_phone.clone(), echoed_lid.clone()]);
    let signed = signed_roster_row(&echoed_lid, 8);
    let echoed = NodeBuilder::new("user")
        .attr("jid", &echoed_lid)
        .attr("pn_jid", &peer_phone)
        .children([signed.get_optional_child("devices").unwrap().clone()])
        .build();
    let subjects = reply(&client, &transport, 0, vec![primary_row(&phone), echoed]).await;
    assert!(subjects.contains(&peer_phone));
    assert!(subjects.contains(&echoed_lid));
    let result = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .unwrap()
        .unwrap();

    assert_missing_recipient(result, &expected_lid);
    assert_eq!(transport.sent_count(), 1);
    assert_eq!(
        client
            .lid_pn_cache
            .get_current_lid(&peer_phone.user)
            .await
            .as_deref(),
        Some(expected_lid.user.as_str())
    );
}

#[tokio::test]
async fn strict_status_refresh_keeps_a_known_alias_without_a_mapping_echo() {
    let (client, transport) = create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let phone = Jid::pn("15550103306");
    let lid = Jid::lid("100000000000306");
    let peer_phone = Jid::pn("15550103307");
    let peer_lid = Jid::lid("100000000000307");
    publish_sender(&client, &phone, &lid).await;
    seed_peer_alias(&client, &peer_phone, &peer_lid).await;
    let (_, revision) = client.device_sync_account_and_revision();
    let refresh = tokio::spawn({
        let client = Arc::clone(&client);
        let phone = phone.clone();
        let peer_phone = peer_phone.clone();
        async move {
            client
                .fetch_status_devices_for_paired_sender(
                    &lid,
                    &phone,
                    revision,
                    vec![phone.clone(), peer_phone],
                    crate::cache::Freshness::Refresh,
                )
                .await
        }
    });
    reply(
        &client,
        &transport,
        0,
        vec![
            primary_row(&phone),
            primary_row(&peer_phone),
            primary_row(&peer_lid),
        ],
    )
    .await;
    let devices = tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert!(devices.contains(&peer_lid));
    assert!(!devices.contains(&peer_phone));
}
