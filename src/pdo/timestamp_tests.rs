use super::super::{make_web_msg, setup_reconstruct_client};

#[tokio::test]
async fn pdo_reconstruction_falls_back_for_out_of_range_message_timestamps() {
    let client = setup_reconstruct_client().await;
    let max_valid_secs = (wacore::time::Timestamp::MAX_MILLIS / 1000) as u64;

    for raw in [
        u64::MAX,
        u64::MAX - 60,
        1u64 << 63,
        i64::MAX as u64,
        max_valid_secs + 1,
    ] {
        let mut web_msg = make_web_msg("12025550101@s.whatsapp.net", false, "PDO_TS_OOB", None);
        web_msg.message_timestamp = Some(raw);
        let before = wacore::time::now_utc();
        let info = client
            .message_info_from_web_message_info(&web_msg)
            .await
            .unwrap();
        let after = wacore::time::now_utc();

        assert!(
            info.timestamp >= before && info.timestamp <= after,
            "out-of-range message_timestamp={raw} must fall back to now, got {:?}",
            info.timestamp
        );
    }
}

#[tokio::test]
async fn pdo_reconstruction_keeps_valid_message_timestamps() {
    let client = setup_reconstruct_client().await;
    let max_valid_secs = wacore::time::Timestamp::MAX_MILLIS / 1000;

    for (raw, expected) in [
        (Some(0), Some(wacore::time::Timestamp::UNIX_EPOCH)),
        (Some(1_700_000_000), wacore::time::from_secs(1_700_000_000)),
        (
            Some(max_valid_secs as u64),
            wacore::time::from_secs(max_valid_secs),
        ),
    ] {
        let mut web_msg = make_web_msg("12025550101@s.whatsapp.net", false, "PDO_TS_OK", None);
        web_msg.message_timestamp = raw;
        let info = client
            .message_info_from_web_message_info(&web_msg)
            .await
            .unwrap();
        assert_eq!(Some(info.timestamp), expected, "raw={raw:?}");
    }

    let web_msg = make_web_msg("12025550101@s.whatsapp.net", false, "PDO_TS_NONE", None);
    let before = wacore::time::now_utc();
    let info = client
        .message_info_from_web_message_info(&web_msg)
        .await
        .unwrap();
    let after = wacore::time::now_utc();
    assert!(info.timestamp >= before && info.timestamp <= after);
}
