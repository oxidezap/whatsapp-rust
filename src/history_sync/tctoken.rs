use crate::client::Client;
use wacore::history_sync::TcTokenCandidate;
use wacore::types::byte_roles::TcToken;
use wacore_binary::Jid;

impl Client {
    /// Import valid fields from the history stream. Only a failed persistence attempt reports false.
    pub(super) async fn store_tc_token_candidate(&self, candidate: TcTokenCandidate) -> bool {
        let Ok(jid) = candidate.id.parse::<Jid>() else {
            return true;
        };
        // The send throttle is independent of the received token's lifetime.
        let received = i64::try_from(candidate.tc_token_timestamp)
            .ok()
            .map(|timestamp| (TcToken::from_vec(candidate.tc_token.into_vec()), timestamp));
        let sender_timestamp = candidate
            .tc_token_sender_timestamp
            .and_then(|timestamp| i64::try_from(timestamp).ok());
        if received.is_none() && sender_timestamp.is_none() {
            return true;
        }

        if let Err(e) = self
            .persist_tc_token_owned(jid.clone(), received, sender_timestamp, false)
            .await
        {
            log::warn!(target: "Client/TcToken", "Failed to store history sync tctoken for {}: {e}", jid.observe());
            return false;
        }
        log::debug!(target: "Client/TcToken", "Imported history sync tctoken fields for {}", jid.observe());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn history_sync_tctoken_ignores_out_of_range_token_timestamp() {
        let client =
            crate::test_utils::create_test_client_with_name("history_tctoken_oob_token").await;
        let backend = client.persistence_manager.backend();
        let token = TcToken::from_vec(b"synthetic-existing".to_vec());
        backend
            .store_received_tc_token("555000997", &token, 1_700_000_000)
            .await
            .unwrap();

        for raw in [i64::MAX as u64 + 1, u64::MAX] {
            let stored_ok = client
                .store_tc_token_candidate(TcTokenCandidate {
                    id: "555000997@lid".into(),
                    tc_token: smallvec::smallvec![0xEE],
                    tc_token_timestamp: raw,
                    tc_token_sender_timestamp: Some(u64::MAX),
                })
                .await;
            assert!(stored_ok, "an ignored candidate must not fail the copy");
            let stored = backend.get_tc_token("555000997").await.unwrap().unwrap();
            assert_eq!(
                stored.token, token,
                "out-of-range tc_token_timestamp={raw} must not replace the stored token"
            );
            assert_eq!(stored.token_timestamp, 1_700_000_000);
            assert_eq!(stored.sender_timestamp, None);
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
    async fn history_sync_tctoken_preserves_sender_timestamp_when_received_timestamp_is_invalid() {
        let client =
            crate::test_utils::create_test_client_with_name("history_tctoken_sender_only").await;
        let backend = client.persistence_manager.backend();
        let token = TcToken::from_vec(b"synthetic-existing".to_vec());
        let token_timestamp = 1_700_000_000;
        let sender_timestamp = 1_700_000_200u32;
        backend
            .store_received_tc_token("555000993", &token, token_timestamp)
            .await
            .unwrap();

        for jid in ["555000993@lid", "555000992@lid"] {
            assert!(
                client
                    .store_tc_token_candidate(TcTokenCandidate {
                        id: jid.into(),
                        tc_token: smallvec::smallvec![0xEE],
                        tc_token_timestamp: u64::MAX,
                        tc_token_sender_timestamp: Some(u64::from(sender_timestamp)),
                    })
                    .await
            );
        }

        let existing = backend.get_tc_token("555000993").await.unwrap().unwrap();
        assert_eq!(existing.token, token);
        assert_eq!(existing.token_timestamp, token_timestamp);
        assert_eq!(existing.sender_timestamp, Some(i64::from(sender_timestamp)));

        let placeholder = backend.get_tc_token("555000992").await.unwrap().unwrap();
        assert!(placeholder.token.is_empty());
        assert_eq!(
            placeholder.sender_timestamp,
            Some(i64::from(sender_timestamp))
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
        assert_eq!(stored.token, TcToken::from_vec(vec![0x11]));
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
        assert_eq!(stored.token, TcToken::from_vec(vec![0x22]));
        assert_eq!(stored.token_timestamp, i64::MAX);
        assert_eq!(stored.sender_timestamp, Some(1_700_000_200));
    }
}
