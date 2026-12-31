use super::*;
use crate::lid_pn_cache::LearningSource;
use crate::test_utils::{answer_iq, create_iq_test_client, decode_sent_iq};
use std::sync::atomic::Ordering;
fn lid_answer(request_id: &str, peer: &Jid, lid: Option<&str>) -> Node {
    let answer = match lid {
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
                    .children([answer])
                    .build()])
                .build()])
            .build()])
        .build()
}
fn assert_presence(node: &wacore_binary::NodeRef<'_>, kind: &str, to: &Jid) {
    assert_eq!(node.tag, "presence");
    assert_eq!(node.attrs().optional_string("type").as_deref(), Some(kind));
    assert_eq!(node.attrs().optional_jid("to"), Some(to.clone()));
}

#[tokio::test]
async fn known_mapping_addresses_every_presence_subscription_to_lid() {
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550170");
    let lid = Jid::lid("100000000000270");
    client
        .add_lid_pn_mapping(&lid.user, &phone.user, LearningSource::Usync)
        .await
        .unwrap();
    let token = wacore::types::byte_roles::TcToken::from_vec(b"synthetic-token".to_vec());
    client
        .persistence_manager
        .backend()
        .store_received_tc_token(&lid.user, &token, client.runtime.wall_time_secs())
        .await
        .unwrap();
    client.presence().subscribe(phone.clone()).await.unwrap();
    client
        .resubscribe_presence_subscriptions(client.connection_generation.load(Ordering::SeqCst))
        .await;
    client
        .presence()
        .re_subscribe_when_active(&phone, &lid)
        .await
        .unwrap();
    client.presence().unsubscribe(&phone).await.unwrap();
    for (index, kind) in ["subscribe", "subscribe", "subscribe", "unsubscribe"]
        .into_iter()
        .enumerate()
    {
        let sent = decode_sent_iq(&transport, index).await;
        assert_presence(sent.get(), kind, &lid);
        if kind == "subscribe" {
            assert_eq!(
                sent.get()
                    .get_optional_child("tctoken")
                    .and_then(|child| child.content_bytes()),
                Some(AsRef::<[u8]>::as_ref(&token))
            );
        }
    }
    assert_eq!(transport.sent_count(), 4);
    assert!(!client.is_presence_subscription_tracked(&phone));
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn missing_mapping_is_fetched_before_subscribing() {
    for found in [true, false] {
        let (client, transport) = create_iq_test_client().await;
        let phone = Jid::pn("12025550171");
        let lid = Jid::lid("100000000000271");
        let task = {
            let client = client.clone();
            let phone = phone.clone();
            tokio::spawn(async move { client.presence().subscribe(phone).await })
        };
        let query = decode_sent_iq(&transport, 0).await;
        assert_eq!(query.get().tag, "iq");
        assert_eq!(
            query.get().attrs().optional_string("xmlns").as_deref(),
            Some("usync")
        );
        let id = query
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        let answer = lid_answer(&id, &phone, found.then_some(lid.user.as_str()));
        answer_iq(&client, &id, &answer).await;
        task.await.unwrap().unwrap();
        let expected = if found { &lid } else { &phone };
        let sent = decode_sent_iq(&transport, 1).await;
        assert_presence(sent.get(), "subscribe", expected);
        assert!(client.is_presence_subscription_tracked(&phone));
        client.presence().unsubscribe(&phone).await.unwrap();
        let sent = decode_sent_iq(&transport, 2).await;
        assert_presence(sent.get(), "unsubscribe", expected);
        assert!(!client.is_presence_subscription_tracked(&phone));
        client.signal_shutdown_sync();
    }
}

#[tokio::test]
async fn lid_and_group_presence_subscriptions_are_not_rewritten() {
    let (client, transport) = create_iq_test_client().await;
    client
        .add_lid_pn_mapping("100000000000272", "12025550172", LearningSource::Usync)
        .await
        .unwrap();
    let targets = [Jid::lid("12025550172"), Jid::group("12025550172")];
    for (index, target) in targets.iter().enumerate() {
        client.presence().subscribe(target.clone()).await.unwrap();
        let sent = decode_sent_iq(&transport, index * 2).await;
        assert_presence(sent.get(), "subscribe", target);
        client.presence().unsubscribe(target).await.unwrap();
        let sent = decode_sent_iq(&transport, index * 2 + 1).await;
        assert_presence(sent.get(), "unsubscribe", target);
    }
    assert_eq!(transport.sent_count(), 4);
    client.signal_shutdown_sync();
}
async fn store_token(client: &Client, key: &str, bytes: &[u8]) {
    client
        .persistence_manager
        .backend()
        .store_received_tc_token(
            key,
            &wacore::types::byte_roles::TcToken::from_vec(bytes.to_vec()),
            client.runtime.wall_time_secs(),
        )
        .await
        .unwrap();
}
async fn put_mapping_backend_only(client: &Client, phone: &Jid, lid: &Jid) {
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&wacore::store::traits::LidPnMappingEntry {
            lid: lid.user.to_string(),
            phone_number: phone.user.to_string(),
            created_at: 1,
            updated_at: 1,
            learning_source: LearningSource::Usync.as_str().into(),
        })
        .await
        .unwrap();
}
fn sent_token(node: &wacore_binary::NodeRef<'_>) -> Option<Vec<u8>> {
    node.get_optional_child("tctoken")
        .and_then(|child| child.content_bytes())
        .map(<[u8]>::to_vec)
}
/// PN/LID aliases share one subscription across repeated cycles.
#[tokio::test]
async fn pn_and_lid_aliases_share_one_subscription() {
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550180");
    let lid = Jid::lid("100000000000280");
    client
        .add_lid_pn_mapping(&lid.user, &phone.user, LearningSource::Usync)
        .await
        .unwrap();
    client.presence().subscribe(phone.clone()).await.unwrap();
    client.presence().subscribe(lid.clone()).await.unwrap();
    client.presence().unsubscribe(&phone).await.unwrap();
    assert_eq!(
        transport.sent_count(),
        2,
        "unsubscribing one alias must not cancel the shared subscription"
    );
    assert!(!client.is_presence_subscription_tracked(&phone));
    assert!(client.is_presence_subscription_tracked(&lid));
    client
        .resubscribe_presence_subscriptions(client.connection_generation.load(Ordering::SeqCst))
        .await;
    assert_eq!(transport.sent_count(), 3);
    let sent = decode_sent_iq(&transport, 2).await;
    assert_presence(sent.get(), "subscribe", &lid);
    client.presence().unsubscribe(&lid).await.unwrap();
    let sent = decode_sent_iq(&transport, 3).await;
    assert_presence(sent.get(), "unsubscribe", &lid);
    client.presence().subscribe(phone.clone()).await.unwrap();
    client.presence().unsubscribe(&phone).await.unwrap();
    let sent = decode_sent_iq(&transport, 4).await;
    assert_presence(sent.get(), "subscribe", &lid);
    let sent = decode_sent_iq(&transport, 5).await;
    assert_presence(sent.get(), "unsubscribe", &lid);
    assert_eq!(transport.sent_count(), 6);
    client.signal_shutdown_sync();
}
/// Unsubscribe cancels the subscribed addressee despite mapping changes.
#[tokio::test]
async fn unsubscribe_cancels_the_subscribed_addressee_after_mapping_changes() {
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550181");
    let lid = Jid::lid("100000000000281");
    let remapped = Jid::lid("100000000000282");
    let task = {
        let client = client.clone();
        let phone = phone.clone();
        tokio::spawn(async move { client.presence().subscribe(phone).await })
    };
    let query = decode_sent_iq(&transport, 0).await;
    let id = query
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    answer_iq(&client, &id, &lid_answer(&id, &phone, None)).await;
    task.await.unwrap().unwrap();
    let sent = decode_sent_iq(&transport, 1).await;
    assert_presence(sent.get(), "subscribe", &phone);
    client
        .add_lid_pn_mapping(&lid.user, &phone.user, LearningSource::Usync)
        .await
        .unwrap();
    client.presence().unsubscribe(&phone).await.unwrap();
    let sent = decode_sent_iq(&transport, 2).await;
    assert_presence(sent.get(), "unsubscribe", &phone);
    client.presence().subscribe(phone.clone()).await.unwrap();
    let sent = decode_sent_iq(&transport, 3).await;
    assert_presence(sent.get(), "subscribe", &lid);
    client
        .add_lid_pn_mapping(&remapped.user, &phone.user, LearningSource::Usync)
        .await
        .unwrap();
    client.presence().unsubscribe(&phone).await.unwrap();
    let sent = decode_sent_iq(&transport, 4).await;
    assert_presence(sent.get(), "unsubscribe", &lid);
    client.presence().subscribe(phone.clone()).await.unwrap();
    let sent = decode_sent_iq(&transport, 5).await;
    assert_presence(sent.get(), "subscribe", &remapped);
    client.presence().unsubscribe(&phone).await.unwrap();
    let sent = decode_sent_iq(&transport, 6).await;
    assert_presence(sent.get(), "unsubscribe", &remapped);
    client.signal_shutdown_sync();
}
/// Hosted callers resolve like PN; groups never carry a contact token.
#[tokio::test]
async fn hosted_callers_resolve_and_group_carries_no_token() {
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550183");
    let hosted = Jid::new(phone.user.as_str(), wacore_binary::Server::Hosted);
    let lid = Jid::lid("100000000000283");
    let hosted_lid = Jid::new(lid.user.as_str(), wacore_binary::Server::HostedLid);
    client
        .add_lid_pn_mapping(&lid.user, &phone.user, LearningSource::Usync)
        .await
        .unwrap();
    store_token(&client, &lid.user, b"synthetic-lid-token").await;
    store_token(&client, &phone.user, b"synthetic-pn-token").await;
    client.presence().subscribe(hosted.clone()).await.unwrap();
    let sent = decode_sent_iq(&transport, 0).await;
    assert_presence(sent.get(), "subscribe", &lid);
    assert_eq!(
        sent_token(sent.get()).as_deref(),
        Some(&b"synthetic-lid-token"[..])
    );
    client.presence().unsubscribe(&hosted).await.unwrap();
    let sent = decode_sent_iq(&transport, 1).await;
    assert_presence(sent.get(), "unsubscribe", &lid);
    client
        .presence()
        .subscribe(hosted_lid.clone())
        .await
        .unwrap();
    let sent = decode_sent_iq(&transport, 2).await;
    assert_presence(sent.get(), "subscribe", &lid);
    client.presence().unsubscribe(&hosted_lid).await.unwrap();
    let sent = decode_sent_iq(&transport, 3).await;
    assert_presence(sent.get(), "unsubscribe", &lid);
    let group = Jid::group(phone.user.as_str());
    client.presence().subscribe(group.clone()).await.unwrap();
    let sent = decode_sent_iq(&transport, 4).await;
    assert_presence(sent.get(), "subscribe", &group);
    assert_eq!(sent_token(sent.get()), None);
    client.presence().unsubscribe(&group).await.unwrap();
    let sent = decode_sent_iq(&transport, 5).await;
    assert_presence(sent.get(), "unsubscribe", &group);
    client.signal_shutdown_sync();
}
/// Token follows the resolved addressee: storage, legacy row, no cross-LID.
#[tokio::test]
async fn token_key_follows_the_resolved_addressee() {
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550184");
    let lid = Jid::lid("100000000000284");
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&wacore::store::traits::LidPnMappingEntry {
            lid: lid.user.to_string(),
            phone_number: phone.user.to_string(),
            created_at: 1,
            updated_at: 1,
            learning_source: LearningSource::Usync.as_str().into(),
        })
        .await
        .unwrap();
    store_token(&client, &lid.user, b"synthetic-stored-lid-token").await;
    client.track_presence_subscription(phone.clone(), phone.clone());
    client
        .resubscribe_presence_subscriptions(client.connection_generation.load(Ordering::SeqCst))
        .await;
    let sent = decode_sent_iq(&transport, 0).await;
    assert_presence(sent.get(), "subscribe", &lid);
    assert_eq!(
        sent_token(sent.get()).as_deref(),
        Some(&b"synthetic-stored-lid-token"[..])
    );
    client.presence().unsubscribe(&phone).await.unwrap();
    client.signal_shutdown_sync();
    let (client, transport) = create_iq_test_client().await;
    let legacy_phone = Jid::pn("12025550185");
    let legacy_lid = Jid::lid("100000000000285");
    let other_lid = Jid::lid("100000000000286");
    put_mapping_backend_only(&client, &legacy_phone, &legacy_lid).await;
    store_token(&client, &legacy_phone.user, b"synthetic-legacy-pn-token").await;
    client
        .presence()
        .subscribe(legacy_phone.clone())
        .await
        .unwrap();
    let sent = decode_sent_iq(&transport, 0).await;
    assert_presence(sent.get(), "subscribe", &legacy_lid);
    assert_eq!(
        sent_token(sent.get()).as_deref(),
        Some(&b"synthetic-legacy-pn-token"[..])
    );
    client.presence().unsubscribe(&legacy_phone).await.unwrap();
    client
        .presence()
        .subscribe(legacy_phone.clone())
        .await
        .unwrap();
    let sent = decode_sent_iq(&transport, 2).await;
    assert_presence(sent.get(), "subscribe", &legacy_lid);
    assert_eq!(
        sent_token(sent.get()).as_deref(),
        Some(&b"synthetic-legacy-pn-token"[..])
    );
    client.presence().unsubscribe(&legacy_phone).await.unwrap();
    let bare_phone = Jid::pn("12025550186");
    let bare_lid = Jid::lid("100000000000287");
    client
        .add_lid_pn_mapping(&bare_lid.user, &bare_phone.user, LearningSource::Usync)
        .await
        .unwrap();
    store_token(&client, &bare_phone.user, b"synthetic-collision-token").await;
    store_token(&client, &other_lid.user, b"synthetic-other-lid-token").await;
    client
        .presence()
        .subscribe(bare_phone.clone())
        .await
        .unwrap();
    let sent = decode_sent_iq(&transport, 4).await;
    assert_presence(sent.get(), "subscribe", &bare_lid);
    assert_eq!(sent_token(sent.get()), None);
    client.presence().unsubscribe(&bare_phone).await.unwrap();
    client.signal_shutdown_sync();
    // Confirmed owner after forward eviction: address it, no USync.
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550187");
    let stale = Jid::lid("100000000000288");
    let current = Jid::lid("100000000000289");
    put_mapping_backend_only(&client, &phone, &stale).await;
    client
        .lid_pn_cache
        .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
            current.user.as_str(),
            phone.user.as_str(),
            2,
            LearningSource::Usync,
        ))
        .await;
    client
        .lid_pn_cache
        .evict_forward_for_tests(&phone.user)
        .await;
    store_token(&client, &current.user, b"synthetic-confirmed-token").await;
    client.presence().subscribe(phone.clone()).await.unwrap();
    assert_eq!(transport.sent_count(), 1);
    let sent = decode_sent_iq(&transport, 0).await;
    assert_presence(sent.get(), "subscribe", &current);
    assert_eq!(
        sent_token(sent.get()).as_deref(),
        Some(&b"synthetic-confirmed-token"[..])
    );
    client.presence().unsubscribe(&phone).await.unwrap();
    let sent = decode_sent_iq(&transport, 1).await;
    assert_presence(sent.get(), "unsubscribe", &current);
    client.signal_shutdown_sync();
    // Stored same-digit LID of another contact: no fallback token.
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550188");
    let lid = Jid::lid("100000000000291");
    let digit_lid = Jid::lid(phone.user.as_str());
    let other = Jid::pn("12025550189");
    put_mapping_backend_only(&client, &phone, &lid).await;
    put_mapping_backend_only(&client, &other, &digit_lid).await;
    store_token(&client, &phone.user, b"synthetic-digit-collision-token").await;
    client.presence().subscribe(phone.clone()).await.unwrap();
    let sent = decode_sent_iq(&transport, 0).await;
    assert_presence(sent.get(), "subscribe", &lid);
    assert_eq!(sent_token(sent.get()), None);
    client.signal_shutdown_sync();
}
/// Concurrent alias unsubscribes elect exactly one sender.
#[tokio::test]
async fn concurrent_alias_unsubscribes_cancel_exactly_once() {
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550190");
    let lid = Jid::lid("100000000000290");
    client
        .add_lid_pn_mapping(&lid.user, &phone.user, LearningSource::Usync)
        .await
        .unwrap();
    client.presence().subscribe(phone.clone()).await.unwrap();
    client.presence().subscribe(lid.clone()).await.unwrap();
    let presence = client.presence();
    let (by_phone, by_lid) =
        tokio::join!(presence.unsubscribe(&phone), presence.unsubscribe(&lid),);
    by_phone.unwrap();
    by_lid.unwrap();
    assert_eq!(transport.sent_count(), 3);
    let sent = decode_sent_iq(&transport, 2).await;
    assert_presence(sent.get(), "unsubscribe", &lid);
    assert!(!client.is_presence_subscription_tracked(&phone));
    assert!(!client.is_presence_subscription_tracked(&lid));
    client.signal_shutdown_sync();
}
/// Reconnect follows the mapping, not a recorded former-owner LID.
#[tokio::test]
async fn reconnect_does_not_follow_a_recorded_lid_without_mapping() {
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550191");
    let lid = Jid::lid("100000000000291");
    store_token(&client, &lid.user, b"synthetic-former-owner-token").await;
    client.track_presence_subscription(phone.clone(), lid.clone());
    client
        .resubscribe_presence_subscriptions(client.connection_generation.load(Ordering::SeqCst))
        .await;
    let sent = decode_sent_iq(&transport, 0).await;
    assert_presence(sent.get(), "subscribe", &phone);
    assert_eq!(sent_token(sent.get()), None);
    client.presence().unsubscribe(&phone).await.unwrap();
    assert_eq!(transport.sent_count(), 3);
    let mut cancelled = Vec::new();
    for index in 1..3 {
        let sent = decode_sent_iq(&transport, index).await;
        assert_eq!(
            sent.get().attrs().optional_string("type").as_deref(),
            Some("unsubscribe")
        );
        cancelled.push(sent.get().attrs().optional_jid("to").unwrap());
    }
    cancelled.sort_by(|a, b| a.user.cmp(&b.user));
    assert_eq!(cancelled, vec![lid, phone]);
    client.signal_shutdown_sync();
}
/// Alias grouping spans resubscribe windows, with the legacy token.
#[tokio::test]
async fn reconnect_groups_aliases_across_windows() {
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550192");
    let lid = Jid::lid("100000000000292");
    put_mapping_backend_only(&client, &phone, &lid).await;
    store_token(&client, &phone.user, b"synthetic-window-pn-token").await;
    client.track_presence_subscription(phone.clone(), lid.clone());
    client.track_presence_subscription(lid.clone(), lid.clone());
    for i in 0..RESUBSCRIBE_WINDOW {
        let filler = Jid::lid(format!("1000000000003{i:02}"));
        client.track_presence_subscription(filler.clone(), filler);
    }
    client
        .resubscribe_presence_subscriptions(client.connection_generation.load(Ordering::SeqCst))
        .await;
    assert_eq!(transport.sent_count(), RESUBSCRIBE_WINDOW + 1);
    let mut alias_stanzas = 0;
    for index in 0..transport.sent_count() {
        let sent = decode_sent_iq(&transport, index).await;
        if sent.get().attrs().optional_jid("to") == Some(lid.clone()) {
            alias_stanzas += 1;
            assert_eq!(
                sent_token(sent.get()).as_deref(),
                Some(&b"synthetic-window-pn-token"[..])
            );
        }
    }
    assert_eq!(alias_stanzas, 1);
    client.signal_shutdown_sync();
}
/// Learning must not move a known digit-LID token row.
#[tokio::test]
async fn mapping_learn_does_not_move_a_known_lid_token_row() {
    let (client, _transport) = create_iq_test_client().await;
    let digit_lid_phone = Jid::pn("12025550191");
    let digit_lid = Jid::lid("12025550190");
    client
        .add_lid_pn_mapping(
            &digit_lid.user,
            &digit_lid_phone.user,
            LearningSource::Usync,
        )
        .await
        .unwrap();
    store_token(&client, &digit_lid.user, b"synthetic-digit-lid-token").await;
    let phone = Jid::pn("12025550190");
    let lid = Jid::lid("100000000000290");
    client
        .add_lid_pn_mapping(&lid.user, &phone.user, LearningSource::Other)
        .await
        .unwrap();
    let backend = client.persistence_manager.backend();
    let row = backend.get_tc_token(&digit_lid.user).await.unwrap();
    assert!(row.is_some());
    assert!(backend.get_tc_token(&lid.user).await.unwrap().is_none());
    // A later remap of the phone must not delete the digit-LID row either.
    let remapped = Jid::lid("100000000000294");
    client
        .add_lid_pn_mapping(&remapped.user, &phone.user, LearningSource::Usync)
        .await
        .unwrap();
    let row = backend.get_tc_token(&digit_lid.user).await.unwrap();
    assert!(row.is_some());
    client.signal_shutdown_sync();
    // Storage-only digit-LID: token repair must not move its row either.
    let (client, _transport) = create_iq_test_client().await;
    put_mapping_backend_only(&client, &digit_lid_phone, &digit_lid).await;
    store_token(&client, &digit_lid.user, b"synthetic-stored-digit-token").await;
    client
        .add_lid_pn_mapping(&lid.user, &phone.user, LearningSource::Usync)
        .await
        .unwrap();
    let backend = client.persistence_manager.backend();
    let row = backend.get_tc_token(&digit_lid.user).await.unwrap();
    assert!(row.is_some());
    assert!(backend.get_tc_token(&lid.user).await.unwrap().is_none());
    client.signal_shutdown_sync();
}

