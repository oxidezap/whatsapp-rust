use super::*;
use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use diesel::sqlite::SqliteConnection;

#[test]
fn test_upsert_session_sql_invariance() {
    let q1 = UpsertSession {
        address: "1234@s.whatsapp.net",
        record: b"record1",
        device_id: 0,
    };
    let q2 = UpsertSession {
        address: "5678@s.whatsapp.net",
        record: b"record2_longer_than_before",
        device_id: 1,
    };
    let s1 = diesel::debug_query::<Sqlite, _>(&q1).to_string();
    let s2 = diesel::debug_query::<Sqlite, _>(&q2).to_string();
    let sql1 = s1.split(" -- binds:").next().unwrap();
    let sql2 = s2.split(" -- binds:").next().unwrap();
    assert_eq!(sql1, sql2);
    assert_eq!(
        sql1,
        "INSERT INTO \"sessions\" (\"address\", \"record\", \"device_id\") VALUES (?, ?, ?) \
         ON CONFLICT (\"address\", \"device_id\") DO UPDATE SET \"record\" = excluded.\"record\""
    );
}

#[test]
fn test_upsert_identity_sql_invariance() {
    let q1 = UpsertIdentity {
        address: "user1",
        key: b"key1",
        device_id: 0,
    };
    let q2 = UpsertIdentity {
        address: "user2",
        key: b"key2",
        device_id: 2,
    };
    let s1 = diesel::debug_query::<Sqlite, _>(&q1).to_string();
    let s2 = diesel::debug_query::<Sqlite, _>(&q2).to_string();
    let sql1 = s1.split(" -- binds:").next().unwrap();
    let sql2 = s2.split(" -- binds:").next().unwrap();
    assert_eq!(sql1, sql2);
    assert_eq!(
        sql1,
        "INSERT INTO \"identities\" (\"address\", \"key\", \"device_id\") VALUES (?, ?, ?) \
         ON CONFLICT (\"address\", \"device_id\") DO UPDATE SET \"key\" = excluded.\"key\""
    );
}

#[test]
fn test_upsert_sender_key_sql_invariance() {
    let q1 = UpsertSenderKey {
        address: "group1",
        record: b"sk1",
        device_id: 0,
    };
    let q2 = UpsertSenderKey {
        address: "group2",
        record: b"sk2",
        device_id: 3,
    };
    let s1 = diesel::debug_query::<Sqlite, _>(&q1).to_string();
    let s2 = diesel::debug_query::<Sqlite, _>(&q2).to_string();
    let sql1 = s1.split(" -- binds:").next().unwrap();
    let sql2 = s2.split(" -- binds:").next().unwrap();
    assert_eq!(sql1, sql2);
    assert_eq!(
        sql1,
        "INSERT INTO \"sender_keys\" (\"address\", \"record\", \"device_id\") VALUES (?, ?, ?) \
         ON CONFLICT (\"address\", \"device_id\") DO UPDATE SET \"record\" = excluded.\"record\""
    );
}

