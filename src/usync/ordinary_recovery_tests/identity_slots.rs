//! Accounts whose phone-number and LID slots hold different primary keys.

use super::*;

/// WA Web resolves a phone-number wid to its LID before addressing the
/// identity store (`WAWebSignalAddress.toString`), so once the pair is known
/// only the LID slot is read. A key left behind in the phone-number slot by a
/// reinstall must not keep the account's new devices out.
#[tokio::test]
async fn stale_pn_identity_does_not_shadow_the_lid_identity() {
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};
    // A reply repeating the known mapping goes through staging as well.
    for (addressed_by_lid, mapped) in [(false, false), (false, true), (true, false), (true, true)] {
        for group in [false, true] {
            let (client, transport) = create_iq_test_client().await;
            let pn = Jid::pn("12025550199");
            let lid = Jid::lid("100000000000199");
            client
                .lid_pn_cache
                .add(&LidPnEntry::new(
                    lid.user.as_str(),
                    pn.user.as_str(),
                    LearningSource::Usync,
                ))
                .await;
            crate::test_utils::seed_adv_primary(&client, &lid).await;
            client
                .signal_cache
                .put_identity(&pn.to_protocol_address(), &[42; 32])
                .await;
            let user = if addressed_by_lid { &lid } else { &pn };
            let mut response = migration_response(user);
            if mapped {
                response.lid_mappings.push(wacore::usync::UsyncLidMapping {
                    phone_number: pn.user.clone(),
                    lid: lid.user.clone(),
                });
            }
            let users = [user.clone()];
            let (mode, scope) = if group {
                (DeviceListApplyMode::GroupRefresh, Some(users.as_slice()))
            } else {
                (DeviceListApplyMode::StrictRefresh, None)
            };
            let devices = client
                .apply_device_list_response(&response, mode, None, scope)
                .await
                .unwrap_or_else(|error| {
                    panic!("lid={addressed_by_lid}, mapped={mapped}, group={group}: {error:#}")
                })
                .unwrap();
            assert!(
                devices.contains(&user.with_device(7)),
                "lid={addressed_by_lid}, mapped={mapped}, group={group}: {devices:?}"
            );
            assert!(transport.sent().is_empty(), "no recovery IQ is needed");
            client.signal_shutdown_sync();
        }
    }
}

/// One member whose PN and LID primaries disagree must not block the fanout
/// of a cache-preferred group send (it once muted a 962-member group).
#[tokio::test]
async fn group_send_skips_a_cold_contact_with_conflicting_primaries() {
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};
    for group in [false, true] {
        let (client, transport) = create_iq_test_client().await;
        let bad = Jid::pn("12025550197");
        let lid = Jid::lid("100000000000197");
        let good = Jid::pn("12025550198");
        client
            .lid_pn_cache
            .add(&LidPnEntry::new(
                lid.user.as_str(),
                bad.user.as_str(),
                LearningSource::Usync,
            ))
            .await;
        for user in [&bad, &lid, &good] {
            crate::test_utils::seed_adv_primary(&client, user).await;
        }
        client
            .signal_cache
            .put_identity(&lid.to_protocol_address(), &[42; 32])
            .await;
        let wires: Vec<_> = [&bad, &good]
            .into_iter()
            .map(|user| {
                adv_wire_response(user, signed_key_index_bytes(vec![1], 1))
                    .get_optional_child("usync")
                    .unwrap()
                    .get_optional_child("list")
                    .unwrap()
                    .children()
                    .unwrap()[0]
                    .clone()
            })
            .collect();
        let wire = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("usync")
                .children([NodeBuilder::new("list").children(wires).build()])
                .build()])
            .build();
        let caller = {
            let client = client.clone();
            let users = vec![bad.clone(), good.clone()];
            tokio::spawn(async move {
                if group {
                    client.get_group_user_devices_owned(users).await
                } else {
                    client
                        .get_user_devices_owned(users)
                        .await
                        .map(|devices| (devices, true))
                }
            })
        };
        // The LID key does not sign this list. A direct refresh recovers the
        // contact, here refused by the server; a group send must not wait on it.
        let refusal = NodeBuilder::new("iq")
            .attr("type", "error")
            .children([NodeBuilder::new("error")
                .attr("code", "400")
                .attr("text", "bad-request")
                .build()])
            .build();
        let server = async {
            let mut sent = 0;
            loop {
                let iq = decode_sent_iq(&transport, sent).await;
                sent += 1;
                let node = iq.get();
                let id = node.attrs().optional_string("id").unwrap().into_owned();
                let is_usync = node.get_optional_child("usync").is_some();
                answer_iq(&client, &id, if is_usync { &wire } else { &refusal }).await;
            }
        };
        let result = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                result = caller => result,
                () = server => unreachable!("the server loop never ends"),
            }
        })
        .await
        .unwrap()
        .unwrap();
        if group {
            let (devices, complete) = result.unwrap();
            assert!(!complete, "a partial fanout must not be memoized");
            assert!(devices.contains(&good.with_device(2)));
            assert!(!devices.iter().any(|device| device.user == bad.user));
            assert_eq!(transport.sent().len(), 1, "no recovery IQ on a group send");
        } else {
            assert!(
                result.is_err(),
                "a strict refresh reports the refused recovery"
            );
        }
        client.signal_shutdown_sync();
    }
}