/// Resubscribe after remap keeps ownership; unsubscribe cancels both.
#[tokio::test]
async fn resubscribe_after_remap_cancels_both_addressees() {
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550192");
    let lid_a = Jid::lid("100000000000292");
    let lid_b = Jid::lid("100000000000293");
    client
        .add_lid_pn_mapping(&lid_a.user, &phone.user, LearningSource::Usync)
        .await
        .unwrap();
    client.presence().subscribe(phone.clone()).await.unwrap();
    client
        .add_lid_pn_mapping(&lid_b.user, &phone.user, LearningSource::Usync)
        .await
        .unwrap();
    client.presence().subscribe(phone.clone()).await.unwrap();
    client.presence().unsubscribe(&phone).await.unwrap();
    assert_eq!(transport.sent_count(), 4);
    let mut cancelled = Vec::new();
    for index in 2..4 {
        let sent = decode_sent_iq(&transport, index).await;
        assert_eq!(
            sent.get().attrs().optional_string("type").as_deref(),
            Some("unsubscribe")
        );
        cancelled.push(sent.get().attrs().optional_jid("to").unwrap());
    }
    cancelled.sort_by(|a, b| a.user.cmp(&b.user));
    assert_eq!(cancelled, vec![lid_a, lid_b]);
    client.signal_shutdown_sync();
}

