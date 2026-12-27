use super::send_patch_response_tests::{
    collection_error_result, empty_sync_result, iq_error_result, seed_collection,
};
use super::*;

async fn seeded_client() -> (
    Arc<Client>,
    Arc<crate::transport::mock::CapturingMockTransport>,
) {
    let (client, transport) = crate::test_utils::create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    seed_collection(&client, "regular").await;
    (client, transport)
}

fn spawn_guarded_add(
    client: &Arc<Client>,
) -> tokio::task::JoinHandle<Result<crate::LabelWriteOutcome, AppStateError>> {
    let client = Arc::clone(client);
    tokio::spawn(async move {
        let labels = client.labels();
        let guard = labels.guard().unwrap();
        guard
            .add_chat_label("label", &"1234567@s.whatsapp.net".parse().unwrap())
            .await
    })
}

fn spawn_guarded_rebuild(
    client: &Arc<Client>,
) -> tokio::task::JoinHandle<Result<crate::ChatLabelsRebuild, AppStateError>> {
    let client = Arc::clone(client);
    tokio::spawn(async move {
        client
            .labels()
            .guard()
            .unwrap()
            .rebuild_if_uninitialized()
            .await
    })
}

fn advance_generation(client: &Client) {
    let next = client.connection_generation.fetch_add(1, Ordering::SeqCst) + 1;
    client
        .authenticated_generation
        .store(next, Ordering::SeqCst);
}

fn replace_socket(client: &Client) -> Arc<crate::transport::mock::CapturingMockTransport> {
    let transport = Arc::new(crate::transport::mock::CapturingMockTransport::new());
    let socket = NoiseSocket::new(
        Arc::clone(&client.runtime),
        Arc::clone(&transport) as Arc<dyn crate::transport::Transport>,
        wacore::handshake::NoiseCipher::new(&[0; 32]).unwrap(),
        wacore::handshake::NoiseCipher::new(&[0; 32]).unwrap(),
    );
    *client.noise_socket.lock().unwrap() = Some(Arc::new(socket));
    transport
}

#[tokio::test]
async fn retired_guard_rejects_all_label_operations() {
    let (client, transport) = crate::test_utils::create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let labels = client.labels();
    let guard = labels.guard().unwrap();
    let chat: Jid = "1234567@s.whatsapp.net".parse().unwrap();
    advance_generation(&client);
    assert!(matches!(
        guard.view().await,
        Err(AppStateError::StaleConnection)
    ));
    assert!(matches!(
        guard.rebuild_if_uninitialized().await,
        Err(AppStateError::StaleConnection)
    ));
    assert!(matches!(
        guard.create_label("a", "Example", 1).await,
        Err(AppStateError::StaleConnection)
    ));
    assert!(matches!(
        guard
            .write_label(&crate::ChatLabel::new("a", "Example"))
            .await,
        Err(AppStateError::StaleConnection)
    ));
    assert!(matches!(
        guard.delete_label("a").await,
        Err(AppStateError::StaleConnection)
    ));
    assert!(matches!(
        guard.add_chat_label("a", &chat).await,
        Err(AppStateError::StaleConnection)
    ));
    assert!(matches!(
        guard.remove_chat_label("a", &chat).await,
        Err(AppStateError::StaleConnection)
    ));
    assert!(matches!(
        guard
            .apply_chat_labels(&[crate::ChatLabelChange::Add {
                label_id: "a",
                chat_jid: &chat
            }])
            .await,
        Err(AppStateError::StaleConnection)
    ));
    assert!(transport.sent().is_empty());
}

