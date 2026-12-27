use super::*;
use crate::test_utils::create_test_client_with_failing_http;
use crate::types::message::{MessageInfo, MessageSource};
use std::time::Duration;

fn item(id: &str) -> InboundMessage {
    InboundMessage::builder()
        .message(Arc::new({
            let mut proto_fixture = wa::Message::default();
            proto_fixture.conversation = Some(format!("text {id}"));
            proto_fixture
        }))
        .info(Arc::new(MessageInfo {
            id: id.into(),
            source: MessageSource {
                chat: "100@g.us".parse().unwrap(),
                sender: "200@s.whatsapp.net".parse().unwrap(),
                ..Default::default()
            },
            ..Default::default()
        }))
        .build()
}

/// Publication makes the message visible before the synchronous ack
/// runs, so a shutdown can close the outbound scope in between. The
/// ack task was tracked before publication and the flush is waiting
/// on it, so the receipt must still be admitted as its child —
/// dropping it reported a Completed drain with the receipt lost
/// (E2E `concurrent_disconnect_with_pending_receipts`).
#[tokio::test]
async fn receipt_survives_outbound_close_during_publication() {
    struct CloseOnPublish(Arc<crate::flush_scope::FlushScope>);
    impl wacore::types::events::EventHandler for CloseOnPublish {
        fn handle_event(&self, event: Arc<Event>) {
            if matches!(&*event, Event::Messages(_)) {
                self.0.close();
            }
        }
    }

    let client = create_test_client_with_failing_http("ack_close_on_publish").await;
    let _subscription = client
        .core
        .event_bus
        .subscribe_handler(Arc::new(CloseOnPublish(Arc::clone(&client.outbound_flush))));
    let mut receipt =
        client.wait_for_sent_node(crate::NodeFilter::tag("receipt").attr("id", "ACK-CLOSE"));
    let outcome = client
        .commit_pending_batch_result(
            vec![PendingDelivery::from(item("ACK-CLOSE"))].into(),
            BatchOrigin::Live,
            None,
            true,
        )
        .await;
    assert!(outcome.delivered);
    assert!(client.outbound_flush.is_closed());
    assert_eq!(
        client
            .outbound_flush
            .flush(&*client.runtime, Duration::from_secs(5))
            .await,
        crate::flush_scope::DrainOutcome::Completed
    );
    let node = receipt
        .try_recv()
        .expect("receipt waiter must not be canceled")
        .expect("receipt must be marshalled before the drain completes");
    assert_eq!(node.as_node_ref().tag.as_ref(), "receipt");
}

/// The mirror image: cleanup/publication outliving its connection
/// (pause/reconnect, not terminal shutdown) must withhold the
/// synchronous ack exactly like the ack task's late path, instead of
/// queueing the receipt onto the next connection.
#[tokio::test]
async fn receipt_withheld_when_connection_retires_during_publication() {
    struct RetireOnPublish(std::sync::Weak<Client>);
    impl wacore::types::events::EventHandler for RetireOnPublish {
        fn handle_event(&self, event: Arc<Event>) {
            if matches!(&*event, Event::Messages(_))
                && let Some(client) = self.0.upgrade()
            {
                client.notify_connection_shutdown();
            }
        }
    }

    let client = create_test_client_with_failing_http("ack_retire_on_publish").await;
    let _subscription = client
        .core
        .event_bus
        .subscribe_handler(Arc::new(RetireOnPublish(Arc::downgrade(&client))));
    let mut receipt =
        client.wait_for_sent_node(crate::NodeFilter::tag("receipt").attr("id", "ACK-RETIRE"));
    let outcome = client
        .commit_pending_batch_result(
            vec![PendingDelivery::from(item("ACK-RETIRE"))].into(),
            BatchOrigin::Live,
            None,
            true,
        )
        .await;
    assert!(outcome.delivered);
    assert_eq!(
        client
            .outbound_flush
            .flush(&*client.runtime, Duration::from_secs(5))
            .await,
        crate::flush_scope::DrainOutcome::Completed
    );
    assert!(
        matches!(receipt.try_recv(), Ok(None)),
        "receipt for a retired connection must stay withheld for redelivery"
    );
}

// WA Web createSnapshot flushes aggregate offline receipts per snapshot;
// a durable OfflineDrain commit must drain the buffer instead of holding it
// until end-of-drain.
#[tokio::test]
async fn durable_drain_commit_flushes_offline_receipts_per_snapshot() {
    let client = create_test_client_with_failing_http("batch_offline_flush").await;
    client.inbound_commit_batch.reset(); // back into drain mode

    // Batcher active → the receipt buffers instead of going 1:1.
    let buffered = item("R1").info;
    assert!(client.try_buffer_offline_receipt(&buffered));
    assert_eq!(client.offline_receipt_buffer_len(), 1);

    client.commit_or_batch_inbound(item("D1"), false).await;
    assert!(
        client
            .flush_inbound_commits_under_permit(false, None, None)
            .await,
        "the drain batch must commit durably"
    );
    assert!(
        client.offline_receipt_buffer_len() == 0,
        "a durable drain commit flushes the buffered offline receipts per snapshot"
    );
}