#[test]
fn test_upsert_device_registry_sql_invariance_some_and_none() {
    let q_some = UpsertDeviceRegistryTyped {
        user_id: "user1",
        devices_json: "{}",
        timestamp: 100,
        phash: Some("phash1"),
        device_id: 0,
        updated_at: 200,
        raw_id: Some(42),
        adv_account_type: Some(1),
    };
    let q_none = UpsertDeviceRegistryTyped {
        user_id: "user2",
        devices_json: "[]",
        timestamp: 101,
        phash: None,
        device_id: 1,
        updated_at: 201,
        raw_id: None,
        adv_account_type: None,
    };

    let s_some = diesel::debug_query::<Sqlite, _>(&q_some).to_string();
    let s_none = diesel::debug_query::<Sqlite, _>(&q_none).to_string();
    let sql_template_some = s_some.split(" -- binds:").next().unwrap();
    let sql_template_none = s_none.split(" -- binds:").next().unwrap();
    assert_eq!(sql_template_some, sql_template_none);
    let preserve = UpsertDeviceRegistryPreserve {
        user_id: "user9",
        devices_json: "{}",
        timestamp: 102,
        phash: None,
        device_id: 2,
        updated_at: 202,
        raw_id: None,
    };
    let preserve_sql = diesel::debug_query::<Sqlite, _>(&preserve).to_string();
    let preserve_template = preserve_sql.split(" -- binds:").next().unwrap();
    assert_eq!(
        preserve_template,
        "INSERT INTO \"device_registry\" (\"user_id\", \"devices_json\", \"timestamp\", \"phash\", \
         \"device_id\", \"updated_at\", \"raw_id\") VALUES (?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (\"user_id\", \"device_id\") DO UPDATE SET \
         \"devices_json\" = excluded.\"devices_json\", \"timestamp\" = excluded.\"timestamp\", \
         \"phash\" = excluded.\"phash\", \"updated_at\" = excluded.\"updated_at\", \
         \"raw_id\" = excluded.\"raw_id\" \
         WHERE devices_json IS NOT excluded.devices_json OR timestamp IS NOT excluded.timestamp \
         OR phash IS NOT excluded.phash OR raw_id IS NOT excluded.raw_id RETURNING adv_account_type"
    );
    assert_eq!(
        sql_template_some,
        "INSERT INTO \"device_registry\" (\
         \"user_id\", \"devices_json\", \"timestamp\", \"phash\", \"device_id\", \"updated_at\", \"raw_id\", \"adv_account_type\"\
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (\"user_id\", \"device_id\") DO UPDATE SET \
         \"devices_json\" = excluded.\"devices_json\", \
         \"timestamp\" = excluded.\"timestamp\", \
         \"phash\" = excluded.\"phash\", \
         \"updated_at\" = excluded.\"updated_at\", \
         \"raw_id\" = excluded.\"raw_id\", \
         \"adv_account_type\" = excluded.\"adv_account_type\" \
         WHERE devices_json IS NOT excluded.devices_json OR timestamp IS NOT excluded.timestamp \
         OR phash IS NOT excluded.phash OR raw_id IS NOT excluded.raw_id \
         OR adv_account_type IS NOT excluded.adv_account_type RETURNING adv_account_type"
    );
}

#[test]
fn test_static_query_ids_unique() {
    use std::any::TypeId;
    let ids = [
        TypeId::of::<<UpsertSession as QueryId>::QueryId>(),
        TypeId::of::<<UpsertIdentity as QueryId>::QueryId>(),
        TypeId::of::<<UpsertSenderKey as QueryId>::QueryId>(),
        TypeId::of::<<UpsertDeviceRegistryTyped as QueryId>::QueryId>(),
        TypeId::of::<<UpsertDeviceRegistryPreserve as QueryId>::QueryId>(),
        TypeId::of::<<UpsertPrekey as QueryId>::QueryId>(),
        TypeId::of::<<UpsertMsgSecret as QueryId>::QueryId>(),
    ];
    for (i, id) in ids.iter().enumerate() {
        for other in &ids[i + 1..] {
            assert_ne!(id, other);
        }
    }

    const { assert!(<UpsertSession as QueryId>::HAS_STATIC_QUERY_ID) };
    const { assert!(<UpsertIdentity as QueryId>::HAS_STATIC_QUERY_ID) };
    const { assert!(<UpsertSenderKey as QueryId>::HAS_STATIC_QUERY_ID) };
    const { assert!(<UpsertDeviceRegistryTyped as QueryId>::HAS_STATIC_QUERY_ID) };
    const { assert!(<UpsertPrekey as QueryId>::HAS_STATIC_QUERY_ID) };
    const { assert!(<UpsertMsgSecret as QueryId>::HAS_STATIC_QUERY_ID) };
}

