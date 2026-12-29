use super::*;

#[tokio::test]
async fn unmigrated_dm_requeries_the_number_behind_a_retired_alias() {
    let (client, transport, retired_phone) = pn_recipient_client(false).await;
    let lid = Jid::lid(PEER_LID);
    retire_peer_alias(&client, &retired_phone).await;
    assert!(!client.is_lid_migrated().await);
    let route = tokio::spawn({
        let client = client.clone();
        let retired_phone = retired_phone.clone();
        let lid = lid.clone();
        async move {
            let (snapshot, revision) = client
                .persistence_manager
                .get_device_snapshot_and_account_revision();
            let scope = client.cold_lid_scope_from_snapshot(&snapshot, revision);
            client
                .resolve_cached_dm_lid(&retired_phone, &lid.user, &scope)
                .await
        }
    });
    let request = request_id_of(&transport, 0).await;
    crate::test_utils::answer_iq(
        &client,
        &request,
        &lid_answer(&request, &retired_phone, None),
    )
    .await;
    assert_eq!(
        route.await.unwrap().unwrap(),
        Some(ColdLidOutcome::NativePhone(lid.user.clone()))
    );

    client
        .persistence_manager
        .process_command(DeviceCommand::SetLidMigrated(true))
        .await;
    let (snapshot, revision) = client
        .persistence_manager
        .get_device_snapshot_and_account_revision();
    let scope = client.cold_lid_scope_from_snapshot(&snapshot, revision);
    assert_eq!(
        client
            .resolve_cached_dm_lid(&retired_phone, &lid.user, &scope)
            .await
            .unwrap(),
        Some(ColdLidOutcome::RetiredAlias(lid.user))
    );
}

#[tokio::test]
async fn migrated_dm_requeries_a_retired_phone_with_no_durable_owner() {
    let (client, transport, phone) = pn_recipient_client(false).await;
    retire_peer_alias(&client, &phone).await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLidMigrated(true))
        .await;
    let (snapshot, revision) = client
        .persistence_manager
        .get_device_snapshot_and_account_revision();
    let lookup = tokio::spawn({
        let client = client.clone();
        let phone = phone.clone();
        async move {
            client
                .resolve_cold_lid_for_dm_send(&phone, &snapshot, revision)
                .await
        }
    });
    let request = request_id_of(&transport, 0).await;
    let next = "100000000000103";
    crate::test_utils::answer_iq(&client, &request, &lid_answer(&request, &phone, Some(next)))
        .await;
    assert_eq!(
        lookup.await.unwrap().unwrap(),
        Some(ColdLidOutcome::Resolved(next.into()))
    );
}

#[tokio::test]
async fn empty_live_answer_cannot_authorize_a_retired_chat() {
    let (client, _, phone) = pn_recipient_client(false).await;
    retire_peer_alias(&client, &phone).await;
    client
        .persistence_manager
        .process_command(DeviceCommand::SetLidMigrated(true))
        .await;
    let (snapshot, revision) = client
        .persistence_manager
        .get_device_snapshot_and_account_revision();
    let scope = client.cold_lid_scope_from_snapshot(&snapshot, revision);
    let wire = client.resolve_dm_wire_jid(&phone).await;
    assert_eq!(wire, Jid::lid(PEER_LID));
    let devices = std::slice::from_ref(&wire);
    let route = client
        .confirm_dm_phone_route(
            &phone,
            &wire,
            Some(&ColdLidOutcome::AnsweredNoLid),
            devices,
            devices,
            &scope,
        )
        .await;
    assert!(route.is_err());
}
