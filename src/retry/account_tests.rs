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
