// Native filesystem fixtures and Tokio test runtime; the separate wasm timer
// harness exercises the portable retry path without pretending to run SQLite VFS.
#![cfg(not(target_family = "wasm"))]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use diesel::prelude::*;
use wacore::store::error::StoreError;
use wacore::store::traits::{Backend, DeviceStore, ProtocolStore, SignalStore};
use whatsapp_rust_sqlite_storage::{
    CommitBarrierHook, SqliteDatabase, SqliteDatabaseConfig, SqliteStore, Synchronous,
};

// Each destructive test owns a new database and its sidecars. No real accounts.
struct Fixture(std::path::PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        Self(std::env::temp_dir().join(format!(
            "wa_database_api_{}_{}.db",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )))
    }
    fn url(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let mut path = self.0.clone().into_os_string();
            path.push(suffix);
            let _ = std::fs::remove_file(path);
        }
    }
}

fn db_err(e: diesel::result::Error) -> StoreError {
    StoreError::Database(Box::new(e))
}

#[derive(QueryableByName)]
struct Settings {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    cache_size: i64,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    synchronous: i64,
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    busy_timeout: i64,
}

async fn settings(db: &SqliteDatabase) -> Settings {
    db.shared()
        .read(|conn| {
            diesel::sql_query("SELECT c.cache_size, s.synchronous, b.timeout AS busy_timeout FROM pragma_cache_size() c, pragma_synchronous() s, pragma_busy_timeout() b")
                .get_result(conn)
                .map_err(db_err)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn single_account_defaults_and_custom_configuration() {
    let fixture = Fixture::new();
    let store = SqliteStore::open(&fixture.url()).await.unwrap();
    assert_eq!(store.device_id(), 1);
    assert!(!store.exists().await.unwrap());
    assert_eq!(store.create().await.unwrap(), 1);
    assert!(store.load().await.unwrap().is_some());
    let defaults = SqliteDatabaseConfig::default();
    assert_eq!(defaults.pool_size, 1);
    assert_eq!(defaults.read_pool_size, 1);
    assert_eq!(defaults.cache_size_kib, 512);
    let actual = settings(&store.database()).await;
    assert_eq!(actual.cache_size, -512);
    assert_eq!(actual.synchronous, 1);
    assert_eq!(actual.busy_timeout, 30_000);

    let fixture = Fixture::new();
    let custom = SqliteDatabaseConfig {
        cache_size_kib: 128,
        synchronous: Synchronous::Full,
        busy_timeout: std::time::Duration::from_millis(75),
        ..Default::default()
    };
    let store = SqliteDatabase::open(&fixture.url(), custom)
        .await
        .unwrap()
        .store(1);
    let actual = settings(&store.database()).await;
    assert_eq!(actual.cache_size, -128);
    assert_eq!(actual.synchronous, 2);
    assert_eq!(actual.busy_timeout, 75);
}

#[tokio::test]
async fn shared_accounts_and_selected_administration() {
    let fixture = Fixture::new();
    let db = SqliteDatabase::open(&fixture.url(), Default::default())
        .await
        .unwrap();
    assert!(db.list_devices().await.unwrap().is_empty());
    let a = db.provision_device(1).await.unwrap();
    let b = db.create_device().await.unwrap();
    let b_id = b.device_id();
    assert_ne!(a.device_id(), b_id);
    // Already provisioned is an error, never an implicit destructive reset.
    assert!(db.provision_device(1).await.is_err());
    assert_eq!(
        db.list_devices()
            .await
            .unwrap()
            .iter()
            .map(|d| d.id)
            .collect::<Vec<_>>(),
        vec![1, b_id]
    );

    for (store, bytes) in [(&a, b"first".as_slice()), (&b, b"second".as_slice())] {
        store.put_session("15550000001.1", bytes).await.unwrap();
        store
            .put_identity(
                "15550000001.1",
                wacore::types::byte_roles::IdentityKeyBytes::from_bytes(
                    [store.device_id() as u8; 32],
                ),
            )
            .await
            .unwrap();
        store
            .put_group_metadata("12000000001@g.us", bytes)
            .await
            .unwrap();
    }
    let reopened = db.store(b_id);
    assert_eq!(
        reopened
            .get_session("15550000001.1")
            .await
            .unwrap()
            .unwrap(),
        b"second".as_slice()
    );
    assert_eq!(
        a.get_session("15550000001.1").await.unwrap().unwrap(),
        b"first".as_slice()
    );
    assert_ne!(
        a.load_identity("15550000001.1").await.unwrap(),
        b.load_identity("15550000001.1").await.unwrap()
    );
    let old_identity = b.load().await.unwrap().unwrap().identity_key.public_key;
    let reset = db.reset_device(b_id).await.unwrap();
    assert_eq!(reset.device_id(), b_id);
    assert_ne!(
        reset.load().await.unwrap().unwrap().identity_key.public_key,
        old_identity
    );
    assert!(reset.get_session("15550000001.1").await.unwrap().is_none());
    assert!(
        reset
            .get_group_metadata("12000000001@g.us")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        reset
            .load_identity("15550000001.1")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        a.get_group_metadata("12000000001@g.us")
            .await
            .unwrap()
            .unwrap(),
        b"first"
    );
    // Existing handles still address the same id after reset (not revoked).
    assert!(b.exists().await.unwrap());
    db.remove_device(b_id).await.unwrap();
    assert!(!b.exists().await.unwrap());
    assert!(a.exists().await.unwrap());
    assert!(
        matches!(db.reset_device(b_id).await, Err(StoreError::DeviceNotFound(id)) if id == b_id)
    );
    assert!(
        matches!(db.remove_device(b_id).await, Err(StoreError::DeviceNotFound(id)) if id == b_id)
    );
    let next = db.create_device().await.unwrap();
    assert!(next.device_id() > b_id);
    assert_eq!(db.list_devices().await.unwrap().len(), 2);
}

#[tokio::test]
async fn memory_uri_and_scope_lifetime() {
    let fixture = Fixture::new();
    let uri = format!("file:{}?mode=memory&cache=shared", fixture.url());
    let db = SqliteDatabase::open(&uri, Default::default())
        .await
        .unwrap();
    let a = db.provision_device(1).await.unwrap();
    let b = db.create_device().await.unwrap();
    a.put_session("15550000001.1", b"memory").await.unwrap();
    assert!(b.get_session("15550000001.1").await.unwrap().is_none());
    let reopened = db.store(1);
    drop(db);
    drop(a);
    assert_eq!(
        reopened
            .get_session("15550000001.1")
            .await
            .unwrap()
            .unwrap(),
        b"memory".as_slice()
    );
    assert!(!fixture.0.exists(), "URI must not become a disk file");
}

#[tokio::test]
async fn pool_reporting_and_barrier_are_not_per_account() {
    let fixture = Fixture::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let hook_calls = calls.clone();
    let barrier: CommitBarrierHook = Arc::new(move || {
        hook_calls.fetch_add(1, Ordering::Relaxed);
        Box::pin(async { Ok(()) })
    });
    let db = SqliteDatabase::open(
        &fixture.url(),
        SqliteDatabaseConfig::default().with_commit_barrier(barrier),
    )
    .await
    .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let a = db.provision_device(1).await.unwrap();
    let b = db.create_device().await.unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    let _ = db.store(99);
    assert!(!db.device_exists(99).await.unwrap());
    assert_eq!(
        calls.load(Ordering::Relaxed),
        3,
        "selection and reads never commit"
    );
    let pool = db.resource_report().await;
    assert!(pool.memory_bytes.unwrap() > 0);
    assert_eq!(a.scoped_resource_report().memory_bytes, Some(0));
    assert_eq!(b.scoped_resource_report().memory_bytes, Some(0));
    assert!(a.scoped_resource_report().pages.is_none());
    assert_eq!(
        DeviceStore::resource_report(&a).await.memory_bytes,
        pool.memory_bytes
    );
    // External consumer: no SqliteDatabase requirement added to Backend.
    fn backend(store: SqliteStore) -> Arc<dyn Backend> {
        Arc::new(store)
    }
    assert!(backend(b).exists().await.unwrap());
}

#[tokio::test]
async fn file_close_reopen_preserves_accounts_and_adapter_rows() {
    let fixture = Fixture::new();
    let db = SqliteDatabase::open(&fixture.url(), Default::default())
        .await
        .unwrap();
    let a = db.provision_device(1).await.unwrap();
    let b = db.create_device().await.unwrap();
    let b_id = b.device_id();
    a.put_session("15550000001.1", b"first").await.unwrap();
    b.put_session("15550000001.1", b"second").await.unwrap();
    let a_identity = a.load().await.unwrap().unwrap().identity_key.public_key;
    let b_identity = b.load().await.unwrap().unwrap().identity_key.public_key;
    let shared = db.shared();
    shared.run(|conn| {
        diesel::sql_query("CREATE TABLE external_adapter (device_id INTEGER PRIMARY KEY REFERENCES device(id) ON DELETE CASCADE, value TEXT NOT NULL)")
            .execute(conn).map_err(db_err)?;
        diesel::sql_query("INSERT INTO external_adapter VALUES (1, 'adapter')")
            .execute(conn).map_err(db_err)?;
        diesel::sql_query("UPDATE device SET pn = '15550000001@s.whatsapp.net', lid = '10000000001@lid', push_name = 'Fixture' WHERE id = 1")
            .execute(conn).map_err(db_err)?;
        Ok(())
    }).await.unwrap();
    drop(shared);
    drop(a);
    drop(b);
    drop(db);

    // A fresh open, not merely another scoped handle on the original pools.
    let db = SqliteDatabase::open(&fixture.url(), Default::default())
        .await
        .unwrap();
    let a = db.store(1);
    let b = db.store(b_id);
    assert_eq!(
        a.get_session("15550000001.1").await.unwrap().unwrap(),
        b"first".as_slice()
    );
    assert_eq!(
        b.get_session("15550000001.1").await.unwrap().unwrap(),
        b"second".as_slice()
    );
    assert_eq!(
        a.load().await.unwrap().unwrap().identity_key.public_key,
        a_identity
    );
    assert_eq!(
        b.load().await.unwrap().unwrap().identity_key.public_key,
        b_identity
    );
    let listed = db.list_devices().await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(
        listed[0].pn.as_ref().unwrap().to_string(),
        "15550000001@s.whatsapp.net"
    );
    assert_eq!(
        listed[0].lid.as_ref().unwrap().to_string(),
        "10000000001@lid"
    );
    assert_eq!(listed[0].push_name, "Fixture");
    #[derive(QueryableByName)]
    struct Row {
        #[diesel(sql_type = diesel::sql_types::Text)]
        value: String,
    }
    let row: Row = db
        .shared()
        .read(|conn| {
            diesel::sql_query("SELECT value FROM external_adapter WHERE device_id = 1")
                .get_result(conn)
                .map_err(db_err)
        })
        .await
        .unwrap();
    assert_eq!(row.value, "adapter");
}

#[tokio::test]
async fn external_adapter_keeps_resources_alive_until_its_last_reference() {
    let fixture = Fixture::new();
    let witness = Arc::new(());
    let weak = Arc::downgrade(&witness);
    let barrier: CommitBarrierHook = Arc::new(move || {
        let _keep_alive = &witness;
        Box::pin(async { Ok(()) })
    });
    let db = SqliteDatabase::open(
        &fixture.url(),
        SqliteDatabaseConfig::default().with_commit_barrier(barrier),
    )
    .await
    .unwrap();
    let store = db.provision_device(1).await.unwrap();
    let adapter = db.shared();
    drop(db);
    assert!(store.exists().await.unwrap());
    drop(store);
    assert!(weak.upgrade().is_some(), "adapter retains the same barrier");
    adapter
        .run(|conn| {
            diesel::sql_query("CREATE TABLE external_adapter (value INTEGER)")
                .execute(conn)
                .map_err(db_err)?;
            Ok(())
        })
        .await
        .unwrap();
    let clone = adapter.clone();
    drop(adapter);
    assert!(weak.upgrade().is_some());
    drop(clone);
    assert!(
        weak.upgrade().is_none(),
        "last adapter releases the barrier"
    );
}

#[tokio::test]
async fn open_errors_preserve_source_chain() {
    let config = SqliteDatabaseConfig::default().with_commit_barrier(Arc::new(|| {
        Box::pin(async { Err(StoreError::Validation("fixture durability failure".into())) })
    }));
    let fixture = Fixture::new();
    let result = SqliteDatabase::open(&fixture.url(), config).await;
    let error = result.err().expect("barrier must reject open");
    let source = std::error::Error::source(&error).unwrap();
    assert!(
        source
            .downcast_ref::<whatsapp_rust_sqlite_storage::CommitBarrierError>()
            .is_some()
    );
    assert!(std::error::Error::source(source).is_some());
}
#[tokio::test]
async fn retirement_intent_survives_reopen_and_purge_clears_it() {
    let fixture = Fixture::new();
    let jid = "120363000000000001@g.us";
    let other = "120363000000000099@g.us";
    let token_a = wacore::types::byte_roles::GroupRetirementToken::from_bytes([0xABu8; 16]);
    let token_b = wacore::types::byte_roles::GroupRetirementToken::from_bytes([0xCDu8; 16]);
    {
        let store_a = SqliteStore::open(&fixture.url()).await.unwrap();
        store_a.create().await.unwrap();
        assert_eq!(store_a.group_retirement_intent(jid).await.unwrap(), None);
        store_a
            .put_group_retirement_intent(jid, &token_a)
            .await
            .unwrap();
        assert_eq!(
            store_a.group_retirement_intent(jid).await.unwrap(),
            Some(token_a)
        );
        assert_eq!(store_a.group_retirement_intent(other).await.unwrap(), None);

        // A second independent handle over the same file and device
        // replaces the intent. The first handle observes the replacement,
        // and its delayed clear with the old token must not delete it.
        let store_b = SqliteStore::open(&fixture.url()).await.unwrap();
        assert_eq!(
            store_b.group_retirement_intent(jid).await.unwrap(),
            Some(token_a)
        );
        store_b
            .put_group_retirement_intent(jid, &token_b)
            .await
            .unwrap();
        assert_eq!(
            store_a.group_retirement_intent(jid).await.unwrap(),
            Some(token_b),
            "the first handle observes the replacement"
        );
        assert!(
            !store_a
                .clear_group_retirement_intent(jid, &token_a)
                .await
                .unwrap(),
            "a delayed stale clear must not delete the newer intent"
        );
        assert_eq!(
            store_b.group_retirement_intent(jid).await.unwrap(),
            Some(token_b)
        );

        store_a.put_group_metadata(jid, b"blob").await.unwrap();
        store_a.delete_group_metadata(jid).await.unwrap();
        assert_eq!(
            store_a.group_retirement_intent(jid).await.unwrap(),
            Some(token_b),
            "deleting the blob must not clear the intent"
        );

        let jid_owned = jid.to_string();
        store_a
            .database()
            .shared()
            .run(move |conn| {
                diesel::sql_query(
                    "UPDATE group_retirement_intents SET token = x'010203' WHERE device_id = 1 AND group_jid = ?1",
                )
                .bind::<diesel::sql_types::Text, _>(&jid_owned)
                .execute(conn)
                .map_err(db_err)?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(
            store_a.group_retirement_intent(jid).await.is_err(),
            "a malformed stored token must be rejected, not defaulted"
        );
        store_a
            .put_group_retirement_intent(jid, &token_b)
            .await
            .unwrap();
    }
    let store = SqliteStore::open(&fixture.url()).await.unwrap();
    assert_eq!(
        store.group_retirement_intent(jid).await.unwrap(),
        Some(token_b),
        "intent survives reopen over the same file"
    );
    assert!(
        store
            .clear_group_retirement_intent(jid, &token_b)
            .await
            .unwrap()
    );
    assert_eq!(store.group_retirement_intent(jid).await.unwrap(), None);
    store
        .put_group_retirement_intent(jid, &token_a)
        .await
        .unwrap();
    let reset = store.database().reset_device(1).await.unwrap();
    assert_eq!(
        reset.group_retirement_intent(jid).await.unwrap(),
        None,
        "account purge clears the intent"
    );
}
