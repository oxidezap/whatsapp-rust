use super::*;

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