#[test]
fn test_diesel_upsert_execution_and_cache_reuse() {
    let mut conn = SqliteConnection::establish(":memory:").expect("in-memory db");
    conn.batch_execute(
        "CREATE TABLE sessions (
            address TEXT NOT NULL,
            record BLOB NOT NULL,
            device_id INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (address, device_id)
        );",
    )
    .expect("create table");

    // First execution - prepares and caches
    let rows1 = UpsertSession {
        address: "user@s.whatsapp.net",
        record: b"initial_session",
        device_id: 0,
    }
    .execute(&mut conn)
    .expect("execute 1");
    assert_eq!(rows1, 1);

    // Second execution - reuses cached prepared statement, updates row
    let rows2 = UpsertSession {
        address: "user@s.whatsapp.net",
        record: b"updated_session",
        device_id: 0,
    }
    .execute(&mut conn)
    .expect("execute 2");
    assert_eq!(rows2, 1);

    // Third execution - different device_id, inserts new row
    let rows3 = UpsertSession {
        address: "user@s.whatsapp.net",
        record: b"device_1_session",
        device_id: 1,
    }
    .execute(&mut conn)
    .expect("execute 3");
    assert_eq!(rows3, 1);

    // Verify data
    use diesel::dsl::sql;
    let count: i64 = diesel::select(sql::<BigInt>("count(*) FROM sessions"))
        .get_result(&mut conn)
        .expect("count");
    assert_eq!(count, 2);
}

#[test]
fn test_device_registry_null_transitions() {
    let mut conn = SqliteConnection::establish(":memory:").expect("in-memory db");
    conn.batch_execute(
        "CREATE TABLE device_registry (
            user_id TEXT NOT NULL,
            devices_json TEXT NOT NULL,
            timestamp INTEGER NOT NULL,
            phash TEXT,
            device_id INTEGER NOT NULL DEFAULT 0,
            updated_at INTEGER NOT NULL,
            raw_id INTEGER,
            adv_account_type INTEGER,
            PRIMARY KEY (user_id, device_id)
        );",
    )
    .expect("create table");

    // 1. Insert with Some(phash), Some(raw_id) and adv_account_type E2EE (0)
    UpsertDeviceRegistryTyped {
        user_id: "user1",
        devices_json: "[1,2]",
        timestamp: 100,
        phash: Some("phash_v1"),
        device_id: 0,
        updated_at: 1000,
        raw_id: Some(777),
        adv_account_type: Some(0),
    }
    .execute(&mut conn)
    .expect("insert");

    #[derive(QueryableByName, Debug, PartialEq)]
    struct RegistryRow {
        #[diesel(sql_type = Text)]
        devices_json: String,
        #[diesel(sql_type = Nullable<Text>)]
        phash: Option<String>,
        #[diesel(sql_type = Nullable<Integer>)]
        raw_id: Option<i32>,
        #[diesel(sql_type = Nullable<Integer>)]
        adv_account_type: Option<i32>,
    }

    let row: RegistryRow = diesel::sql_query(
        "SELECT devices_json, phash, raw_id, adv_account_type FROM device_registry WHERE user_id = 'user1'",
    )
    .get_result(&mut conn)
    .expect("read 1");
    assert_eq!(row.phash.as_deref(), Some("phash_v1"));
    assert_eq!(row.raw_id, Some(777));
    assert_eq!(row.adv_account_type, Some(0));

    // 2. Typed update with None writes NULL for every optional
    // field, including the account type (the Clear shape).
    UpsertDeviceRegistryTyped {
        user_id: "user1",
        devices_json: "[1,2,3]",
        timestamp: 200,
        phash: None,
        device_id: 0,
        updated_at: 2000,
        raw_id: None,
        adv_account_type: None,
    }
    .execute(&mut conn)
    .expect("update to None");

    let row2: RegistryRow = diesel::sql_query(
        "SELECT devices_json, phash, raw_id, adv_account_type FROM device_registry WHERE user_id = 'user1'",
    )
    .get_result(&mut conn)
    .expect("read 2");
    assert_eq!(row2.devices_json, "[1,2,3]");
    assert_eq!(row2.phash, None);
    assert_eq!(row2.raw_id, None);
    assert_eq!(row2.adv_account_type, None);

    // 3. A Some adv_account_type overwrites the cleared value.
    UpsertDeviceRegistryTyped {
        user_id: "user1",
        devices_json: "[1]",
        timestamp: 300,
        phash: Some("phash_v2"),
        device_id: 0,
        updated_at: 3000,
        raw_id: None,
        adv_account_type: Some(2),
    }
    .execute(&mut conn)
    .expect("update to Some/None");

    let row3: RegistryRow = diesel::sql_query(
        "SELECT devices_json, phash, raw_id, adv_account_type FROM device_registry WHERE user_id = 'user1'",
    )
    .get_result(&mut conn)
    .expect("read 3");
    assert_eq!(row3.phash.as_deref(), Some("phash_v2"));
    assert_eq!(row3.raw_id, None);
    assert_eq!(row3.adv_account_type, Some(2));

    // 4. The preserve shape updates the roster and leaves the
    // stored account type untouched by omission.
    UpsertDeviceRegistryPreserve {
        user_id: "user1",
        devices_json: "[9,9]",
        timestamp: 400,
        phash: None,
        device_id: 0,
        updated_at: 4000,
        raw_id: None,
    }
    .execute(&mut conn)
    .expect("preserve update");

    let row4: RegistryRow = diesel::sql_query(
        "SELECT devices_json, phash, raw_id, adv_account_type FROM device_registry WHERE user_id = 'user1'",
    )
    .get_result(&mut conn)
    .expect("read 4");
    assert_eq!(row4.devices_json, "[9,9]");
    assert_eq!(row4.adv_account_type, Some(2));
}