/// The replaced key reported to the host is the LID slot's, however the reply
/// addressed the account.
#[test]
fn replaced_identity_reports_the_lid_slot() {
    use crate::usync::account_identity::replaced_identity;
    let (pn, lid) = (Jid::pn("12025550199"), Jid::lid("100000000000199"));
    let (old_pn, old_lid, new) = (
        IdentityKeyBytes::from_bytes([1; 32]),
        IdentityKeyBytes::from_bytes([2; 32]),
        IdentityKeyBytes::from_bytes([3; 32]),
    );
    let slot = |user: &Jid, key| (user.to_protocol_address(), Some(key));
    let by_pn = [slot(&pn, old_pn), slot(&lid, old_lid)];
    let by_lid = [slot(&lid, old_lid), slot(&pn, old_pn)];
    assert_eq!(replaced_identity(&pn, &by_pn, new), Some(old_lid));
    assert_eq!(replaced_identity(&lid, &by_lid, new), Some(old_lid));
    let lid_current = [slot(&pn, old_pn), slot(&lid, new)];
    assert_eq!(replaced_identity(&pn, &lid_current, new), None);
    assert_eq!(
        replaced_identity(&pn, &[slot(&pn, old_pn)], new),
        Some(old_pn)
    );
    assert_eq!(replaced_identity(&pn, &[slot(&pn, new)], new), None);
}

/// The companions of a phone-number roster are certified by the key that
/// verified the roster, not by the one left in the phone-number slot.
#[tokio::test]
async fn companion_anchor_matches_the_key_that_verified_the_list() {
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};
    let (client, _transport) = create_iq_test_client().await;
    let (pn, lid) = (Jid::pn("12025550199"), Jid::lid("100000000000199"));
    let stale = IdentityKeyBytes::from_bytes([42; 32]);
    client
        .signal_cache
        .put_identity(&pn.to_protocol_address(), stale.as_bytes())
        .await;
    crate::test_utils::seed_adv_primary(&client, &lid).await;
    let anchor = async |jid: Jid| client.companion_account_identity(&jid).await.unwrap();
    assert_eq!(
        anchor(pn.with_device(7)).await,
        Some(stale),
        "an unknown pair proves nothing about the LID slot"
    );
    let entry = LidPnEntry::new(lid.user.as_str(), pn.user.as_str(), LearningSource::Usync);
    client.lid_pn_cache.add(&entry).await;
    let trusted = client.device_list_account_identity(&pn).await.unwrap();
    assert!(trusted.is_some_and(|key| key != stale));
    assert_eq!(anchor(pn.with_device(7)).await, trusted);
    assert_eq!(anchor(lid.with_device(7)).await, trusted);
    // A hosted LID companion anchors on the LID primary without reading the
    // phone-number slot, even a malformed one.
    client
        .signal_cache
        .put_identity(&pn.to_protocol_address(), &[42; 31])
        .await;
    let hosted: Jid = "100000000000199:99@hosted.lid".parse().unwrap();
    assert_eq!(anchor(hosted).await, trusted);
    client
        .signal_cache
        .put_identity(&pn.to_protocol_address(), stale.as_bytes())
        .await;
    // An empty LID slot falls back to the reciprocal phone-number key, the
    // fallback device-list verification itself uses, so a known companion
    // fetched by its planned LID address is not dropped for want of a
    // primary bundle.
    client
        .signal_cache
        .delete_identity(&lid.to_protocol_address())
        .await;
    assert_eq!(anchor(lid.with_device(7)).await, Some(stale));
    client
        .signal_cache
        .delete_identity(&pn.to_protocol_address())
        .await;
    assert_eq!(
        anchor(pn.with_device(7)).await,
        None,
        "a cold slot bootstraps instead of borrowing the other one"
    );
    client.signal_shutdown_sync();
}

/// A phone-number companion installs behind both primaries: the LID slot holds
/// the key its bundle is checked against.
#[tokio::test]
async fn companion_anchor_lock_covers_the_lid_slot() {
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};
    let (client, _transport) = create_iq_test_client().await;
    let (pn, lid) = (Jid::pn("12025550199"), Jid::lid("100000000000199"));
    let companion = pn.with_device(7);
    assert_eq!(client.lock_companion_anchor(&companion).await.0.len(), 1);
    assert!(client.lock_companion_anchor(&pn).await.0.is_empty());
    let entry = LidPnEntry::new(lid.user.as_str(), pn.user.as_str(), LearningSource::Usync);
    client.lid_pn_cache.add(&entry).await;
    let lid_slot = client
        .session_lock_for(lid.to_protocol_address().as_str())
        .await;
    let publishing = lid_slot.lock_arc().await;
    let mut install = Box::pin(client.lock_companion_anchor(&companion));
    assert!(futures::poll!(install.as_mut()).is_pending());
    drop(publishing);
    let guards = tokio::time::timeout(Duration::from_secs(5), install)
        .await
        .unwrap();
    assert_eq!(guards.0.len(), 2);
    assert!(guards.1.is_some(), "mapping held through the install");
    assert_eq!(
        guards.2,
        Some(lid.clone()),
        "anchor bound to the locked alias"
    );
    assert!(
        client.lid_pn_cache.try_lock_mutation().is_none(),
        "mapping learning cannot move the account mid-install"
    );
    assert!(lid_slot.try_lock().is_none(), "held through installation");
    drop(guards);
    client.signal_shutdown_sync();
}

