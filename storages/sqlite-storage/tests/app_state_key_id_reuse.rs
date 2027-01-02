#![cfg(not(target_family = "wasm"))]
//! A key shared under an id that already holds a different one must not lose the
//! earlier key: live app-state records may still be sealed with it.
#[path = "support/storage_fixture.rs"]
mod fixture;

use wacore::store::InMemoryBackend;
use wacore::store::traits::{AppStateSyncKey, AppSyncStore};
use wacore::types::byte_roles::{AppStateKeyData, AppStateKeyId};
use whatsapp_rust_sqlite_storage::SqliteDatabase;

fn key(seed: u8) -> AppStateSyncKey {
    AppStateSyncKey {
        key_data: AppStateKeyData::from_vec(vec![seed; 32]),
        timestamp: seed.into(),
        ..Default::default()
    }
}

fn id(name: &str) -> AppStateKeyId {
    AppStateKeyId::from_vec(name.into())
}

/// The seeds held under `key_id`: the current key's, then the replaced ones'.
async fn held(store: &dyn AppSyncStore, key_id: &AppStateKeyId) -> Vec<u8> {
    let current = store.get_sync_key(key_id).await.unwrap();
    let replaced = store.get_replaced_sync_keys(key_id).await.unwrap();
    let keys = current.iter().chain(&replaced);
    keys.map(|key| key.key_data.as_slice()[0]).collect()
}

async fn replaced_keys_are_kept(store: &dyn AppSyncStore) {
    let reused = id("reused");
    assert!(held(store, &reused).await.is_empty());
    for (stored, expected) in [
        (1, &[1][..]),
        (1, &[1]),
        (2, &[2, 1]),
        // Sharing a replaced key again makes it current and loses nothing.
        (1, &[1, 2]),
        (3, &[3, 1, 2]),
        (4, &[4, 3, 1, 2]),
        // Bounded, letting the longest replaced one go.
        (5, &[5, 4, 3, 1]),
    ] {
        store.set_sync_key(&reused, key(stored)).await.unwrap();
        assert_eq!(held(store, &reused).await, expected, "after key {stored}");
    }

    let other = id("other");
    store.set_sync_key(&other, key(9)).await.unwrap();
    assert_eq!(held(store, &other).await, [9]);
    assert_eq!(held(store, &reused).await, [5, 4, 3, 1]);
}

#[tokio::test]
async fn in_memory_store_keeps_replaced_keys() {
    replaced_keys_are_kept(&InMemoryBackend::new()).await;
}

#[tokio::test]
async fn sqlite_store_keeps_replaced_keys_across_a_reopen() {
    let fixture = fixture::Fixture::new();
    {
        let db = SqliteDatabase::open(&fixture.url(), Default::default())
            .await
            .unwrap();
        replaced_keys_are_kept(&db.provision_device(1).await.unwrap()).await;
    }
    let db = SqliteDatabase::open(&fixture.url(), Default::default())
        .await
        .unwrap();
    assert_eq!(held(&db.store(1), &id("reused")).await, [5, 4, 3, 1]);
}
