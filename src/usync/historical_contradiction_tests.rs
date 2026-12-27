//! Historical-LID contradiction staging requires same-account proof.

use super::tests::signed_key_index_bytes;
use super::*;
use crate::test_utils::create_test_client;

/// A historical LID still pointing at a phone whose forward entry
/// names another LID is a contradiction staging must prove
/// against, in strict and group modes alike: a hosted row for it
/// carrying a different key is rejected without touching the old
/// account's anchor, a remap over it with only the old phone's
/// identity stored is not saved, and the same remap with
/// same-account identity proof is. A legitimate hosted sibling
/// of the current pair stays accepted.
#[tokio::test]
async fn staged_historical_lid_contradiction_requires_same_account_proof() {
    use wacore::libsignal::protocol::KeyPair;
    use wacore::usync::{UserDeviceList, UsyncDevice, UsyncLidMapping};

    fn hosted_list(user: Jid, account: &KeyPair) -> UserDeviceList {
        let fixture = signed_key_index_bytes(vec![1], 1);
        let mut signed =
            waproto::codec::adv_signed_key_index_list_decode(fixture.as_slice()).unwrap();
        let details = signed.details.as_ref().unwrap();
        signed.account_signature = Some(
            account
                .private_key
                .calculate_signature(
                    &[&[6, 2], details.as_slice()].concat(),
                    &mut rand::make_rng::<rand::rngs::StdRng>(),
                )
                .unwrap()
                .to_vec(),
        );
        signed.account_signature_key = Some(account.public_key.public_key_bytes().to_vec());
        UserDeviceList {
            user,
            devices: vec![
                UsyncDevice::new(0, None),
                UsyncDevice::new(99, Some(1)).with_hosting(true),
            ],
            phash: None,
            key_index_bytes: Some(crate::SignedKeyIndexBytes::from_vec(
                waproto::codec::adv_signed_key_index_list_to_vec(&signed),
            )),
        }
    }

    async fn seed_history(client: &Client, phone: &Jid, old_lid: &Jid, current_lid: &Jid) {
        for (lid, created_at) in [(old_lid, 1), (current_lid, 2)] {
            client
                .lid_pn_cache
                .add(&wacore::types::lid_pn::LidPnEntry {
                    lid: lid.user.as_str().into(),
                    phone_number: phone.user.as_str().into(),
                    created_at,
                    learning_source: wacore::types::lid_pn::LearningSource::Usync,
                })
                .await;
        }
        crate::test_utils::seed_adv_primary(client, phone).await;
    }

    let phone = Jid::pn("12025550183");
    let old_lid = Jid::lid("100000000000183");
    let current_lid = Jid::lid("100000000000184");
    let trusted = IdentityKeyBytes::from_bytes(
        *crate::test_utils::adv_test_account()
            .public_key
            .public_key_bytes(),
    );
    let foreign = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());

    // Strict: hosted row for the historical LID, foreign key.
    let client = create_test_client().await;
    seed_history(&client, &phone, &old_lid, &current_lid).await;
    let error = client
        .apply_device_list_response(
            &DeviceListResponse {
                device_lists: vec![hosted_list(old_lid.clone(), &foreign)],
                lid_mappings: Vec::new(),
            },
            DeviceListApplyMode::StrictRefresh,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("conflicting account identities in ADV response"),
        "strict historical hosted row must conflict: {error}"
    );
    assert_eq!(
        client.cached_adv_account_identity(&phone).await.unwrap(),
        Some(trusted),
        "old account anchor untouched"
    );
    assert_eq!(
        client.cached_adv_account_identity(&old_lid).await.unwrap(),
        None,
        "foreign key not anchored under the historical LID"
    );
    client.signal_shutdown_sync();

    // Group: the contradiction drops, the peer applies.
    let client = create_test_client().await;
    seed_history(&client, &phone, &old_lid, &current_lid).await;
    let peer = Jid::pn("12025550185");
    crate::test_utils::seed_adv_primary(&client, &peer).await;
    let devices = client
        .apply_device_list_response(
            &DeviceListResponse {
                device_lists: vec![
                    hosted_list(old_lid.clone(), &foreign),
                    UserDeviceList {
                        user: peer.clone(),
                        devices: vec![UsyncDevice::new(0, None), UsyncDevice::new(7, Some(1))],
                        phash: None,
                        key_index_bytes: Some(signed_key_index_bytes(vec![1], 1)),
                    },
                ],
                lid_mappings: Vec::new(),
            },
            DeviceListApplyMode::GroupRefresh,
            None,
            Some(&[old_lid.clone(), peer.clone()]),
        )
        .await
        .unwrap()
        .expect("group publication");
    assert!(
        devices.contains(&peer.with_device(7)),
        "peer applies: {devices:?}"
    );
    assert!(
        !devices
            .iter()
            .any(|device| device.user == old_lid.user && device.device == 99),
        "historical hosted row dropped: {devices:?}"
    );
    assert_eq!(
        client.cached_adv_account_identity(&phone).await.unwrap(),
        Some(trusted)
    );
    client.signal_shutdown_sync();

    // Remap over the historical LID with only the old phone's
    // identity stored: neither with a foreign hosted row nor
    // mapping-only is it saved.
    let client = create_test_client().await;
    seed_history(&client, &phone, &old_lid, &current_lid).await;
    let new_phone = Jid::pn("12025550186");
    for device_lists in [vec![hosted_list(old_lid.clone(), &foreign)], Vec::new()] {
        let error = client
            .apply_device_list_response(
                &DeviceListResponse {
                    device_lists,
                    lid_mappings: vec![UsyncLidMapping {
                        phone_number: new_phone.user.clone(),
                        lid: old_lid.user.clone(),
                    }],
                },
                DeviceListApplyMode::StrictRefresh,
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("conflicting account identities in ADV response"),
            "unproven remap must conflict: {error}"
        );
        assert_eq!(
            client
                .lid_pn_cache
                .get_phone_number(&old_lid.user)
                .await
                .as_deref(),
            Some(phone.user.as_str()),
            "remap not learned over the old phone"
        );
        assert_eq!(
            client.lid_pn_cache.get_current_lid(&new_phone.user).await,
            None
        );
    }
    client.signal_shutdown_sync();

    // The same remap with same-account proof: the new phone
    // already holds the old account's key, and its signed row
    // desires that same key.
    let client = create_test_client().await;
    seed_history(&client, &phone, &old_lid, &current_lid).await;
    crate::test_utils::seed_adv_primary(&client, &new_phone).await;
    client
        .apply_device_list_response(
            &DeviceListResponse {
                device_lists: vec![UserDeviceList {
                    user: new_phone.clone(),
                    devices: vec![UsyncDevice::new(0, None), UsyncDevice::new(7, Some(1))],
                    phash: None,
                    key_index_bytes: Some(signed_key_index_bytes(vec![1], 1)),
                }],
                lid_mappings: vec![UsyncLidMapping {
                    phone_number: new_phone.user.clone(),
                    lid: old_lid.user.clone(),
                }],
            },
            DeviceListApplyMode::StrictRefresh,
            None,
            None,
        )
        .await
        .unwrap()
        .expect("proven remap publication");
    assert_eq!(
        client
            .lid_pn_cache
            .get_phone_number(&old_lid.user)
            .await
            .as_deref(),
        Some(new_phone.user.as_str()),
        "proven remap learned"
    );
    client.signal_shutdown_sync();

    // Legitimate hosted siblings of the current pair, in both
    // hosted namespaces, stay accepted with the account's key.
    for sibling in [
        Jid::new(current_lid.user.clone(), wacore_binary::Server::HostedLid),
        Jid::new(phone.user.clone(), wacore_binary::Server::Hosted),
    ] {
        let client = create_test_client().await;
        client
            .lid_pn_cache
            .add(&wacore::types::lid_pn::LidPnEntry {
                lid: current_lid.user.as_str().into(),
                phone_number: phone.user.as_str().into(),
                created_at: 1,
                learning_source: wacore::types::lid_pn::LearningSource::Usync,
            })
            .await;
        crate::test_utils::seed_adv_primary(&client, &phone).await;
        client
            .apply_device_list_response(
                &DeviceListResponse {
                    device_lists: vec![hosted_list(
                        sibling.clone(),
                        crate::test_utils::adv_test_account(),
                    )],
                    lid_mappings: Vec::new(),
                },
                DeviceListApplyMode::StrictRefresh,
                None,
                None,
            )
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("hosted sibling {sibling} publication"));
        assert_eq!(
            client.cached_adv_account_identity(&phone).await.unwrap(),
            Some(trusted),
            "hosted sibling keeps the account anchor"
        );
        client.signal_shutdown_sync();
    }
}