/// A retired-LID retry must not switch the subscription back.
#[tokio::test]
async fn retry_to_a_retired_lid_is_skipped_after_remap() {
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550193");
    let lid_a = Jid::lid("100000000000293");
    let lid_b = Jid::lid("100000000000294");
    client
        .add_lid_pn_mapping(&lid_b.user, &phone.user, LearningSource::Usync)
        .await
        .unwrap();
    store_token(&client, &lid_a.user, b"synthetic-retired-token").await;
    client.track_presence_subscription(phone.clone(), lid_b.clone());
    client
        .presence()
        .re_subscribe_when_active(&phone, &lid_a)
        .await
        .unwrap();
    assert_eq!(transport.sent_count(), 0);
    assert_eq!(
        client.presence_subscription_targets(&phone),
        Some([lid_b].into_iter().collect())
    );
    client.signal_shutdown_sync();
}

/// Alias refresh records the addressee on every active alias.
#[tokio::test]
async fn retry_records_the_addressee_on_every_alias() {
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550194");
    let lid = Jid::lid("100000000000295");
    client
        .add_lid_pn_mapping(&lid.user, &phone.user, LearningSource::Usync)
        .await
        .unwrap();
    store_token(&client, &lid.user, b"synthetic-alias-token").await;
    client.track_presence_subscription(phone.clone(), phone.clone());
    client.track_presence_subscription(lid.clone(), lid.clone());
    client
        .presence()
        .re_subscribe_when_active(&lid, &lid)
        .await
        .unwrap();
    assert_eq!(transport.sent_count(), 1);
    let sent = decode_sent_iq(&transport, 0).await;
    assert_presence(sent.get(), "subscribe", &lid);
    assert_eq!(
        client.presence_subscription_targets(&phone),
        Some([phone.clone(), lid.clone()].into_iter().collect())
    );
    client.presence().unsubscribe(&lid).await.unwrap();
    assert_eq!(transport.sent_count(), 1);
    client.presence().unsubscribe(&phone).await.unwrap();
    assert_eq!(transport.sent_count(), 3);
    client.signal_shutdown_sync();
}

