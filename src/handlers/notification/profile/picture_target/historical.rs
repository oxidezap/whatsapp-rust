use super::*;
use crate::lid_pn_cache::LearningSource;

#[tokio::test]
async fn a_rejected_historical_owner_excludes_a_different_unconfirmed_phone_hint() {
    let client = crate::test_utils::create_test_client().await;
    crate::test_utils::wait_for_lid_pn_startup(&client).await;
    let phone = "12025550101";
    let hinted = "100000000000102";
    client
        .persistence_manager
        .backend()
        .put_lid_mapping(&wacore::store::traits::LidPnMappingEntry {
            lid: "100000000000101".into(),
            phone_number: phone.into(),
            created_at: -1,
            updated_at: -1,
            learning_source: LearningSource::MigrationSyncOld.as_str().into(),
        })
        .await
        .unwrap();
    let hash = contact_notification_hash(phone);
    for source in [LearningSource::PeerLidMessage, LearningSource::Usync] {
        client
            .lid_pn_cache
            .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                hinted, phone, 3, source,
            ))
            .await;
        let ColdTarget::Stable(target) = read_stable_picture_target(&client, hash).await.unwrap()
        else {
            panic!("stable snapshot")
        };
        assert_eq!(
            target,
            (source == LearningSource::Usync).then(|| Jid::lid(hinted))
        );
    }
}

#[tokio::test]
async fn a_promoted_historical_alias_needs_live_confirmation_for_a_phone_picture() {
    use crate::lid_pn_cache::LidPnEntry;
    use crate::test_utils::{
        create_iq_test_client_with_runtime_and_config, wait_for_lid_pn_startup,
    };
    use wacore::store::InMemoryBackend;
    use wacore::store::traits::LidPnMappingEntry;

    let config = crate::cache_config::CacheConfig::default()
        .with_lid_pn_cache(crate::cache_config::CacheEntryConfig::new(None, 4));
    let (client, _) = create_iq_test_client_with_runtime_and_config(
        std::sync::Arc::new(InMemoryBackend::new()),
        std::sync::Arc::new(crate::runtime_impl::TokioRuntime),
        config,
    )
    .await;
    wait_for_lid_pn_startup(&client).await;
    let owner = "111111111111111";
    let alias = "111111111111112";
    let phone = "12025550111";
    let backend = client.persistence_manager.backend();
    for (lid, number, rank, source) in [
        (owner, phone, 0, LearningSource::MigrationSyncOld),
        (alias, phone, -1, LearningSource::MigrationSyncOld),
        (owner, "12025550112", 2, LearningSource::Usync),
    ] {
        backend
            .put_lid_mapping(&LidPnMappingEntry {
                lid: lid.into(),
                phone_number: number.into(),
                created_at: rank,
                updated_at: rank,
                learning_source: source.as_str().into(),
            })
            .await
            .unwrap();
    }
    assert_eq!(
        backend.get_pn_mapping(phone).await.unwrap().unwrap().lid,
        alias
    );
    let mut rejected = Vec::new();
    assert!(matches!(
        read_durable_picture_target(&client, contact_notification_hash(phone), &mut rejected)
            .await
            .unwrap(),
        DurableHashMatch::Missing
    ));
    assert_eq!(rejected, [phone]);
    assert!(
        matches!(read_durable_picture_target(&client, contact_notification_hash(alias), &mut Vec::new()).await.unwrap(), DurableHashMatch::Unique { lid, phone: None } if lid == alias)
    );

    client.get_lid_pn_entry_by_user(phone, false).await.unwrap();
    client
        .learn_lid_pn_mapping_fast(alias, phone, LearningSource::PeerLidMessage, true)
        .await;
    let hash = contact_notification_hash(phone);
    assert!(matches!(
        client.lid_pn_cache.picture_hash_match(hash).await,
        PictureHashMatch::Candidate(_)
    ));
    assert!(matches!(
        read_stable_picture_target(&client, hash).await.unwrap(),
        ColdTarget::Stable(None)
    ));

    client
        .lid_pn_cache
        .add(&LidPnEntry::with_timestamp(
            alias,
            phone,
            3,
            LearningSource::Usync,
        ))
        .await;
    assert!(
        matches!(read_durable_picture_target(&client, contact_notification_hash(phone), &mut Vec::new()).await.unwrap(), DurableHashMatch::Unique { lid, .. } if lid == alias)
    );
}
