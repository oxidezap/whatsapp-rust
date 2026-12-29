use super::*;
use crate::lid_pn_cache::LearningSource;
use crate::test_utils::create_test_client;

#[tokio::test]
async fn test_record_replacement_inherits_pending_migration() {
    let client = create_test_client().await;
    let phone = "5511900000042";
    let lid_old = "200000000000042";
    let lid_new = "200000000000043";
    let guard = client.lid_pn_cache.lock_mutation().await;
    let _ = client
        .record_lid_pn_in_memory_guarded(
            lid_old,
            phone,
            LearningSource::Other,
            LearnKind::Fresh,
            &guard,
        )
        .await;
    client
        .lid_pn_cache
        .set_migration_pending(phone, lid_old, true)
        .await;
    let outcome = client
        .record_lid_pn_in_memory_guarded(
            lid_new,
            phone,
            LearningSource::Usync,
            LearnKind::Fresh,
            &guard,
        )
        .await;
    drop(guard);
    assert!(matches!(
        outcome,
        RecordOutcome::Written {
            work: MigrationWork::Full,
            ref entry,
        } if entry.lid.as_ref() == lid_new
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
