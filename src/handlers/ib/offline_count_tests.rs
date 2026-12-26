use super::*;
use crate::test_utils::{TestEventCollector, create_test_client};
use wacore_binary::builder::NodeBuilder;

fn ib_with(child: wacore_binary::Node) -> wacore_binary::Node {
    NodeBuilder::new("ib").children([child]).build()
}

const CASES: &[(&str, i32)] = &[
    ("0", 0),
    ("7", 7),
    ("2147483647", i32::MAX),
    // Past the frozen i32 surface a count saturates: wrapping would go
    // negative and zeroing would read as an empty backlog, which also
    // gates the first offline pull on `total > 0`.
    ("2147483648", i32::MAX),
    ("4294967297", i32::MAX),
    ("18446744073709551615", i32::MAX),
    ("-1", 0),
    ("not-a-number", 0),
];

#[tokio::test]
async fn offline_preview_counts_saturate_instead_of_wrapping() {
    for &(raw, expected) in CASES {
        let client = create_test_client().await;
        let collector = Arc::new(TestEventCollector::default());
        let _subscription = client.subscribe_handler(collector.clone());
        let node = ib_with(
            NodeBuilder::new("offline_preview")
                .attr("count", raw)
                .attr("appdata", raw)
                .attr("message", raw)
                .attr("notification", raw)
                .attr("receipt", raw)
                .attr("call", raw)
                .attr("status", raw)
                .build(),
        );
        handle_ib_impl(client.clone(), &node.as_node_ref()).await;
        let preview = collector
            .events()
            .iter()
            .find_map(|event| match &**event {
                Event::OfflineSyncPreview(preview) => Some(preview.clone()),
                _ => None,
            })
            .expect("OfflineSyncPreview should be dispatched");
        assert_eq!(
            [
                preview.total,
                preview.app_data_changes,
                preview.messages,
                preview.notifications,
                preview.receipts,
                preview.calls,
                preview.statuses,
            ],
            [expected; 7],
            "raw={raw}"
        );
        client.signal_shutdown_sync();
    }
}

#[tokio::test]
async fn offline_completed_count_saturates_instead_of_wrapping() {
    for &(raw, expected) in CASES {
        let client = create_test_client().await;
        client.enter_drain_mode_for_tests();
        let collector = Arc::new(TestEventCollector::default());
        let _subscription = client.subscribe_handler(collector.clone());
        let node = ib_with(NodeBuilder::new("offline").attr("count", raw).build());
        handle_ib_impl(client.clone(), &node.as_node_ref()).await;
        crate::test_utils::poll_until("offline sync completed", || {
            collector
                .events()
                .iter()
                .any(|event| matches!(&**event, Event::OfflineSyncCompleted(_)))
        })
        .await;
        let completed = collector
            .events()
            .iter()
            .find_map(|event| match &**event {
                Event::OfflineSyncCompleted(completed) => Some(completed.count),
                _ => None,
            })
            .expect("OfflineSyncCompleted should be dispatched");
        assert_eq!(completed, expected, "raw={raw}");
        client.signal_shutdown_sync();
    }
}