#[test]
fn test_batch_rollback_leaves_connection_clean_for_reuse() {
    let mut conn = SqliteConnection::establish(":memory:").expect("in-memory db");
    conn.batch_execute(
        "CREATE TABLE sessions (
            address TEXT NOT NULL,
            record BLOB NOT NULL,
            device_id INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (address, device_id)
        );",
    )
    .expect("create table");

    // Seed 1 row
    UpsertSession {
        address: "user1",
        record: b"initial",
        device_id: 0,
    }
    .execute(&mut conn)
    .expect("initial seed");

    // Execute a transaction that aborts
    let result: Result<(), diesel::result::Error> = conn.transaction(|conn| {
        UpsertSession {
            address: "user2",
            record: b"rec2",
            device_id: 0,
        }
        .execute(conn)?;

        // Simulating mid-batch abort
        Err(diesel::result::Error::RollbackTransaction)
    });
    assert!(result.is_err());

    // Verify user2 was NOT committed
    let count: i64 = diesel::select(diesel::dsl::sql::<BigInt>("count(*) FROM sessions"))
        .get_result(&mut conn)
        .expect("count");
    assert_eq!(count, 1);

    // Connection statement cache is still healthy and prepared statement can be reused immediately
    UpsertSession {
        address: "user1",
        record: b"updated_after_rollback",
        device_id: 0,
    }
    .execute(&mut conn)
    .expect("reuse after rollback");

    #[derive(QueryableByName)]
    struct RecordRow {
        #[diesel(sql_type = Binary)]
        record: Vec<u8>,
    }
    let row: RecordRow = diesel::sql_query("SELECT record FROM sessions WHERE address = 'user1'")
        .get_result(&mut conn)
        .expect("query");
    assert_eq!(row.record, b"updated_after_rollback");
}

