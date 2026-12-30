use super::*;
use waproto::protobuf::Message as _;

pub(super) async fn answer_sync(
    client: &Arc<Client>,
    transport: &Arc<crate::transport::mock::CapturingMockTransport>,
    frame: usize,
    collections: &[(WAPatchName, Vec<u8>)],
) {
    let request = crate::test_utils::decode_sent_iq(transport, frame).await;
    let id = request.get().attrs().optional_string("id").unwrap();
    let children: Vec<_> = collections
        .iter()
        .map(|(name, reference)| {
            NodeBuilder::new("collection")
                .attr("name", name.as_str())
                .children([NodeBuilder::new("snapshot")
                    .bytes(reference.clone())
                    .build()])
                .build()
        })
        .collect();
    let response = NodeBuilder::new("iq")
        .attr("type", "result")
        .attr("id", id.as_ref())
        .attr("from", "s.whatsapp.net")
        .children([NodeBuilder::new("sync").children(children).build()])
        .build();
    crate::test_utils::answer_iq(client, &id, &response).await;
}

#[tokio::test]
#[allow(
    clippy::disallowed_methods,
    reason = "encode the signed fixture reference"
)]
async fn critical_download_waits_for_the_share_before_applying_or_requesting_keys() {
    for retire in [false, true] {
        let name = WAPatchName::CriticalBlock;
        let (reference, body) = signed_snapshot_fixture(name, b"pair-key", [7; 32], 11);
        let http = Arc::new(BlobHttp {
            body,
            calls: AtomicUsize::new(0),
            streaming: false,
            corrupt_first: AtomicBool::new(false),
        });
        let (client, transport) = crate::test_utils::create_iq_test_client_with_http(
            Arc::new(wacore::store::InMemoryBackend::new()),
            Arc::new(crate::runtime_impl::TokioRuntime),
            CacheConfig::default(),
            http.clone(),
        )
        .await;
        crate::test_utils::authenticate_iq_test_client(&client);
        seed_media_conn(&client).await;
        let backend = client.persistence_manager.backend();
        let scope = client.sync_scope(Some(
            client.runtime.monotonic_time() + Client::CRITICAL_SYNC_TIMEOUT,
        ));
        let task = tokio::spawn({
            let client = client.clone();
            async move {
                client
                    .sync_collections_batched_attempt(vec![name], scope)
                    .await
            }
        });
        answer_sync(&client, &transport, 0, &[(name, reference.encode_to_vec())]).await;
        crate::test_utils::wait_for_notifier_listeners(&client.initial_keys_synced_notifier, 1)
            .await;
        let budget = client.cache_config.app_state_downloads.budget();
        assert!(budget.used() > 0);
        assert_eq!(http.calls.load(Ordering::SeqCst), 1);
        assert!(backend.get_version(name.as_str()).await.unwrap().is_none());
        assert_eq!(transport.sent().len(), 1);
        if retire {
            client.notify_connection_shutdown();
        } else {
            let mut share = wa::message::AppStateSyncKeyShare::default();
            let mut key = wa::message::AppStateSyncKey::default();
            key.key_id.get_or_insert_default().key_id = Some(b"pair-key".to_vec());
            let data = key.key_data.get_or_insert_default();
            data.key_data = Some(vec![7; 32]);
            data.fingerprint.get_or_insert_default().raw_id = Some(1);
            share.keys.push(key);
            client.handle_app_state_sync_key_share(&share).await;
        }
        let (outcome, error) = tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap();
        assert!(error.is_none());
        assert_eq!(budget.used(), 0);
        let stored = backend.get_version(name.as_str()).await.unwrap();
        if retire {
            assert_eq!(outcome.retryable, [name]);
            assert!(stored.is_none());
        } else {
            assert_eq!(outcome.synced, [name]);
            assert_eq!(stored.unwrap().version, 11);
        }
        assert_eq!(transport.sent().len(), 1);
    }
}
