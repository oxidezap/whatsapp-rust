use super::HistorySecretSeedCollector;
use bytes::Bytes;
use wacore::history_sync::{
    HistorySyncError, HistorySyncResult, process_history_sync_bytes_with_record_sink,
};
use wacore::store::traits::MsgSecretEntry;
use wacore_binary::CompactString;

pub(super) struct HistoryParseJob {
    compressed: Bytes,
    own_user: Option<CompactString>,
    collector: HistorySecretSeedCollector,
}

impl HistoryParseJob {
    pub(super) fn new(
        compressed: Bytes,
        own_user: Option<CompactString>,
        collector: HistorySecretSeedCollector,
    ) -> Self {
        Self {
            compressed,
            own_user,
            collector,
        }
    }

    pub(super) fn runs_inline(compressed_len: usize) -> bool {
        compressed_len < 256 * 1024
    }

    pub(super) fn run(
        mut self,
    ) -> (
        Result<HistorySyncResult, HistorySyncError>,
        Vec<MsgSecretEntry>,
    ) {
        let result = process_history_sync_bytes_with_record_sink(
            self.compressed,
            self.own_user.as_deref(),
            true,
            &mut self.collector,
        );
        (result, self.collector.into_entries())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache_config::{CacheConfig, RuntimeCacheConfig};
    use crate::history_sync::HistorySecretSeedConfig;
    use std::io::Write;
    use waproto::whatsapp as wa;

    fn job(bytes: Bytes) -> HistoryParseJob {
        let config = RuntimeCacheConfig::from(&CacheConfig::default());
        let policy = HistorySecretSeedConfig::at(&config, 100);
        HistoryParseJob::new(
            bytes,
            None,
            HistorySecretSeedCollector::new(policy, None, None),
        )
    }

    #[test]
    fn execution_threshold_is_exact() {
        assert!(HistoryParseJob::runs_inline(256 * 1024 - 1));
        assert!(!HistoryParseJob::runs_inline(256 * 1024));
    }

    #[test]
    fn parse_returns_the_original_compressed_allocation() {
        let mut compressor =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        let history = wa::HistorySync::default();
        compressor
            .write_all(&waproto::codec::history_sync_to_vec(&history))
            .unwrap();
        let bytes = Bytes::from(compressor.finish().unwrap());
        let pointer = bytes.as_ptr();
        let (result, entries) = job(bytes).run();
        let parsed = result.unwrap();
        assert_eq!(parsed.compressed_bytes.unwrap().as_ptr(), pointer);
        assert!(entries.is_empty());
    }

    #[test]
    fn invalid_input_produces_no_seed_entries() {
        let (result, entries) = job(Bytes::from_static(b"invalid zlib")).run();
        assert!(result.is_err());
        assert!(entries.is_empty());
    }

    #[test]
    fn separate_policy_snapshots_use_independent_times() {
        let config = RuntimeCacheConfig::from(&CacheConfig::default());
        let before = HistorySecretSeedConfig::at(&config, 100);
        let after = HistorySecretSeedConfig::at(&config, 200);
        assert_eq!(before.now, 100);
        assert_eq!(after.now, 200);
    }
}

#[cfg(test)]
mod tctoken_range_tests {
    use super::super::TcTokenCandidate;

    #[tokio::test]
    async fn history_sync_tctoken_ignores_out_of_range_token_timestamp() {
        let client =
            crate::test_utils::create_test_client_with_name("history_tctoken_oob_token").await;
        let backend = client.persistence_manager.backend();
        backend
            .store_received_tc_token(
                "555000997",
                &wacore::types::byte_roles::TcToken::from_vec(b"synthetic-existing".to_vec()),
                1_700_000_000,
            )
            .await
            .unwrap();

        for raw in [u64::MAX, 1u64 << 63, i64::MAX as u64 + 1] {
            let stored_ok = client
                .store_tc_token_candidate(TcTokenCandidate {
                    id: "555000997@lid".into(),
                    tc_token: smallvec::smallvec![0xEE],
                    tc_token_timestamp: raw,
                    tc_token_sender_timestamp: None,
                })
                .await;
            assert!(stored_ok, "an ignored candidate must not fail the copy");
            let stored = backend.get_tc_token("555000997").await.unwrap().unwrap();
            assert_eq!(
                stored.token,
                wacore::types::byte_roles::TcToken::from_vec(b"synthetic-existing".to_vec()),
                "out-of-range tc_token_timestamp={raw} must not replace the stored token"
            );
            assert_eq!(stored.token_timestamp, 1_700_000_000);
        }
        let fresh =
            crate::test_utils::create_test_client_with_name("history_tctoken_oob_fresh").await;
        assert!(
            fresh
                .store_tc_token_candidate(TcTokenCandidate {
                    id: "555000994@lid".into(),
                    tc_token: smallvec::smallvec![0xEE],
                    tc_token_timestamp: u64::MAX,
                    tc_token_sender_timestamp: None,
                })
                .await
        );
        assert!(
            fresh
                .persistence_manager
                .backend()
                .get_tc_token("555000994")
                .await
                .unwrap()
                .is_none(),
            "an out-of-range history-sync token timestamp must not be stored"
        );
    }

    #[tokio::test]
    async fn history_sync_tctoken_drops_out_of_range_sender_timestamp() {
        let client =
            crate::test_utils::create_test_client_with_name("history_tctoken_oob_sender").await;
        let backend = client.persistence_manager.backend();

        let stored_ok = client
            .store_tc_token_candidate(TcTokenCandidate {
                id: "555000996@lid".into(),
                tc_token: smallvec::smallvec![0x11],
                tc_token_timestamp: 1_700_000_100,
                tc_token_sender_timestamp: Some(u64::MAX),
            })
            .await;
        assert!(stored_ok);

        let stored = backend.get_tc_token("555000996").await.unwrap().unwrap();
        assert_eq!(
            stored.token,
            wacore::types::byte_roles::TcToken::from_vec(vec![0x11])
        );
        assert_eq!(stored.token_timestamp, 1_700_000_100);
        assert_eq!(
            stored.sender_timestamp, None,
            "out-of-range sender timestamp must not be stored as a wrapped negative"
        );
    }

    #[tokio::test]
    async fn history_sync_tctoken_keeps_in_range_timestamps() {
        let client =
            crate::test_utils::create_test_client_with_name("history_tctoken_in_range").await;
        let backend = client.persistence_manager.backend();

        assert!(
            client
                .store_tc_token_candidate(TcTokenCandidate {
                    id: "555000995@lid".into(),
                    tc_token: smallvec::smallvec![0x22],
                    tc_token_timestamp: i64::MAX as u64,
                    tc_token_sender_timestamp: Some(1_700_000_200),
                })
                .await
        );
        let stored = backend.get_tc_token("555000995").await.unwrap().unwrap();
        assert_eq!(
            stored.token,
            wacore::types::byte_roles::TcToken::from_vec(vec![0x22])
        );
        assert_eq!(stored.token_timestamp, i64::MAX);
        assert_eq!(stored.sender_timestamp, Some(1_700_000_200));
    }
}
