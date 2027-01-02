use super::*;
use wacore::store::lid_pn_changes::{LidPnBatchEntry, LidPnDeltaBuilder, lid_pn_batch};

pub(super) enum LidPnLookupDirection {
    Lid,
    Phone,
}

pub(super) enum LidPnMappingLookup<'a> {
    Lid(&'a str),
    Phone(&'a str),
}

#[inline(never)]
pub(super) fn read_lid_pn_mapping(
    conn: &mut SqliteConnection,
    device_id: i32,
    lookup: LidPnMappingLookup<'_>,
) -> Result<Option<LidPnMappingEntry>> {
    read_lid_pn_mapping_diesel(conn, device_id, lookup).map_err(database_error)
}

pub(super) fn read_lid_pn_mapping_diesel(
    conn: &mut SqliteConnection,
    device_id: i32,
    lookup: LidPnMappingLookup<'_>,
) -> std::result::Result<Option<LidPnMappingEntry>, DieselError> {
    let query = lid_pn_mapping::table
        .filter(lid_pn_mapping::device_id.eq(device_id))
        .select((
            lid_pn_mapping::lid,
            lid_pn_mapping::phone_number,
            lid_pn_mapping::created_at,
            lid_pn_mapping::learning_source,
            lid_pn_mapping::updated_at,
        ));
    let row: Option<(String, String, i64, String, i64)> = match lookup {
        LidPnMappingLookup::Lid(lid) => query.filter(lid_pn_mapping::lid.eq(lid)).first(conn),
        LidPnMappingLookup::Phone(phone) => query
            .filter(lid_pn_mapping::phone_number.eq(phone))
            .order((
                lid_pn_mapping::updated_at.desc(),
                lid_pn_mapping::lid.desc(),
            ))
            .first(conn),
    }
    .optional()?;
    Ok(row.map(
        |(lid, phone_number, created_at, learning_source, updated_at)| LidPnMappingEntry {
            lid,
            phone_number,
            created_at,
            updated_at,
            learning_source,
        },
    ))
}

pub(super) fn put_lid_mappings_tx(
    conn: &mut SqliteConnection,
    device_id: i32,
    entries: &[LidPnMappingEntry],
) -> std::result::Result<LidPnDelta, DieselError> {
    let batch = lid_pn_batch(entries);
    conn.immediate_transaction(|conn| {
        let mut delta = LidPnDeltaBuilder::default();
        for LidPnBatchEntry {
            row: entry,
            created_at,
        } in batch
        {
            let Some((old_phone, old_rank, rival, rival_rank, fallback, fallback_rank)) =
                (crate::upsert_queries::UpsertLidPnMapping {
                    entry,
                    device_id,
                    created_at,
                })
                .get_result::<OwnerRows>(conn)
                .optional()?
            else {
                continue;
            };
            let lid = entry.lid.as_str();
            let old = old_rank.map(|rank| (rank, lid));
            let target = rival_rank.zip(rival.as_deref());
            let old_target =
                old.filter(|_| old_phone.as_deref() == Some(entry.phone_number.as_str()));
            delta.owners(
                entry.phone_number.clone(),
                owner(old_target, target),
                owner(Some((entry.updated_at, lid)), target),
            );
            if let Some(phone) = &old_phone
                && phone != &entry.phone_number
            {
                let rival = fallback_rank.zip(fallback.as_deref());
                delta.owners(phone.clone(), owner(old, rival), fallback);
            }
            delta.write(entry, old_phone);
        }
        Ok(delta.finish())
    })
}

type OwnerRows = (
    Option<String>,
    Option<i64>,
    Option<String>,
    Option<i64>,
    Option<String>,
    Option<i64>,
);

fn owner(left: Option<(i64, &str)>, right: Option<(i64, &str)>) -> Option<String> {
    left.max(right).map(|(_, lid)| lid.to_owned())
}

#[cfg(test)]
mod tests {
    use super::super::tests::create_test_store;
    use super::*;

    fn lid_pn_fixture(lid: &str, phone: &str, rank: i64) -> LidPnMappingEntry {
        LidPnMappingEntry {
            lid: lid.into(),
            phone_number: phone.into(),
            created_at: rank,
            updated_at: rank,
            learning_source: "usync".into(),
        }
    }

    #[tokio::test]
    async fn lid_pn_write_delta_matches_in_memory_on_each_takeover_and_regain() {
        use wacore::store::InMemoryBackend;
        use wacore::types::events::{
            LidPnMappingChangeKind, LidPnPhoneOwnership, LidPnPreviousOwner,
        };

        let sqlite = create_test_store().await;
        sqlite.create().await.unwrap();
        let memory = InMemoryBackend::new();
        let first = lid_pn_fixture("1001", "12025550101", 1);
        let second = lid_pn_fixture("1002", "12025550101", 1);
        let moved = lid_pn_fixture("1002", "12025550102", 2);
        let third = lid_pn_fixture("1003", "12025550103", 1);

        let seed = [second.clone(), first.clone()];
        let changes = sqlite.put_lid_mappings(&seed).await.unwrap();
        assert_eq!(changes, memory.put_lid_mappings(&seed).await.unwrap());
        assert!(matches!(
            &changes.changes()[0].kind,
            LidPnMappingChangeKind::Learned {
                ownership: LidPnPhoneOwnership::Owner {
                    previous_owner: LidPnPreviousOwner::Unclaimed,
                },
                ..
            }
        ));
        assert!(matches!(
            &changes.changes()[1].kind,
            LidPnMappingChangeKind::Learned {
                ownership: LidPnPhoneOwnership::Historical { current_owner_lid },
                ..
            } if current_owner_lid == &Jid::lid(&*second.lid)
        ));

        for expected_changes in [3, 2] {
            let batch = [second.clone(), third.clone(), moved.clone()];
            let changes = sqlite.put_lid_mappings(&batch).await.unwrap();
            assert_eq!(changes, memory.put_lid_mappings(&batch).await.unwrap());
            assert_eq!(changes.changes().len(), expected_changes);
            let changed = &changes.changes()[changes.changes().len() - 2];
            assert_eq!(changed.lid, Jid::lid(&*moved.lid));
            assert_eq!(
                changed.previous_phone(),
                Some(&Jid::pn(&*first.phone_number))
            );
            assert!(matches!(
                &changes.changes().last().unwrap().kind,
                LidPnMappingChangeKind::Regained { previous_lid }
                    if previous_lid == &Jid::lid(&*second.lid)
            ));

            let replay = [third.clone(), second.clone(), moved.clone()];
            assert!(sqlite.put_lid_mappings(&replay).await.unwrap().is_empty());
            assert!(memory.put_lid_mappings(&replay).await.unwrap().is_empty());

            let changes = sqlite.put_lid_mapping(&second).await.unwrap();
            assert_eq!(changes, memory.put_lid_mapping(&second).await.unwrap());
            assert_eq!(changes.changes().len(), 1);
            assert_eq!(
                changes.changes()[0].previous_lid(),
                Some(&Jid::lid(&*first.lid))
            );
        }
    }

    #[tokio::test]
    async fn lid_pn_write_delta_uses_one_statement_per_distinct_lid_and_rolls_back() {
        use diesel::connection::{InstrumentationEvent, SimpleConnection};
        use std::sync::Mutex;

        let store = create_test_store().await;
        store.create().await.unwrap();
        let first = lid_pn_fixture("1001", "12025550101", 1);
        let second = lid_pn_fixture("1002", "12025550101", 2);
        let statements = Arc::new(Mutex::new(Vec::new()));
        {
            let mut conn = store.pool.get().unwrap();
            conn.batch_execute(
                "CREATE TRIGGER test_lid_pn_fail BEFORE INSERT ON lid_pn_mapping
                  WHEN NEW.lid = '1002' BEGIN SELECT RAISE(ABORT, 'test'); END",
            )
            .unwrap();
            let observed = statements.clone();
            conn.set_instrumentation(move |event: InstrumentationEvent<'_>| {
                if let InstrumentationEvent::StartQuery { query, .. } = event {
                    observed.lock().unwrap().push(query.to_string());
                }
            });
        }
        let batch = [first.clone(), first.clone(), second.clone()];
        assert!(store.put_lid_mappings(&batch).await.is_err());
        assert!(store.get_all_lid_mappings().await.unwrap().is_empty());
        {
            let mut conn = store.pool.get().unwrap();
            conn.batch_execute(
                "DROP TRIGGER test_lid_pn_fail;
                 CREATE TRIGGER test_lid_pn_no_rewrite BEFORE UPDATE ON lid_pn_mapping
                  BEGIN SELECT RAISE(ABORT, 'unexpected rewrite'); END",
            )
            .unwrap();
        }
        for expected_changes in [2, 0] {
            statements.lock().unwrap().clear();
            let delta = store.put_lid_mappings(&batch).await.unwrap();
            assert_eq!(delta.changes().len(), expected_changes);
            let statements = statements.lock().unwrap();
            let data_statements: Vec<_> = statements
                .iter()
                .filter(|sql| sql.contains("lid_pn_mapping"))
                .collect();
            assert_eq!(data_statements.len(), 2, "{statements:?}");
            assert!(
                data_statements
                    .iter()
                    .all(|sql| sql.starts_with("WITH incoming"))
            );
        }
    }
}
