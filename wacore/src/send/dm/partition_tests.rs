use super::*;

/// Classification is in place, so a fan-out that drops nothing keeps the
/// caller's allocation: the freeze into a boxed slice is a no-op when the
/// input was already exact, and no per-partition `Vec` is ever built.
#[test]
fn partition_dm_devices_reuses_an_exact_input_allocation() {
    let own_jid = Jid::lid_device("123456789".to_owned(), 7);
    // `vec![]` allocates exactly three slots, so the freeze below has no
    // slack to hand back and must leave the buffer where it is.
    let devices = vec![
        Jid::lid_device("987654321".to_owned(), 0),
        Jid::lid_device("123456789".to_owned(), 0),
        Jid::lid_device("987654321".to_owned(), 1),
    ];
    let allocation = devices.as_ptr();

    let partitioned = partition_dm_devices(devices, &own_jid, None);

    assert_eq!(partitioned.devices.as_ptr(), allocation);
    assert_eq!(partitioned.devices.len(), 3);
}

#[test]
fn partition_dm_devices_splits_recipients_from_own_devices() {
    let own_jid = Jid::lid_device("123456789".to_owned(), 7);
    let devices = vec![
        Jid::lid_device("987654321".to_owned(), 0),
        Jid::lid_device("123456789".to_owned(), 0),
        own_jid.clone(),
        Jid::lid_device("987654321".to_owned(), 1),
    ];

    let partitioned = partition_dm_devices(devices, &own_jid, None);

    // The sending device is dropped, so the frozen slice holds exactly the
    // three survivors rather than the four slots it was built in.
    assert_eq!(partitioned.devices.len(), 3);
    assert_eq!(partitioned.valid_devices().len(), 3);
    assert_eq!(partitioned.recipient_devices().len(), 2);
    assert_eq!(partitioned.own_other_devices().len(), 1);
    assert!(
        partitioned
            .recipient_devices()
            .iter()
            .all(|device| device.user == "987654321")
    );
    assert_eq!(partitioned.own_other_devices()[0].device, 0);
}

#[test]
fn partition_dm_devices_keeps_recipient_when_digits_match_the_other_namespace() {
    let own_pn = Jid::pn_device("15550001111".to_owned(), 3);
    let own_lid = Jid::lid_device("777000111222333".to_owned(), 3);

    let recipient_pn_with_our_lid_digits = Jid::pn_device(own_lid.user.to_string(), 0);
    let recipient_lid_with_our_pn_digits = Jid::lid_device(own_pn.user.to_string(), 3);
    let devices = vec![
        recipient_pn_with_our_lid_digits.clone(),
        recipient_lid_with_our_pn_digits.clone(),
        Jid::pn_device(own_pn.user.to_string(), 0),
        Jid::lid_device(own_lid.user.to_string(), 0),
        own_pn.clone(),
        own_lid.clone(),
    ];

    let partitioned = partition_dm_devices(devices, &own_pn, Some(&own_lid));
    let recipients = partitioned.recipient_devices();
    let own_other = partitioned.own_other_devices();

    assert!(recipients.contains(&recipient_pn_with_our_lid_digits));
    assert!(
        recipients.contains(&recipient_lid_with_our_pn_digits),
        "a recipient LID that shares digits with our phone number and our device id must stay a recipient"
    );
    assert_eq!(recipients.len(), 2);
    assert_eq!(own_other.len(), 2);
    assert!(
        own_other
            .iter()
            .any(|d| d.user == own_pn.user && !d.server.is_lid_family() && d.device == 0)
    );
    assert!(
        own_other
            .iter()
            .any(|d| d.user == own_lid.user && d.server.is_lid_family() && d.device == 0)
    );
}

#[test]
fn forced_distribution_and_phash_keep_the_other_namespace() {
    let own = Jid::lid_device("15550001111", 3);
    let peer = Jid::pn_device(own.user.as_str(), 3);
    let mut devices = vec![own.clone(), peer.clone()];
    retain_skdm_distribution_targets(&mut devices, &own);
    assert_eq!(devices.as_slice(), std::slice::from_ref(&peer));
    let hash_set = build_group_phash_set(&devices, &own);
    assert!(hash_set.contains(&own) && hash_set.contains(&peer));
}