#[test]
fn every_upsert_is_cached_once_per_connection_and_survives_statement_error() {
    use diesel::connection::InstrumentationEvent;
    use std::sync::{Arc, Mutex};

    for _ in 0..2 {
        let mut conn = SqliteConnection::establish(":memory:").unwrap();
        conn.batch_execute(
            "CREATE TABLE sessions (address TEXT, record BLOB CHECK(length(record) > 0), device_id INTEGER, PRIMARY KEY(address, device_id));
             CREATE TABLE identities (address TEXT, key BLOB, device_id INTEGER, PRIMARY KEY(address, device_id));
             CREATE TABLE sender_keys (address TEXT, record BLOB, device_id INTEGER, PRIMARY KEY(address, device_id));
             CREATE TABLE sender_key_devices (group_jid TEXT, device_jid TEXT, has_key INTEGER, device_id INTEGER, updated_at INTEGER, PRIMARY KEY(group_jid, device_jid, device_id));
             CREATE TABLE device_registry (user_id TEXT, devices_json TEXT, timestamp INTEGER, phash TEXT, device_id INTEGER, updated_at INTEGER, raw_id INTEGER, adv_account_type INTEGER, PRIMARY KEY(user_id, device_id));"
        ).unwrap();
        let cached = Arc::new(Mutex::new(Vec::<String>::new()));
        let events = Arc::clone(&cached);
        conn.set_instrumentation(move |event: InstrumentationEvent<'_>| {
            if let InstrumentationEvent::CacheQuery { sql, .. } = event {
                events.lock().unwrap().push(sql.to_owned());
            }
        });

        for turn in 0..4 {
            for device_id in 0..2 {
                UpsertSession {
                    address: "fictional",
                    record: &[turn + 1],
                    device_id,
                }
                .execute(&mut conn)
                .unwrap();
                UpsertIdentity {
                    address: "fictional",
                    key: &[turn + 2; 32],
                    device_id,
                }
                .execute(&mut conn)
                .unwrap();
                UpsertSenderKey {
                    address: "fictional",
                    record: &[turn + 3],
                    device_id,
                }
                .execute(&mut conn)
                .unwrap();
                UpsertSenderKeyStatus {
                    group_jid: "fixture@g.us",
                    device_jid: "15550000000:1@lid",
                    has_key: i32::from(turn % 2),
                    device_id,
                    updated_at: i64::from(turn),
                }
                .execute(&mut conn)
                .unwrap();
                UpsertDeviceRegistryTyped {
                    user_id: "fictional",
                    devices_json: "[]",
                    timestamp: i64::from(turn),
                    phash: (turn % 2 == 0).then_some("hash"),
                    device_id,
                    updated_at: i32::from(turn),
                    raw_id: (turn % 2 != 0).then_some(7),
                    adv_account_type: (turn % 2 == 0).then_some(1),
                }
                .execute(&mut conn)
                .unwrap();
            }
        }
        let queries = cached.lock().unwrap().clone();
        assert_eq!(
            queries.len(),
            5,
            "exactly one cache insertion per query shape"
        );
        for table in ["sessions", "identities", "sender_keys", "device_registry"] {
            assert_eq!(
                queries
                    .iter()
                    .filter(|sql| sql.starts_with(&format!("INSERT INTO \"{table}\"")))
                    .count(),
                1
            );
        }
        assert_eq!(
            queries
                .iter()
                .filter(|sql| sql.starts_with("INSERT INTO sender_key_devices "))
                .count(),
            1
        );

        let failed: QueryResult<()> = conn.transaction(|conn| {
            UpsertSession {
                address: "rolled-back",
                record: b"valid",
                device_id: 0,
            }
            .execute(conn)?;
            UpsertSession {
                address: "invalid",
                record: b"",
                device_id: 0,
            }
            .execute(conn)?;
            Ok(())
        });
        assert!(matches!(
            failed,
            Err(diesel::result::Error::DatabaseError(..))
        ));
        UpsertSession {
            address: "fictional",
            record: b"after-error",
            device_id: 0,
        }
        .execute(&mut conn)
        .unwrap();
        assert_eq!(
            cached.lock().unwrap().len(),
            5,
            "failed execution must not evict/reprepare the statement"
        );

        #[derive(QueryableByName)]
        struct Row {
            #[diesel(sql_type = Text)]
            address: String,
            #[diesel(sql_type = Binary)]
            record: Vec<u8>,
            #[diesel(sql_type = Integer)]
            device_id: i32,
        }
        let rows =
            diesel::sql_query("SELECT address, record, device_id FROM sessions ORDER BY device_id")
                .load::<Row>(&mut conn)
                .unwrap();
        assert_eq!(
            rows.len(),
            2,
            "the failed transaction must leave no partial rows"
        );
        assert!(rows.iter().all(|r| r.address == "fictional"));
        assert_eq!(
            (rows[0].device_id, rows[0].record.as_slice()),
            (0, b"after-error".as_slice())
        );
        assert_eq!(
            (rows[1].device_id, rows[1].record.as_slice()),
            (1, [4].as_slice())
        );
    }
}
