use super::*;
use crate::client::Client;
use crate::handlers::notification::NotificationHandler;
use crate::test_utils::{TestEventCollector, create_test_client, wait_for_lid_pn_startup};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use wacore::crypto::contact_notification_hash;
use wacore::types::events::Event;
use wacore_binary::{Jid, builder::NodeBuilder};

async fn dispatch_picture(client: &Arc<Client>, hash: [u8; 3], id: &str) -> bool {
    let node = NodeBuilder::new("notification")
        .attr("type", "picture")
        .attr("from", "333333333333333@lid")
        .attr("id", id)
        .children([NodeBuilder::new("delete")
            .attr("hash", STANDARD.encode(hash))
            .build()])
        .build();
    NotificationHandler::handle_scoped(
        client,
        crate::test_utils::node_to_owned_ref(&node),
        &client.connection_shutdown_signal(),
        client.connection_generation.load(Ordering::Acquire),
    )
    .await
}

fn picture_targets(events: &TestEventCollector) -> Vec<Jid> {
    events
        .events()
        .iter()
        .filter_map(|event| match event.as_ref() {
            Event::PictureUpdate(update) => Some(update.jid.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn picture_hash_recovers_when_many_competing_aliases_retire() {
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let events = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(events.clone());
    let cache = &client.lid_pn_cache;
    let hash = [4, 5, 6];
    let key = pack_contact_hash(hash);
    let first: Arc<str> = "111111111111111".into();
    cache.remember_contact_hash(key, &first, None).await;
    let competing: Vec<(Arc<str>, Arc<str>)> = (0..6)
        .map(|i| {
            (
                format!("test-lid-{i}").into(),
                format!("test-pn-{i}").into(),
            )
        })
        .collect();
    for (lid, phone) in &competing {
        cache
            .remember_contact_hash(key, lid, Some((phone, None)))
            .await;
    }
    assert!(dispatch_picture(&client, hash, "PIC-COLLIDING").await);
    assert!(picture_targets(&events).is_empty());

    let mut entry = cache.contact_hash_to_lid.get(&key).await.unwrap();
    for (lid, phone) in &competing {
        entry.remove_phone(lid, phone);
    }
    cache.contact_hash_to_lid.insert(key, entry).await;
    assert!(dispatch_picture(&client, hash, "PIC-SURVIVING").await);
    assert_eq!(picture_targets(&events), [Jid::lid(first.as_ref())]);
}

#[tokio::test]
async fn picture_hash_after_historical_replay_and_cache_clear_uses_the_durable_owner() {
    let client = create_test_client().await;
    wait_for_lid_pn_startup(&client).await;
    let events = Arc::new(TestEventCollector::default());
    let _subscription = client.subscribe_handler(events.clone());
    let phone = "12025550111";
    let hash = contact_notification_hash(phone);
    let old_lid = "111111111111111";
    let owner = "111111111111112";
    let durable = |lid: &str, timestamp, source: LearningSource| LidPnMappingEntry {
        lid: lid.into(),
        phone_number: phone.into(),
        created_at: timestamp,
        updated_at: timestamp,
        learning_source: source.as_str().into(),
    };
    let old = durable(old_lid, 0, LearningSource::MigrationSyncOld);
    let current = durable(owner, 10, LearningSource::Usync);
    let backend = client.persistence_manager.backend();
    backend
        .put_lid_mappings(&[old.clone(), current.clone()])
        .await
        .unwrap();

    for (id, batch) in [("PIC-REPLAY-SINGLE", false), ("PIC-REPLAY-BATCH", true)] {
        client
            .lid_pn_cache
            .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                old_lid,
                phone,
                0,
                LearningSource::MigrationSyncOld,
            ))
            .await;
        if batch {
            backend
                .put_lid_mappings(&[current.clone(), old.clone()])
                .await
                .unwrap();
        } else {
            backend.put_lid_mapping(&old).await.unwrap();
        }
        client.lid_pn_cache.clear().await;
        assert!(dispatch_picture(&client, hash, id).await);
    }
    assert_eq!(picture_targets(&events), [Jid::lid(owner), Jid::lid(owner)]);
}
