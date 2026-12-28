use super::*;

/// A message to our own chat addresses each own device exactly once and
/// never the sending device itself.
#[tokio::test]
async fn dm_devices_memo_self_dm_stays_correct() {
    let client = create_test_client().await;
    setup_device_record(&client, DM_OWN_PN, &[0, 1, 2, 4]).await;
    let recipient = Jid::pn(DM_OWN_PN);

    let first = resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
        .await
        .expect("self-DM resolve");
    assert_eq!(
        device_ids_of(first.devices(), DM_OWN_PN),
        vec![0, 2, 4],
        "the sending device is excluded and no device is addressed twice"
    );
    assert_eq!(first.devices().len(), 3, "no cross-namespace duplicates");

    let second = resolve_dm(&client, &recipient, crate::cache::Freshness::CachePreferred)
        .await
        .expect("repeat self-DM resolve");
    assert_eq!(dm_recomputes(&client), 1, "a repeat self-DM hits the memo");
    assert!(Arc::ptr_eq(&first, &second));
}

#[tokio::test]
async fn dm_devices_memo_keeps_a_recipient_matching_the_senders_other_namespace() {
    let client = create_test_client().await;
    let own = dm_own_jid();
    let lid = dm_own_lid_jid();
    let recipient = Jid::lid(DM_OWN_PN);
    setup_device_record(&client, DM_OWN_PN, &[0, 1]).await;
    for _ in 0..2 {
        let resolved = client
            .resolve_dm_devices_memoized(
                &recipient,
                &recipient,
                &own,
                Some(&lid),
                crate::cache::Freshness::CachePreferred,
            )
            .await
            .unwrap();
        assert_eq!(
            device_ids_of(resolved.recipient_devices(), DM_OWN_PN),
            [0, 1]
        );
        assert_eq!(resolved.own_other_devices(), &[Jid::lid(DM_OWN_LID)]);
    }
    assert_eq!(dm_recomputes(&client), 1);
}
