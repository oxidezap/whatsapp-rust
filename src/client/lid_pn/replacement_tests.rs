//! Replacement pairs inherit unfinished migration work.

use super::*;
use crate::lid_pn_cache::LearningSource;
use crate::test_utils::create_test_client;

/// A replacement LID inherits the old pair's unfinished
/// migration and, on durable adoption, the durable row's
/// timestamp instead of a fresh wall-clock stamp.
#[tokio::test]
async fn test_record_replacement_inherits_pending_migration() {
    let client = create_test_client().await;
    let phone = "5511900000042";
    let lid_old = "200000000000042";
    let lid_new = "200000000000043";
    let guard = client.lid_pn_cache.lock_mutation().await;
    let _ = client
        .record_lid_pn_in_memory_guarded(lid_old, phone, LearningSource::Other, Some(100), &guard)
        .await;
    client
        .lid_pn_cache
        .set_migration_pending(phone, lid_old, true)
        .await;
    let outcome = client
        .record_lid_pn_in_memory_guarded(lid_new, phone, LearningSource::Usync, Some(200), &guard)
        .await;
    drop(guard);
    assert!(matches!(
        outcome,
        RecordOutcome::Written {
            work: MigrationWork::Full,
            ref entry,
        } if entry.created_at == 200
    ));
    assert_eq!(
        client
            .lid_pn_cache
            .get_current_lid_and_persisted(phone)
            .await
            .map(|(lid, _, pending)| (lid.to_string(), pending)),
        Some((lid_new.to_string(), true))
    );
}