#[tokio::test]
async fn concurrent_guarded_label_rebuilds_request_one_snapshot() {
    let (client, transport) = seeded_client().await;
    let labels = client.labels();
    let guard = labels.guard().unwrap();
    assert_eq!(
        guard.view().await.unwrap().sync_state,
        crate::ChatLabelsSyncState::Uninitialized
    );
    let first = spawn_guarded_rebuild(&client);
    let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
    let collection = sent
        .get()
        .get_optional_child_by_tag(&["sync", "collection"])
        .unwrap();
    assert_eq!(
        collection.attrs().optional_string("name").as_deref(),
        Some("regular")
    );
    assert_eq!(
        collection.attrs().optional_string("version").as_deref(),
        Some("0")
    );
    assert_eq!(
        collection
            .attrs()
            .optional_string("return_snapshot")
            .as_deref(),
        Some("true")
    );

    let second = spawn_guarded_rebuild(&client);
    crate::test_utils::poll_until("second rebuild waiting for the collection", || {
        client.app_state_syncing.released.total_listeners() > 0
    })
    .await;

    let id = sent.get().attrs().optional_string("id").unwrap();
    crate::test_utils::answer_iq(&client, &id, &empty_sync_result(&id, "regular")).await;
    let first = first.await.unwrap().unwrap();
    let second = second.await.unwrap().unwrap();
    assert_eq!(first.report.synced, [WAPatchName::Regular]);
    assert!(first.is_complete());
    assert_eq!(second.view, first.view);
    assert_eq!(second.report, AppStateResyncReport::default());
    assert!(second.is_complete());
    assert_eq!(transport.sent().len(), 1);
}

#[tokio::test]
async fn guarded_label_rebuild_leaves_a_partial_projection_intact() {
    let (client, transport) = seeded_client().await;
    let backend = client.persistence_manager.backend();
    backend
        .set_version_with_labels(
            "regular",
            wacore::appstate::hash::HashState {
                version: 8,
                ..Default::default()
            },
            Some(wacore::types::labels::LabelCommit {
                replace: true,
                ops: &[],
            }),
        )
        .await
        .unwrap();

    let labels = client.labels();
    let guard = labels.guard().unwrap();
    let result = guard.rebuild_if_uninitialized().await.unwrap();
    assert_eq!(
        result.view.sync_state,
        crate::ChatLabelsSyncState::Partial { version: 8 }
    );
    assert_eq!(result.report, AppStateResyncReport::default());
    assert!(!result.is_complete());
    assert!(transport.sent().is_empty());
}

#[tokio::test]
async fn guarded_label_rebuild_retired_while_waiting_leaves_the_baseline_intact() {
    let (client, transport) = seeded_client().await;
    let held = client
        .app_state_syncing
        .try_begin_as(WAPatchName::Regular, SyncHolder::Sync)
        .unwrap();
    let rebuild = spawn_guarded_rebuild(&client);
    crate::test_utils::poll_until("rebuild waiting for the collection", || {
        client.app_state_syncing.released.total_listeners() > 0
    })
    .await;

    advance_generation(&client);
    let replacement = replace_socket(&client);
    drop(held);

    assert!(matches!(
        rebuild.await.unwrap(),
        Err(AppStateError::StaleConnection)
    ));
    let baseline = client
        .persistence_manager
        .backend()
        .get_version("regular")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(baseline.version, 7);
    assert!(baseline.bootstrap.is_complete());
    assert!(transport.sent().is_empty());
    assert!(replacement.sent().is_empty());
}

#[tokio::test]
async fn guarded_label_rebuild_discards_a_reply_from_a_retired_connection() {
    let (client, transport) = seeded_client().await;
    let rebuild = spawn_guarded_rebuild(&client);
    let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
    let id = sent.get().attrs().optional_string("id").unwrap();
    advance_generation(&client);
    let replacement = replace_socket(&client);
    crate::test_utils::answer_iq(&client, &id, &empty_sync_result(&id, "regular")).await;

    assert!(matches!(
        rebuild.await.unwrap(),
        Err(AppStateError::StaleConnection)
    ));
    assert_eq!(
        client.labels().view().await.unwrap().sync_state,
        crate::ChatLabelsSyncState::Uninitialized
    );
    assert!(replacement.sent().is_empty());
}