/// Walk recheck: older-generation superset ok, same-generation not.
#[tokio::test]
async fn walk_recheck_accepts_older_generation_superset() {
    let (client, _transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550195");
    let lid_a = Jid::lid("100000000000296");
    let lid_b = Jid::lid("100000000000297");
    let generation = client.connection_generation.load(Ordering::SeqCst);
    client.track_presence_subscription_at(phone.clone(), lid_a.clone(), generation);
    client.track_presence_subscription_at(phone.clone(), lid_b.clone(), generation);
    let snapshot: std::collections::HashSet<Jid> = [lid_a].into_iter().collect();
    assert!(client.presence_subscription_unchanged(
        &phone,
        &snapshot,
        generation,
        &lid_b,
        generation + 1,
    ));
    assert!(
        !client.presence_subscription_unchanged(&phone, &snapshot, generation, &lid_b, generation,)
    );
    client.signal_shutdown_sync();
}

/// Delayed retired-LID refresh must not record on the phone alias.
#[tokio::test]
async fn retry_alias_recording_follows_the_current_mapping() {
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550196");
    let lid_a = Jid::lid("100000000000298");
    let lid_b = Jid::lid("100000000000299");
    for lid in [&lid_a, &lid_b] {
        client
            .add_lid_pn_mapping(&lid.user, &phone.user, LearningSource::Usync)
            .await
            .unwrap();
    }
    store_token(&client, &lid_a.user, b"synthetic-retired-alias-token").await;
    client.track_presence_subscription(phone.clone(), lid_b.clone());
    client.track_presence_subscription(lid_a.clone(), lid_a.clone());
    client
        .presence()
        .re_subscribe_when_active(&lid_a, &lid_a)
        .await
        .unwrap();
    assert_eq!(
        client.presence_subscription_targets(&phone),
        Some([lid_b].into_iter().collect())
    );
    client.presence().unsubscribe(&lid_a).await.unwrap();
    let sent = decode_sent_iq(&transport, transport.sent_count() - 1).await;
    assert_presence(sent.get(), "unsubscribe", &lid_a);
    client.signal_shutdown_sync();
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550197");
    let lid = Jid::lid("100000000000300");
    put_mapping_backend_only(&client, &phone, &lid).await;
    store_token(&client, &lid.user, b"synthetic-storage-alias-token").await;
    client.track_presence_subscription(phone.clone(), phone.clone());
    client.track_presence_subscription(lid.clone(), lid.clone());
    client
        .presence()
        .re_subscribe_when_active(&lid, &lid)
        .await
        .unwrap();
    assert_eq!(
        client.presence_subscription_targets(&phone),
        Some([phone.clone(), lid.clone()].into_iter().collect())
    );
    client.presence().unsubscribe(&lid).await.unwrap();
    assert_eq!(transport.sent_count(), 1);
    client.signal_shutdown_sync();
}

/// Hydration marks legacy token only; DM-visible pending, repair clears.
#[tokio::test]
async fn storage_hydration_marks_legacy_token_not_discovery_migration() {
    let (client, _transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550198");
    let lid = Jid::lid("100000000000301");
    put_mapping_backend_only(&client, &phone, &lid).await;
    store_token(&client, &phone.user, b"synthetic-hydrated-legacy-token").await;
    let entry = client.get_lid_pn_entry(&phone).await.unwrap().unwrap();
    assert_eq!(&*entry.lid, lid.user.as_str());
    assert!(
        client
            .lid_pn_cache
            .has_pending_legacy_token(&phone.user, &lid.user)
            .await
    );
    assert!(
        !client
            .lid_pn_cache
            .has_pending_discovery_migration(&phone.user, &lid.user)
            .await
    );
    // DM resume reads this pending flag: legacy row visible there.
    let (_, _, pending) = client
        .lid_pn_cache
        .get_current_lid_and_persisted(&phone.user)
        .await
        .unwrap();
    assert!(pending);
    // Relearn repairs pair: token moves, legacy marker clears.
    client
        .add_lid_pn_mapping(&lid.user, &phone.user, LearningSource::Usync)
        .await
        .unwrap();
    let backend = client.persistence_manager.backend();
    assert!(backend.get_tc_token(&lid.user).await.unwrap().is_some());
    assert!(backend.get_tc_token(&phone.user).await.unwrap().is_none());
    assert!(
        !client
            .lid_pn_cache
            .has_pending_legacy_token(&phone.user, &lid.user)
            .await
    );
    let (_, _, pending) = client
        .lid_pn_cache
        .get_current_lid_and_persisted(&phone.user)
        .await
        .unwrap();
    assert!(!pending);
    client.signal_shutdown_sync();
    // Remap inherits no migration; ambiguous PN token row dropped.
    let (client, transport) = create_iq_test_client().await;
    let phone = Jid::pn("12025550199");
    let lid_a = Jid::lid("100000000000302");
    let lid_b = Jid::lid("100000000000303");
    put_mapping_backend_only(&client, &phone, &lid_a).await;
    store_token(&client, &phone.user, b"synthetic-remap-legacy-token").await;
    client.get_lid_pn_entry(&phone).await.unwrap().unwrap();
    client
        .add_lid_pn_mapping(&lid_b.user, &phone.user, LearningSource::Usync)
        .await
        .unwrap();
    let backend = client.persistence_manager.backend();
    assert!(backend.get_tc_token(&phone.user).await.unwrap().is_none());
    assert!(backend.get_tc_token(&lid_b.user).await.unwrap().is_none());
    assert!(
        !client
            .lid_pn_cache
            .has_pending_discovery_migration(&phone.user, &lid_b.user)
            .await
    );
    client
        .lid_pn_cache
        .evict_forward_for_tests(&phone.user)
        .await;
    client.presence().subscribe(phone.clone()).await.unwrap();
    let sent = decode_sent_iq(&transport, 0).await;
    assert_presence(sent.get(), "subscribe", &lid_b);
    assert_eq!(sent_token(sent.get()), None);
    client.signal_shutdown_sync();
}
