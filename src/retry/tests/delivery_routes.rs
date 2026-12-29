use super::*;
#[test]
fn resolve_retry_chat_info_broadcast_uses_participant_device() {
    let broadcast = "1234567890@broadcast";
    let participant = "12025550101:9@s.whatsapp.net";
    let node = NodeBuilder::new("receipt")
        .attr("participant", participant)
        .build();
    let receipt = make_test_receipt(broadcast);
    let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), None, None);

    assert!(info.chat.is_broadcast_list());
    assert_eq!(info.requester, participant.parse::<Jid>().unwrap());
}

use crate::sender_key_device_cache::SenderKeyDeviceMap;
use wacore::client::context::GroupRoutingInfo;
use wacore::types::message::AddressingMode;

#[test]
fn colliding_dm_retry_without_recipient_still_routes_to_the_remote_device() {
    let pn = Jid::pn_device("15550001111", 3);
    let lid = Jid::lid_device("100000000000111", 3);
    let node = NodeBuilder::new("receipt").build();
    for peer in [
        Jid::lid_device(pn.user.as_str(), 3),
        Jid::pn_device(lid.user.as_str(), 3),
    ] {
        let receipt = make_test_receipt(&peer.to_string());
        let info = resolve_retry_chat_info(&receipt, &node.as_node_ref(), Some(&pn), Some(&lid));
        assert_eq!(info.chat, peer.to_non_ad());
        assert_eq!(info.requester, peer);
    }
}

#[tokio::test]
async fn cache_miss_uses_the_group_delivery_namespace() {
    for mode in [AddressingMode::Pn, AddressingMode::Lid] {
        let client = retry_repair_client("cold_delivery_routes").await;
        let group = Jid::group("120363000000000006");
        let lid = Jid::lid("15550001111");
        let phone = Jid::pn(lid.user.as_str());
        client
            .add_lid_pn_mapping(
                &lid.user,
                &phone.user,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .unwrap();
        let roster = GroupRoutingInfo::with_lid_to_pn_map(
            vec![lid.clone()],
            mode,
            [(lid.user.clone(), phone.clone())].into(),
        );
        client
            .get_group_cache()
            .insert(group.clone(), Arc::new(roster))
            .await;
        let key = group.to_string();
        client
            .persistence_manager
            .set_sender_key_status(
                &key,
                &[
                    (phone.to_string().as_str(), true),
                    (lid.to_string().as_str(), true),
                ],
            )
            .await
            .unwrap();
        let requester = if mode == AddressingMode::Pn {
            &lid
        } else {
            &phone
        };
        drive_group_retry_with_keys(&client, &group, requester, "COLD-RETRY").await;
        let rows = client
            .persistence_manager
            .get_sender_key_devices(&key)
            .await
            .unwrap();
        let map = SenderKeyDeviceMap::from_db_rows(&rows);
        assert_eq!(map.key_status(&lid), Some(false), "{mode:?}");
        assert_eq!(
            map.key_status(&phone),
            Some(mode == AddressingMode::Lid),
            "{mode:?}"
        );
    }
}

#[tokio::test]
async fn exact_lid_retry_cools_both_the_stale_and_current_phone_rows() {
    let client = retry_repair_client("stale_delivery_route").await;
    let group = Jid::group("120363000000000006");
    let key = group.to_string();
    let lid = Jid::lid("100000000000112");
    let old = Jid::pn("15550001111");
    let current = Jid::pn("15550001112");
    for number in [&old, &current] {
        client
            .add_lid_pn_mapping(
                &lid.user,
                &number.user,
                crate::lid_pn_cache::LearningSource::Usync,
            )
            .await
            .unwrap();
    }
    let roster = GroupRoutingInfo::with_lid_to_pn_map(
        vec![lid.clone()],
        AddressingMode::Pn,
        [(lid.user.clone(), old.clone())].into(),
    );
    let info = RetryChatInfo {
        chat: group.clone(),
        requester: lid.clone(),
        original_from: group,
        recipient: None,
        is_bot: false,
        is_fbid_bot_retry: false,
    };
    for _ in 0..2 {
        client
            .persistence_manager
            .set_sender_key_status(
                &key,
                &[
                    (old.to_string().as_str(), true),
                    (current.to_string().as_str(), true),
                ],
            )
            .await
            .unwrap();
        client
            .mark_requester_for_fresh_skdm(&info, &lid, Some(&roster))
            .await;
        let rows = client
            .persistence_manager
            .get_sender_key_devices(&key)
            .await
            .unwrap();
        let map = SenderKeyDeviceMap::from_db_rows(&rows);
        assert_eq!(map.key_status(&old), Some(false));
        assert_eq!(map.key_status(&current), Some(false));
    }
}