#[tokio::test]
async fn guarded_definition_write_preserves_metadata_and_field_presence() {
    for list_type in [Some(5), Some(0), None] {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let key_id = seed_collection(&client, "regular").await;
        let mut label = crate::ChatLabel::new("42", "Renamed list");
        if list_type.is_some() {
            label.color = Some(0);
            label.predefined_id = Some(0);
            label.order_index = Some(17);
            label.is_active = Some(false);
            label.list_type = list_type;
            label.is_immutable = Some(false);
            label.mute_end_time_ms = Some(0);
        }
        label.action_timestamp_ms = Some(1);
        let expected = label.clone();
        let earliest = client.runtime.wall_time_millis();
        let task = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.labels().guard().unwrap().write_label(&label).await })
        };
        let iq = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let node = iq.get().to_owned();
        let id = node.attrs().optional_string("id").unwrap().into_owned();
        let patch = node
            .get_optional_child_by_tag(&["sync", "collection", "patch"])
            .unwrap();
        let wacore_binary::NodeContent::Bytes(bytes) = patch.content.as_ref().unwrap() else {
            panic!("patch bytes")
        };
        let patch = waproto::codec::syncd_patch_decode(bytes).unwrap();
        assert_eq!(patch.mutations.len(), 1);
        let mutation = &patch.mutations[0];
        let keys = wacore::appstate::expand_app_state_keys(&[5u8; 32]);
        let (decoded, _) = wacore::appstate::decode_record(
            mutation.operation.unwrap().as_known().unwrap(),
            mutation.record.as_option().unwrap(),
            &keys,
            key_id.as_slice(),
            wacore::appstate::MacValidation::Enabled,
        )
        .unwrap();
        assert_eq!(decoded.index, ["label_edit", "42"]);
        let value = decoded.action_value.as_ref().unwrap();
        assert_eq!(value.label_edit_action.deleted, Some(false));
        let latest = client.runtime.wall_time_millis();
        assert!(
            value
                .timestamp
                .is_some_and(|timestamp| (earliest..=latest).contains(&timestamp))
        );
        let ops = wacore::appstate_sync::extract_label_ops(&[decoded]);
        let [wacore::types::labels::LabelMutationOp::UpsertLabel(actual)] = ops.as_slice() else {
            panic!("one label definition")
        };
        let mut expected = expected;
        expected.action_timestamp_ms = actual.action_timestamp_ms;
        assert_eq!(actual, &expected);
        crate::test_utils::answer_iq(&client, &id, &empty_sync_result(&id, "regular")).await;
        let resync = crate::test_utils::decode_sent_iq(&transport, 1).await;
        let id = resync
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        crate::test_utils::answer_iq(&client, &id, &iq_error_result(&id)).await;
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap(),
            Ok(crate::LabelWriteOutcome::SyncPending)
        ));
    }
}

#[tokio::test]
async fn guarded_label_write_waiting_for_send_lock_rejects_new_connection() {
    let (client, transport) = seeded_client().await;
    let lock = client.app_state_send_lock.lock().await;
    let (reached, waiting) = futures::channel::oneshot::channel();
    *client.app_state_send_wait_checkpoint.lock().unwrap() = Some(reached);
    let operation = {
        let client = Arc::clone(&client);
        tokio::spawn(async move {
            let labels = client.labels();
            let guard = labels.guard().unwrap();
            guard
                .write_label(&crate::ChatLabel::custom("42", "Work"))
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(2), waiting)
        .await
        .unwrap()
        .unwrap();
    advance_generation(&client);
    let replacement = replace_socket(&client);
    drop(lock);
    let result = tokio::time::timeout(Duration::from_secs(2), operation)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(AppStateError::StaleConnection)));
    assert!(transport.sent().is_empty());
    assert!(replacement.sent().is_empty());
}

#[tokio::test]
async fn guarded_label_write_stops_waiting_when_connection_closes() {
    let (client, transport) = seeded_client().await;
    let lock = client.app_state_send_lock.lock().await;
    let labels = client.labels();
    let guard = labels.guard().unwrap();
    let chat = "1234567@s.whatsapp.net".parse().unwrap();
    let mut operation = Box::pin(guard.add_chat_label("label", &chat));
    assert!(futures::poll!(operation.as_mut()).is_pending());
    client.notify_connection_shutdown();
    let result = tokio::time::timeout(Duration::from_secs(2), operation)
        .await
        .unwrap();
    assert!(matches!(result, Err(AppStateError::StaleConnection)));
    assert!(transport.sent().is_empty());
    drop(lock);
}

