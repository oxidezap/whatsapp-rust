use super::*;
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
        .add_lid_pn_mapping(
            &lid.user,
            &phone.user,
            crate::lid_pn_cache::LearningSource::Usync,
        )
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
        .re_subscribe_when_active(&phone, &lid.user, false)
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
    // A different namespace with the same digits must not use this mapping.
    client
        .add_lid_pn_mapping(
            "100000000000272",
            "12025550172",
            crate::lid_pn_cache::LearningSource::Usync,
        )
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