/// An explicit group refresh pays the recovery a cache-preferred send skips:
/// both slots hold different old keys and the current roster is signed by the
/// rotated primary, so keeping the previous devices would silently go stale
/// until a retry receipt that may never arrive.
#[tokio::test]
async fn explicit_group_refresh_recovers_a_disagreeing_contact() {
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};
    let (client, transport) = create_iq_test_client().await;
    let pn = Jid::pn("12025550196");
    let lid = Jid::lid("100000000000196");
    client
        .lid_pn_cache
        .add(&LidPnEntry::new(
            lid.user.as_str(),
            pn.user.as_str(),
            LearningSource::Usync,
        ))
        .await;
    client
        .signal_cache
        .put_identity(&pn.to_protocol_address(), &[41; 32])
        .await;
    client
        .signal_cache
        .put_identity(&lid.to_protocol_address(), &[42; 32])
        .await;
    client
        .update_device_list(DeviceListRecord {
            user: pn.user.as_str().into(),
            devices: [DeviceInfo::new(0, None), DeviceInfo::new(7, Some(1))].into(),
            raw_id: Some(1),
            timestamp: 1,
            phash: None,
        })
        .await
        .unwrap();
    let account = KeyPair::generate(&mut rand::make_rng::<rand::rngs::StdRng>());
    let wire = adv_wire_response(&pn, signed_list(&account, true));
    let primary = primary_response(&pn, &account, true);
    let caller = {
        let client = client.clone();
        let users = vec![pn.clone()];
        tokio::spawn(async move { client.refresh_group_user_devices(users).await })
    };
    // Group query, the recovery's two device-list queries, its primary
    // identity query, then the group query again over the recovered key.
    for index in 0..5 {
        let iq = decode_sent_iq(&transport, index).await;
        let id = iq.get().attrs().optional_string("id").unwrap().into_owned();
        answer_iq(&client, &id, if index == 3 { &primary } else { &wire }).await;
    }
    let devices = tokio::time::timeout(Duration::from_secs(5), caller)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(devices.contains(&pn.with_device(2)), "{devices:?}");
    assert!(!devices.contains(&pn.with_device(7)), "{devices:?}");
    let recovered = Some(IdentityKeyBytes::from_bytes(
        *account.public_key.public_key_bytes(),
    ));
    assert_eq!(
        client.cached_adv_account_identity(&pn).await.unwrap(),
        recovered
    );
    assert_eq!(
        client.cached_adv_account_identity(&lid).await.unwrap(),
        recovered
    );
    client.signal_shutdown_sync();
}

/// A stale forward mapping left by a number change must not make a PN
/// companion install wait on the other account's LID lock: the pair does not
/// resolve both ways, so the anchor falls back to the PN slot alone.
#[tokio::test]
async fn companion_anchor_lock_skips_a_stale_forward_mapping() {
    use crate::lid_pn_cache::{LearningSource, LidPnEntry};
    let (client, _transport) = create_iq_test_client().await;
    let (old_pn, lid) = (Jid::pn("12025550199"), Jid::lid("100000000000199"));
    let cache = &client.lid_pn_cache;
    let guard = cache.lock_mutation().await;
    cache
        .add_guarded(
            &LidPnEntry::new(
                lid.user.as_str(),
                old_pn.user.as_str(),
                LearningSource::Usync,
            ),
            &guard,
        )
        .await;
    // A live number change retires the old phone. Only a reverse-only read
    // leaves the conflicting forward row this test exercises.
    cache
        .restore_reverse_guarded(
            &LidPnEntry::new(lid.user.as_str(), "12025550200", LearningSource::Usync),
            &guard,
        )
        .await;
    drop(guard);
    assert_eq!(
        client.device_list_identity_alias(&old_pn).await,
        Some(lid.clone()),
        "the forward mapping is stale, not gone"
    );
    let lid_slot = client
        .session_lock_for(lid.to_protocol_address().as_str())
        .await;
    let _publishing = lid_slot.lock_arc().await;
    let guards = tokio::time::timeout(
        Duration::from_secs(5),
        client.lock_companion_anchor(&old_pn.with_device(7)),
    )
    .await
    .expect("the unrelated LID lock must not block the install");
    assert_eq!(guards.0.len(), 1, "only the PN primary is held");
    drop(guards);
    assert_eq!(
        client.lid_pn_cache.reciprocal_lid(&old_pn.user).await,
        None,
        "group planning must not upgrade a stale forward row to another LID"
    );
    client.signal_shutdown_sync();
}