#[tokio::test]
async fn guarded_send_waiting_for_assignments_releases_send_lock_on_shutdown() {
    let (client, transport) = seeded_client().await;
    let api = client.chat_assignments();
    // A previous preparation whose commit lease stays held models a
    // cancelled writer whose backend commit is still landing. The
    // next begin_operation must wait on that lease witness.
    let state = wacore::appstate::hash::HashState {
        version: 8,
        bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
        ..Default::default()
    };
    let mut prepared = api.prepare(&[], false, &state).await.unwrap().unwrap();
    let lease = prepared.lease.take().expect("prepared lease");
    let backend = client.persistence_manager.backend();
    let sender = {
        let client = Arc::clone(&client);
        tokio::spawn(async move {
            let labels = client.labels();
            let guard = labels.guard().unwrap();
            client
                .send_app_state_patch_in_scope(
                    "regular",
                    vec![wa::SyncdMutation::default()],
                    Some(&guard.scope),
                )
                .await
        })
    };
    // The patch IQ lands and is accepted. Its trailing re-sync then
    // reaches the assignments wait, still holding the send lock.
    let patch = crate::test_utils::decode_sent_iq(&transport, 0).await;
    let patch_id = patch.get().attrs().optional_string("id").unwrap();
    crate::test_utils::answer_iq(&client, &patch_id, &empty_sync_result(&patch_id, "regular"))
        .await;
    let resync = crate::test_utils::decode_sent_iq(&transport, 1).await;
    let resync_id = resync.get().attrs().optional_string("id").unwrap();
    crate::test_utils::answer_iq(
        &client,
        &resync_id,
        &empty_sync_result(&resync_id, "regular"),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while !api.operation_lock_held_for_test().await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("send reaches the assignments wait behind the held lease");
    assert!(
        client.app_state_send_lock.try_lock().is_none(),
        "send lock stays held while the send waits"
    );
    client.notify_connection_shutdown();
    let result = tokio::time::timeout(Duration::from_secs(2), sender)
        .await
        .expect("shutdown ends the assignments wait without the old lease")
        .expect("send task does not panic");
    let outcome = result.expect("accepted patch returns with the re-sync deferred");
    assert_eq!(
        outcome.sync,
        SyncOutcome::Deferred,
        "retired-scope re-sync reports deferred instead of writing"
    );
    assert!(
        client.app_state_send_lock.try_lock().is_some(),
        "send lock released at shutdown while the old lease is still held"
    );
    assert_eq!(
        backend
            .get_version("regular")
            .await
            .unwrap()
            .map(|state| state.version),
        Some(7),
        "retired scope wrote nothing"
    );
    assert_eq!(transport.sent().len(), 2, "no retry after shutdown");
    drop(lease);
}

#[tokio::test]
async fn guarded_label_disconnect_releases_waiter_and_reservations() {
    let (client, transport) = seeded_client().await;
    let task = spawn_guarded_add(&client);
    let _request = crate::test_utils::decode_sent_iq(&transport, 0).await;
    assert_eq!(client.response_waiters_guard().len(), 1);
    client.notify_connection_shutdown();
    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(AppStateError::StaleConnection)));
    assert!(client.response_waiters_guard().is_empty());
    assert!(!client.app_state_syncing.is_held(WAPatchName::Regular));
    assert!(client.app_state_send_lock.try_lock().is_some());
}

#[tokio::test]
async fn guarded_label_write_waiting_for_collection_rejects_new_connection() {
    let (client, transport) = seeded_client().await;
    let reservation = client
        .app_state_syncing
        .begin(WAPatchName::Regular, SyncHolder::Sync)
        .await;
    let labels = client.labels();
    let guard = labels.guard().unwrap();
    let chat = "1234567@s.whatsapp.net".parse().unwrap();
    let mut operation = Box::pin(guard.add_chat_label("label", &chat));
    tokio::time::timeout(
        Duration::from_secs(2),
        futures::future::poll_fn(|cx| {
            assert!(operation.as_mut().poll(cx).is_pending());
            if client.app_state_send_lock.try_lock().is_none() {
                std::task::Poll::Ready(())
            } else {
                cx.waker().wake_by_ref();
                std::task::Poll::Pending
            }
        }),
    )
    .await
    .unwrap();
    advance_generation(&client);
    drop(reservation);
    let result = tokio::time::timeout(Duration::from_secs(2), operation)
        .await
        .unwrap();
    assert!(matches!(result, Err(AppStateError::StaleConnection)));
    assert!(transport.sent().is_empty());
}

