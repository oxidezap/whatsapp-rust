use wacore::appstate::patch_decode::WAPatchName;
use wacore::sync_engine::app_state::BatchedSyncOutcome;

#[test]
fn five_field_outcome_constructs_and_matches_exhaustively() {
    let outcome = BatchedSyncOutcome {
        synced: vec![WAPatchName::Regular],
        fatal: vec![WAPatchName::CriticalBlock],
        retryable: vec![WAPatchName::RegularHigh],
        skipped: vec![WAPatchName::RegularLow],
        reached_server: true,
    };
    let BatchedSyncOutcome {
        synced,
        fatal,
        retryable,
        skipped,
        reached_server,
    } = outcome;
    assert_eq!(synced, vec![WAPatchName::Regular]);
    assert_eq!(fatal, vec![WAPatchName::CriticalBlock]);
    assert_eq!(retryable, vec![WAPatchName::RegularHigh]);
    assert_eq!(skipped, vec![WAPatchName::RegularLow]);
    assert!(reached_server);
}
