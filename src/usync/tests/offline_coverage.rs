use super::*;

#[tokio::test]
async fn pending_device_sync_flush_retires_only_resolved_users_when_some_omitted() {
    let (client, transport) = pds_iq_client().await;
    let user_a = Jid::pn("12025550961");
    let user_b = Jid::pn("12025550962");
    for user in [&user_a, &user_b] {
        pds_seed_record(&client, user, &[0]).await;
        crate::test_utils::seed_adv_primary(&client, user).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;
    }
    assert_eq!(client.pending_device_sync.len(), 2);

    // The server resolves only A and omits B from the reply.
    let answer = pds_wire_response(std::slice::from_ref(&user_a));
    pds_flush_answering_node(&client, &transport, &answer).await;
    assert_eq!(
        client.pending_device_sync.len(),
        1,
        "omitted user stays queued"
    );
    assert_eq!(pds_record_devices(&client, &user_a).await, vec![0, 2]);
    assert_eq!(
        pds_record_devices(&client, &user_b).await,
        vec![0],
        "omitted user keeps its previous roster"
    );

    pds_flush_answering(&client, &transport, &user_b, true).await;
    assert_eq!(client.pending_device_sync.len(), 0);
    assert_eq!(pds_record_devices(&client, &user_b).await, vec![0, 2]);
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn pending_device_sync_flush_keeps_all_users_when_reply_omits_everyone() {
    use wacore_binary::builder::NodeBuilder;

    let (client, transport) = pds_iq_client().await;
    let user = Jid::pn("12025550971");
    pds_seed_record(&client, &user, &[0]).await;
    crate::test_utils::seed_adv_primary(&client, &user).await;
    client
        .schedule_unknown_device_sync(user.clone(), true)
        .await;

    let empty = NodeBuilder::new("iq")
        .attr("type", "result")
        .children([NodeBuilder::new("usync")
            .children([NodeBuilder::new("list").build()])
            .build()])
        .build();
    pds_flush_answering_node(&client, &transport, &empty).await;
    assert_eq!(
        client.pending_device_sync.len(),
        1,
        "an all-omitted reply retires nobody"
    );

    pds_flush_answering(&client, &transport, &user, true).await;
    assert_eq!(client.pending_device_sync.len(), 0);
    assert_eq!(pds_record_devices(&client, &user).await, vec![0, 2]);
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn pending_device_sync_flush_same_digits_other_namespace_stays_queued() {
    let (client, transport) = pds_iq_client().await;
    let pn_user = Jid::pn("12025550985");
    let lid_user = Jid::lid("12025550985");
    for user in [&pn_user, &lid_user] {
        pds_seed_record(&client, user, &[0]).await;
        client
            .schedule_unknown_device_sync(user.clone(), true)
            .await;
    }
    crate::test_utils::seed_adv_primary(&client, &pn_user).await;
    crate::test_utils::seed_adv_primary(&client, &lid_user).await;
    assert_eq!(client.pending_device_sync.len(), 2);

    // The reply resolves only the PN account. The unrelated LID
    // account with identical digits has no verified mapping to it
    // and must stay queued.
    let answer = pds_wire_response(std::slice::from_ref(&pn_user));
    pds_flush_answering_node(&client, &transport, &answer).await;
    assert_eq!(
        client.pending_device_sync.len(),
        1,
        "same digits in another namespace do not retire"
    );
    assert_eq!(pds_record_devices(&client, &pn_user).await, vec![0, 2]);

    pds_flush_answering(&client, &transport, &lid_user, true).await;
    assert_eq!(client.pending_device_sync.len(), 0);
    assert_eq!(pds_record_devices(&client, &lid_user).await, vec![0, 2]);
    client.signal_shutdown_sync();
}

#[tokio::test]
async fn chunk_resolved_users_matches_hosted_family_directly() {
    let (client, _transport) = pds_iq_client().await;
    let user = Jid::pn("12025550987");
    let hosted_only = vec![user.with_device_hosting(2, true)];
    let resolved = client
        .chunk_resolved_users(std::slice::from_ref(&user), &hosted_only)
        .await;
    assert!(
        resolved.contains(&user),
        "hosted-form device resolves its bare PN user by family"
    );
}

#[tokio::test]
async fn pending_device_sync_flush_retires_pn_user_resolved_via_lid_alias() {
    let (client, transport) = pds_iq_client().await;
    let pn_user = Jid::pn("12025550953");
    let lid_user = Jid::lid("100000000000953");
    pds_seed_record(&client, &pn_user, &[0]).await;
    crate::test_utils::seed_adv_primary(&client, &lid_user).await;
    client
        .add_lid_pn_mapping(
            &lid_user.user,
            &pn_user.user,
            crate::lid_pn_cache::LearningSource::Usync,
        )
        .await
        .unwrap();
    client
        .schedule_unknown_device_sync(pn_user.clone(), true)
        .await;

    // The reply carries only the LID list. The PN-queued user is
    // resolved through the learned mapping and retires.
    let answer = pds_wire_response(std::slice::from_ref(&lid_user));
    pds_flush_answering_node(&client, &transport, &answer).await;
    assert_eq!(
        client.pending_device_sync.len(),
        0,
        "alias-resolved user retires"
    );
    assert_eq!(pds_record_devices(&client, &lid_user).await, vec![0, 2]);
    client.signal_shutdown_sync();
}