#[tokio::test]
async fn guarded_label_detects_socket_replacement_with_same_generation() {
    let (client, transport) = crate::test_utils::create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let labels = client.labels();
    let guard = labels.guard().unwrap();
    let old_socket = client.get_noise_socket().unwrap();
    let replacement = replace_socket(&client);
    assert!(matches!(
        guard
            .add_chat_label("label", &"1234567@s.whatsapp.net".parse().unwrap())
            .await,
        Err(AppStateError::StaleConnection)
    ));
    assert!(transport.sent().is_empty());
    assert!(replacement.sent().is_empty());
    drop(old_socket);
}

#[tokio::test]
async fn guarded_label_retries_conflict_on_same_connection() {
    let (client, transport) = seeded_client().await;
    let task = spawn_guarded_add(&client);
    for frame in 0..4 {
        let request = crate::test_utils::decode_sent_iq(&transport, frame).await;
        let node = request.get().to_owned();
        let id = node.attrs().optional_string("id").unwrap().into_owned();
        let collection = node
            .get_optional_child_by_tag(&["sync", "collection"])
            .unwrap();
        let has_patch = collection.get_optional_child("patch").is_some();
        assert_eq!(has_patch, frame == 0 || frame == 2);
        if frame == 2 {
            assert_eq!(
                collection.attrs().optional_string("version").as_deref(),
                Some("8")
            );
        }
        let response = match frame {
            0 => collection_error_result(&id, "regular", "409"),
            1 => {
                client
                    .persistence_manager
                    .backend()
                    .set_version(
                        "regular",
                        wacore::appstate::hash::HashState {
                            version: 8,
                            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap();
                empty_sync_result(&id, "regular")
            }
            2 => empty_sync_result(&id, "regular"),
            _ => iq_error_result(&id),
        };
        crate::test_utils::answer_iq(&client, &id, &response).await;
    }
    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Ok(crate::LabelWriteOutcome::SyncPending)));
}

#[tokio::test]
async fn guarded_label_conflict_cannot_retry_on_new_connection() {
    let (client, transport) = seeded_client().await;
    let task = spawn_guarded_add(&client);
    let request = crate::test_utils::decode_sent_iq(&transport, 0).await;
    let id = request
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    advance_generation(&client);
    crate::test_utils::answer_iq(
        &client,
        &id,
        &collection_error_result(&id, "regular", "409"),
    )
    .await;
    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(AppStateError::StaleConnection)));
    assert_eq!(transport.sent().len(), 1);
}

#[tokio::test]
async fn guarded_label_conflict_resync_cannot_retry_after_connection_changes() {
    let (client, transport) = seeded_client().await;
    let task = spawn_guarded_add(&client);
    let request = crate::test_utils::decode_sent_iq(&transport, 0).await;
    let id = request
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    crate::test_utils::answer_iq(
        &client,
        &id,
        &collection_error_result(&id, "regular", "409"),
    )
    .await;
    let resync = crate::test_utils::decode_sent_iq(&transport, 1).await;
    let id = resync
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    advance_generation(&client);
    let replacement = replace_socket(&client);
    crate::test_utils::answer_iq(&client, &id, &empty_sync_result(&id, "regular")).await;
    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(AppStateError::StaleConnection)));
    assert_eq!(transport.sent().len(), 2);
    assert!(replacement.sent().is_empty());
}

#[tokio::test]
async fn accepted_guarded_label_write_reports_disconnect_during_resync() {
    let (client, transport) = seeded_client().await;
    let task = spawn_guarded_add(&client);
    let request = crate::test_utils::decode_sent_iq(&transport, 0).await;
    let id = request
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    crate::test_utils::answer_iq(&client, &id, &empty_sync_result(&id, "regular")).await;
    let _resync = crate::test_utils::decode_sent_iq(&transport, 1).await;
    client.notify_connection_shutdown();
    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Ok(crate::LabelWriteOutcome::SyncPending)));
    assert_eq!(transport.sent().len(), 2);
}

#[tokio::test]
async fn guarded_label_batch_sends_one_patch_with_distinct_mutations() {
    let (client, transport) = crate::test_utils::create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let key_id = seed_collection(&client, "regular").await;
    let task = {
        let client = Arc::clone(&client);
        tokio::spawn(async move {
            let labels = client.labels();
            let guard = labels.guard().unwrap();
            let chat_a = "1234567@s.whatsapp.net".parse().unwrap();
            let chat_b = "2345678@s.whatsapp.net".parse().unwrap();
            guard
                .apply_chat_labels(&[
                    crate::ChatLabelChange::Add {
                        label_id: "a",
                        chat_jid: &chat_a,
                    },
                    crate::ChatLabelChange::Remove {
                        label_id: "b",
                        chat_jid: &chat_b,
                    },
                ])
                .await
        })
    };
    let iq = crate::test_utils::decode_sent_iq(&transport, 0).await;
    let node = iq.get().to_owned();
    let id = node.attrs().optional_string("id").unwrap().into_owned();
    let patch = node
        .get_optional_child_by_tag(&["sync", "collection", "patch"])
        .unwrap();
    let wacore_binary::NodeContent::Bytes(bytes) = patch.content.as_ref().unwrap() else {
        panic!("patch bytes")
    };
    let patch = waproto::codec::syncd_patch_decode(bytes).unwrap();
    assert_eq!(patch.mutations.len(), 2);
    let keys = wacore::appstate::expand_app_state_keys(&[5u8; 32]);
    for (mutation, expected_index, expected_labeled) in patch
        .mutations
        .iter()
        .zip([
            (vec!["label_jid", "a", "1234567@s.whatsapp.net"], true),
            (vec!["label_jid", "b", "2345678@s.whatsapp.net"], false),
        ])
        .map(|(mutation, (index, labeled))| (mutation, index, labeled))
    {
        let op = mutation.operation.unwrap().as_known().unwrap();
        let (decoded, _) = wacore::appstate::decode_record(
            op,
            mutation.record.as_option().unwrap(),
            &keys,
            key_id.as_slice(),
            wacore::appstate::MacValidation::Enabled,
        )
        .unwrap();
        assert_eq!(decoded.index, expected_index);
        assert_eq!(
            decoded
                .action_value
                .unwrap()
                .label_association_action
                .labeled,
            Some(expected_labeled)
        );
    }
    crate::test_utils::answer_iq(&client, &id, &empty_sync_result(&id, "regular")).await;
    let resync = crate::test_utils::decode_sent_iq(&transport, 1).await;
    let id = resync
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    crate::test_utils::answer_iq(&client, &id, &iq_error_result(&id)).await;
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap(),
        Ok(crate::LabelWriteOutcome::SyncPending)
    ));
    assert_eq!(transport.sent().len(), 2);
}

#[tokio::test]
async fn guarded_label_batch_rejects_duplicate_wire_indexes() {
    let (client, transport) = crate::test_utils::create_iq_test_client().await;
    crate::test_utils::authenticate_iq_test_client(&client);
    let labels = client.labels();
    let guard = labels.guard().unwrap();
    let first: Jid = "1234567@s.whatsapp.net".parse().unwrap();
    let mut second = first.clone();
    second.integrator = 1;
    assert_ne!(first, second);
    assert_eq!(first.to_string(), second.to_string());
    let result = guard
        .apply_chat_labels(&[
            crate::ChatLabelChange::Add {
                label_id: "a",
                chat_jid: &first,
            },
            crate::ChatLabelChange::Remove {
                label_id: "a",
                chat_jid: &second,
            },
        ])
        .await;
    assert!(matches!(result, Err(AppStateError::InvalidRequest(_))));
    assert!(matches!(
        guard.apply_chat_labels(&[]).await,
        Err(AppStateError::InvalidRequest(_))
    ));
    assert!(transport.sent().is_empty());
}

#[tokio::test]
async fn guarded_label_write_reports_synced_only_after_projection_advances() {
    let (client, transport) = seeded_client().await;
    client
        .persistence_manager
        .backend()
        .set_version_with_labels(
            "regular",
            wacore::appstate::hash::HashState {
                version: 7,
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            },
            Some(wacore::types::labels::LabelCommit {
                replace: true,
                ops: &[wacore::types::labels::LabelMutationOp::UpsertLabel(
                    crate::ChatLabel::new("label", "Example"),
                )],
            }),
        )
        .await
        .unwrap();
    let task = spawn_guarded_add(&client);
    let request = crate::test_utils::decode_sent_iq(&transport, 0).await;
    let node = request.get().to_owned();
    let id = node.attrs().optional_string("id").unwrap().into_owned();
    let patch = node
        .get_optional_child_by_tag(&["sync", "collection", "patch"])
        .unwrap();
    let wacore_binary::NodeContent::Bytes(bytes) = patch.content.as_ref().unwrap() else {
        panic!("patch bytes")
    };
    let mut patch = waproto::codec::syncd_patch_decode(bytes).unwrap();
    patch.version.get_or_insert_default().version = Some(8);
    let patch = waproto::codec::syncd_patch_to_vec(&patch);
    crate::test_utils::answer_iq(&client, &id, &empty_sync_result(&id, "regular")).await;
    let resync = crate::test_utils::decode_sent_iq(&transport, 1).await;
    let id = resync
        .get()
        .attrs()
        .optional_string("id")
        .unwrap()
        .into_owned();
    let response = NodeBuilder::new("iq")
        .attr("type", "result")
        .attr("id", id.as_str())
        .attr("from", "s.whatsapp.net")
        .children([NodeBuilder::new("sync")
            .children([NodeBuilder::new("collection")
                .attr("name", "regular")
                .attr("version", "8")
                .children([NodeBuilder::new("patches")
                    .children([NodeBuilder::new("patch").bytes(patch).build()])
                    .build()])
                .build()])
            .build()])
        .build();
    crate::test_utils::answer_iq(&client, &id, &response).await;
    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Ok(crate::LabelWriteOutcome::Synced)));
    let view = client.labels().view().await.unwrap();
    assert_eq!(view.verified_version(), Some(8));
    assert_eq!(view.memberships.len(), 1);
    assert_eq!(view.memberships[0].label_id, "label");
}

#[tokio::test]
async fn guarded_label_write_does_not_report_synced_for_old_view() {
    let (client, transport) = seeded_client().await;
    client
        .persistence_manager
        .backend()
        .set_version_with_labels(
            "regular",
            wacore::appstate::hash::HashState {
                version: 7,
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            },
            Some(wacore::types::labels::LabelCommit {
                replace: true,
                ops: &[],
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        client.labels().view().await.unwrap().verified_version(),
        Some(7)
    );
    let task = spawn_guarded_add(&client);
    for frame in 0..2 {
        let request = crate::test_utils::decode_sent_iq(&transport, frame).await;
        let id = request
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        crate::test_utils::answer_iq(&client, &id, &empty_sync_result(&id, "regular")).await;
    }
    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Ok(crate::LabelWriteOutcome::SyncPending)));
    assert_eq!(
        client.labels().view().await.unwrap().verified_version(),
        Some(7)
    );
}

#[tokio::test]
async fn accepted_guarded_label_write_reports_failed_resync() {
    let (client, transport) = seeded_client().await;
    let task = spawn_guarded_add(&client);
    for frame in 0..2 {
        let request = crate::test_utils::decode_sent_iq(&transport, frame).await;
        let id = request
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        let response = if frame == 0 {
            empty_sync_result(&id, "regular")
        } else {
            iq_error_result(&id)
        };
        crate::test_utils::answer_iq(&client, &id, &response).await;
    }
    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Ok(crate::LabelWriteOutcome::SyncPending)));
}
