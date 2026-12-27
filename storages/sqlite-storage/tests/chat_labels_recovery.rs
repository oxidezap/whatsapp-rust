#![cfg(not(target_family = "wasm"))]
#[path = "support/storage_fixture.rs"]
mod fixture;

use diesel::RunQueryDsl;
use diesel::connection::SimpleConnection;
use wacore::appstate::{hash::HashState, processor::AppStateMutationMAC};
use wacore::store::{error::StoreError, traits::AppSyncStore};
use wacore::types::labels::{
    ChatLabel, ChatLabelMembership, ChatLabelsSyncState, LabelCommit, LabelMutationOp,
};
use wacore_binary::Jid;
use whatsapp_rust_sqlite_storage::SqliteDatabase;

fn custom_label(id: &str, name: &str, order_index: Option<i32>) -> ChatLabel {
    let mut label = ChatLabel::new(id, name);
    label.list_type = Some(5);
    label.order_index = order_index;
    label
}

fn membership(label_id: &str, chat: &str) -> ChatLabelMembership {
    ChatLabelMembership::new(label_id, chat.parse::<Jid>().unwrap())
}

#[tokio::test]
async fn empty_label_snapshot_needs_no_projection_tables() {
    #[derive(diesel::QueryableByName)]
    struct TableCount {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        n: i64,
    }

    let fixture = fixture::Fixture::new();
    let db = SqliteDatabase::open(&fixture.url(), Default::default())
        .await
        .unwrap();
    let store = db.provision_device(1).await.unwrap();
    store
        .commit_snapshot_with_labels(
            "regular",
            HashState {
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            },
            &[],
            Some(LabelCommit {
                replace: true,
                ops: &[],
            }),
        )
        .await
        .unwrap();
    assert!(store.read_chat_labels().await.unwrap().is_complete_empty());

    let count = db
        .shared()
        .read(|conn| {
            diesel::sql_query(
                "SELECT count(*) AS n FROM sqlite_schema WHERE name = 'chat_label_entries'",
            )
            .get_result::<TableCount>(conn)
            .map(|row| row.n)
            .map_err(|e| StoreError::Database(Box::new(e)))
        })
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn label_migration_down_and_up_preserves_collection_version() {
    let fixture = fixture::Fixture::new();
    let db = SqliteDatabase::open(&fixture.url(), Default::default())
        .await
        .unwrap();
    let store = db.provision_device(1).await.unwrap();
    store
        .set_version(
            "regular",
            HashState {
                version: 7,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    db.shared()
        .run(|conn| {
            conn.batch_execute(include_str!(
                "../migrations/2026-11-29-000000_add_chat_labels/down.sql"
            ))
            .and_then(|()| {
                conn.batch_execute(include_str!(
                    "../migrations/2026-11-29-000000_add_chat_labels/up.sql"
                ))
            })
            .map_err(|e| StoreError::Database(Box::new(e)))
        })
        .await
        .unwrap();
    assert_eq!(
        store.get_version("regular").await.unwrap().unwrap().version,
        7
    );
    assert_eq!(
        store.read_chat_labels().await.unwrap().sync_state,
        ChatLabelsSyncState::Uninitialized
    );
}

#[tokio::test]
async fn incomplete_label_metadata_invalidates_projection() {
    let fixture = fixture::Fixture::new();
    let db = SqliteDatabase::open(&fixture.url(), Default::default())
        .await
        .unwrap();
    let store = db.provision_device(1).await.unwrap();
    let ops = [LabelMutationOp::UpsertLabel(custom_label("1", "Old", None))];
    store
        .commit_snapshot_with_labels(
            "regular",
            HashState {
                version: 1,
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            },
            &[],
            Some(LabelCommit {
                replace: true,
                ops: &ops,
            }),
        )
        .await
        .unwrap();
    db.shared()
        .run(|conn| {
            conn.batch_execute(
                "UPDATE app_state_versions SET label_flags = NULL WHERE name = 'regular'",
            )
            .map_err(|e| StoreError::Database(Box::new(e)))
        })
        .await
        .unwrap();
    assert_eq!(
        store.read_chat_labels().await.unwrap().sync_state,
        ChatLabelsSyncState::Uninitialized
    );
    store
        .commit_patch_with_labels(
            "regular",
            HashState {
                version: 2,
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            },
            &[],
            &[],
            Some(LabelCommit {
                replace: false,
                ops: &[],
            }),
        )
        .await
        .unwrap();
    let view = store.read_chat_labels().await.unwrap();
    assert_eq!(view.sync_state, ChatLabelsSyncState::Uninitialized);
    assert!(view.labels.is_empty());
    #[derive(diesel::QueryableByName)]
    struct RowCount {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        count: i64,
    }
    let count = db
        .shared()
        .run(|conn| {
            diesel::sql_query(
                "SELECT COUNT(*) AS count FROM chat_label_entries WHERE device_id = 1",
            )
            .get_result::<RowCount>(conn)
            .map(|row| row.count)
            .map_err(|e| StoreError::Database(Box::new(e)))
        })
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn label_metadata_failure_rolls_back_snapshot_and_version() {
    let fixture = fixture::Fixture::new();
    let db = SqliteDatabase::open(&fixture.url(), Default::default())
        .await
        .unwrap();
    let store = db.provision_device(1).await.unwrap();
    let label = [LabelMutationOp::UpsertLabel(custom_label("1", "Old", None))];
    store
        .commit_snapshot_with_labels(
            "regular",
            HashState {
                version: 1,
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            },
            &[],
            Some(LabelCommit {
                replace: true,
                ops: &label,
            }),
        )
        .await
        .unwrap();
    db.shared().run(|conn| {
        conn.batch_execute("CREATE TRIGGER fail_label_metadata BEFORE UPDATE OF label_version ON app_state_versions BEGIN SELECT RAISE(ABORT, 'synthetic metadata failure'); END;")
            .map_err(|e| StoreError::Database(Box::new(e)))
    }).await.unwrap();
    let new_label = [LabelMutationOp::UpsertLabel(custom_label("2", "New", None))];
    let err = store
        .commit_snapshot_with_labels(
            "regular",
            HashState {
                version: 2,
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            },
            &[],
            Some(LabelCommit {
                replace: true,
                ops: &new_label,
            }),
        )
        .await
        .unwrap_err();
    assert!(
        std::error::Error::source(&err)
            .unwrap()
            .to_string()
            .contains("synthetic metadata failure")
    );
    let view = store.read_chat_labels().await.unwrap();
    assert_eq!(view.sync_state, ChatLabelsSyncState::Synced { version: 1 });
    assert!(view.label("1").is_some());
    assert!(view.label("2").is_none());
}

#[tokio::test]
async fn sqlite_label_commit_failure_rolls_back_and_survives_reopen_without_restoring_removal() {
    let fixture = fixture::Fixture::new();
    let chat_a = "12025550111@s.whatsapp.net";
    let chat_b = "12025550112@s.whatsapp.net";

    {
        let db = SqliteDatabase::open(&fixture.url(), Default::default())
            .await
            .unwrap();
        let store = db.provision_device(1).await.unwrap();

        // v1 snapshot: custom label "5", predefined label "1", meta_ai_list,
        // and out-of-order membership before label definition.
        let mut predefined = ChatLabel::new("1", "Unread");
        predefined.list_type = Some(1);
        predefined.predefined_id = Some(1);
        let meta_ai = ChatLabel::new("__meta_ai_list__", "Meta AI");
        let snap_ops = vec![
            LabelMutationOp::UpsertMembership(membership("5", chat_a)),
            LabelMutationOp::UpsertLabel(custom_label("5", "Work", Some(1))),
            LabelMutationOp::UpsertLabel(predefined),
            LabelMutationOp::UpsertLabel(meta_ai),
        ];
        store
            .commit_snapshot_with_labels(
                "regular",
                HashState {
                    version: 1,
                    hash: wacore::appstate::hash::AppStateLtHash::from_bytes([1; 128]),
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                &[AppStateMutationMAC {
                    index_mac: wacore::appstate::processor::AppStateIndexMac::from_vec(vec![1; 32]),
                    value_mac: wacore::appstate::processor::AppStateValueMac::from_vec(vec![
                        11;
                        32
                    ]),
                }],
                Some(LabelCommit {
                    replace: true,
                    ops: &snap_ops,
                }),
            )
            .await
            .unwrap();

        // v2 patch: remove chat_a membership, add chat_b membership, and rename "5" without order_index.
        let v2_ops = vec![
            LabelMutationOp::RemoveMembership {
                label_id: "5".into(),
                chat_jid: chat_a.parse().unwrap(),
            },
            LabelMutationOp::UpsertMembership(membership("5", chat_b)),
            LabelMutationOp::UpsertLabel(custom_label("5", "Work Updated", None)),
        ];
        store
            .commit_patch_with_labels(
                "regular",
                HashState {
                    version: 2,
                    hash: wacore::appstate::hash::AppStateLtHash::from_bytes([2; 128]),
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                &[],
                &[AppStateMutationMAC {
                    index_mac: wacore::appstate::processor::AppStateIndexMac::from_vec(vec![2; 32]),
                    value_mac: wacore::appstate::processor::AppStateValueMac::from_vec(vec![
                        22;
                        32
                    ]),
                }],
                Some(LabelCommit {
                    replace: false,
                    ops: &v2_ops,
                }),
            )
            .await
            .unwrap();

        // Inject a failure mid-commit on v3 (after labels/memberships write, before app_state_versions).
        db.shared()
            .run(|conn| {
                conn.batch_execute(
                    "CREATE TRIGGER fail_v3 BEFORE INSERT ON app_state_versions BEGIN \
                     SELECT RAISE(ABORT, 'synthetic commit failure'); END;",
                )
                .map_err(|e| StoreError::Database(Box::new(e)))
            })
            .await
            .unwrap();

        let v3_ops = vec![
            LabelMutationOp::UpsertLabel(custom_label("6", "Temp", Some(2))),
            LabelMutationOp::UpsertMembership(membership("5", chat_a)),
        ];
        let err = store
            .commit_patch_with_labels(
                "regular",
                HashState {
                    version: 3,
                    hash: wacore::appstate::hash::AppStateLtHash::from_bytes([3; 128]),
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                &[],
                &[],
                Some(LabelCommit {
                    replace: false,
                    ops: &v3_ops,
                }),
            )
            .await
            .unwrap_err();
        let source = std::error::Error::source(&err).expect("database error keeps its cause");
        assert!(
            source.to_string().contains("synthetic commit failure"),
            "{source}"
        );
    }

    // Reopen database cleanly: v2 must remain intact, removed chat_a stays absent,
    // rolled-back v3 label "6" does not exist, and prior order_index = 1 was preserved.
    let db = SqliteDatabase::open(&fixture.url(), Default::default())
        .await
        .unwrap();
    let store = db.store(1);
    let view = store.read_chat_labels().await.unwrap();
    assert_eq!(view.sync_state, ChatLabelsSyncState::Synced { version: 2 });
    assert_eq!(view.labels.len(), 1);
    assert_eq!(view.labels[0].id, "5");
    assert_eq!(view.labels[0].name, "Work Updated");
    assert_eq!(view.labels[0].order_index, Some(1));
    assert!(view.label("6").is_none());
    let chats: Vec<String> = view.chats_for_label("5").map(ToString::to_string).collect();
    assert_eq!(chats, vec![chat_b.to_string()]);
    assert!(view.labels_for_chat(&chat_a.parse().unwrap()).is_empty());
}

#[tokio::test]
async fn sqlite_upgraded_already_paired_device_stays_uninitialized_until_snapshot_rebuild() {
    let fixture = fixture::Fixture::new();
    let db = SqliteDatabase::open(&fixture.url(), Default::default())
        .await
        .unwrap();
    let store = db.provision_device(1).await.unwrap();

    // Simulate a pre-existing paired database upgraded from an older version:
    // `app_state_versions("regular")` is bootstrapped at v41, without label metadata.
    store
        .set_version(
            "regular",
            HashState {
                version: 41,
                hash: wacore::appstate::hash::AppStateLtHash::from_bytes([9; 128]),
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let view = store.read_chat_labels().await.unwrap();
    assert_eq!(view.sync_state, ChatLabelsSyncState::Uninitialized);
    assert!(!view.is_synced());
    assert!(!view.is_complete_empty());

    // Applying a delta patch v42 advances collection version, yet labels must remain
    // Uninitialized so the caller knows a full snapshot baseline is still missing.
    let delta_ops = vec![LabelMutationOp::UpsertLabel(custom_label(
        "7",
        "Delta",
        Some(0),
    ))];
    store
        .commit_patch_with_labels(
            "regular",
            HashState {
                version: 42,
                hash: wacore::appstate::hash::AppStateLtHash::from_bytes([10; 128]),
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            },
            &[],
            &[],
            Some(LabelCommit {
                replace: false,
                ops: &delta_ops,
            }),
        )
        .await
        .unwrap();
    let after_delta = store.read_chat_labels().await.unwrap();
    assert_eq!(after_delta.sync_state, ChatLabelsSyncState::Uninitialized);

    // An empty snapshot confirms Synced empty collection.
    store
        .commit_snapshot_with_labels(
            "regular",
            HashState {
                version: 45,
                hash: wacore::appstate::hash::AppStateLtHash::from_bytes([11; 128]),
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            },
            &[],
            Some(LabelCommit {
                replace: true,
                ops: &[],
            }),
        )
        .await
        .unwrap();
    let after_rebuild = store.read_chat_labels().await.unwrap();
    assert_eq!(
        after_rebuild.sync_state,
        ChatLabelsSyncState::Synced { version: 45 }
    );
    assert!(after_rebuild.is_complete_empty());
}

#[tokio::test]
async fn sqlite_partial_snapshot_transitions_to_synced_and_delete_label_cascades() {
    let fixture = fixture::Fixture::new();
    let db = SqliteDatabase::open(&fixture.url(), Default::default())
        .await
        .unwrap();
    let dev1 = db.provision_device(1).await.unwrap();
    let dev2 = db.create_device().await.unwrap();
    let chat_a: Jid = "12025550111@s.whatsapp.net".parse().unwrap();

    // Multi-page snapshot page 1 (bootstrapped = false -> Partial { version: 10 }).
    let snap_ops = vec![
        LabelMutationOp::UpsertLabel(custom_label("5", "VIP", Some(0))),
        LabelMutationOp::UpsertLabel(custom_label("9", "Old", Some(1))),
        LabelMutationOp::UpsertMembership(ChatLabelMembership::new("5", chat_a.clone())),
        LabelMutationOp::UpsertMembership(ChatLabelMembership::new("9", chat_a.clone())),
    ];
    dev1.commit_snapshot_with_labels(
        "regular",
        HashState {
            version: 10,
            hash: wacore::appstate::hash::AppStateLtHash::from_bytes([4; 128]),
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Pending,
            ..Default::default()
        },
        &[],
        Some(LabelCommit {
            replace: true,
            ops: &snap_ops,
        }),
    )
    .await
    .unwrap();
    let partial = dev1.read_chat_labels().await.unwrap();
    assert_eq!(
        partial.sync_state,
        ChatLabelsSyncState::Partial { version: 10 }
    );
    assert!(!partial.is_synced());
    assert!(!partial.is_complete_empty());
    assert_eq!(
        dev2.read_chat_labels().await.unwrap().sync_state,
        ChatLabelsSyncState::Uninitialized
    );

    // Terminal page v11 deletes label "9", finishing bootstrap -> Synced { version: 11 }.
    let final_ops = vec![LabelMutationOp::DeleteLabel {
        label_id: "9".into(),
    }];
    dev1.commit_patch_with_labels(
        "regular",
        HashState {
            version: 11,
            hash: wacore::appstate::hash::AppStateLtHash::from_bytes([5; 128]),
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        },
        &[],
        &[],
        Some(LabelCommit {
            replace: false,
            ops: &final_ops,
        }),
    )
    .await
    .unwrap();
    let synced = dev1.read_chat_labels().await.unwrap();
    assert_eq!(
        synced.sync_state,
        ChatLabelsSyncState::Synced { version: 11 }
    );
    assert_eq!(synced.labels.len(), 1);
    assert_eq!(synced.labels[0].id, "5");
    assert_eq!(synced.labels_for_chat(&chat_a).len(), 1);

    // Recreate label "9" without adding a membership: any prior chat association
    // must stay purged rather than only hidden by join filtering.
    let recreate_ops = vec![LabelMutationOp::UpsertLabel(custom_label(
        "9",
        "Recreated",
        Some(2),
    ))];
    dev1.commit_patch_with_labels(
        "regular",
        HashState {
            version: 12,
            hash: wacore::appstate::hash::AppStateLtHash::from_bytes([6; 128]),
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        },
        &[],
        &[],
        Some(LabelCommit {
            replace: false,
            ops: &recreate_ops,
        }),
    )
    .await
    .unwrap();
    let after_recreate = dev1.read_chat_labels().await.unwrap();
    assert!(after_recreate.label("9").is_some());
    assert!(after_recreate.chats_for_label("9").next().is_none());

    // Device 2 gets its own baseline, unaffected when dev1 resets `regular`.
    dev2.set_version_with_labels(
        "regular",
        HashState {
            version: 1,
            hash: wacore::appstate::hash::AppStateLtHash::from_bytes([7; 128]),
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        },
        Some(LabelCommit {
            replace: true,
            ops: &[LabelMutationOp::UpsertLabel(custom_label(
                "2", "Dev2", None,
            ))],
        }),
    )
    .await
    .unwrap();
    dev1.delete_version("regular").await.unwrap();
    assert_eq!(
        dev1.read_chat_labels().await.unwrap().sync_state,
        ChatLabelsSyncState::Uninitialized
    );
    assert_eq!(
        dev2.read_chat_labels().await.unwrap().sync_state,
        ChatLabelsSyncState::Synced { version: 1 }
    );
}

#[tokio::test]
async fn sqlite_corrupt_version_genesis_recovery_clears_stale_labels_and_preserves_high_bit_version()
 {
    let fixture = fixture::Fixture::new();
    let db = SqliteDatabase::open(&fixture.url(), Default::default())
        .await
        .unwrap();
    let store = db.provision_device(1).await.unwrap();
    let chat_a: Jid = "12025550111@s.whatsapp.net".parse().unwrap();

    // Seed label state at a high-bit version (1 << 63) to confirm full u64 fidelity.
    let high_ver = 1u64 << 63;
    let seed_ops = vec![
        LabelMutationOp::UpsertLabel(custom_label("5", "LegacyHigh", Some(1))),
        LabelMutationOp::UpsertMembership(ChatLabelMembership::new("5", chat_a.clone())),
    ];
    store
        .commit_snapshot_with_labels(
            "regular",
            HashState {
                version: high_ver,
                hash: wacore::appstate::hash::AppStateLtHash::from_bytes([7; 128]),
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            },
            &[],
            Some(LabelCommit {
                replace: true,
                ops: &seed_ops,
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        store.read_chat_labels().await.unwrap().sync_state,
        ChatLabelsSyncState::Synced { version: high_ver }
    );

    // Corrupt app_state_versions blob so get_version() returns None (simulating a
    // self-healing reset before a fresh genesis patch arrives).
    db.shared()
        .run(|conn| {
            conn.batch_execute(
                "UPDATE app_state_versions SET state_data = X'FF' WHERE name = 'regular'",
            )
            .map_err(|e| StoreError::Database(Box::new(e)))
        })
        .await
        .unwrap();
    assert!(store.get_version("regular").await.unwrap().is_none());

    // Genesis patch v1 commits without replace=true: must wipe prior "5" label & membership.
    let genesis_ops = vec![LabelMutationOp::UpsertLabel(custom_label(
        "6",
        "FreshGenesis",
        Some(0),
    ))];
    store
        .commit_patch_with_labels(
            "regular",
            HashState {
                version: 1,
                hash: wacore::appstate::hash::AppStateLtHash::from_bytes([8; 128]),
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            },
            &[],
            &[],
            Some(LabelCommit {
                replace: false,
                ops: &genesis_ops,
            }),
        )
        .await
        .unwrap();
    let recovered = store.read_chat_labels().await.unwrap();
    assert_eq!(
        recovered.sync_state,
        ChatLabelsSyncState::Synced { version: 1 }
    );
    assert!(recovered.label("5").is_none());
    assert!(recovered.labels_for_chat(&chat_a).is_empty());
    assert_eq!(recovered.labels.len(), 1);
    assert_eq!(recovered.labels[0].id, "6");
}

#[tokio::test]
async fn sqlite_shared_cache_pool_reads_are_consistent_under_concurrent_commits() {
    let fixture = fixture::Fixture::new();
    let shared_url = format!("file:{}?cache=shared", fixture.url());
    let config = whatsapp_rust_sqlite_storage::SqliteDatabaseConfig {
        pool_size: 2,
        read_pool_size: 0,
        ..Default::default()
    };
    let db = SqliteDatabase::open(&shared_url, config).await.unwrap();
    let store = db.provision_device(1).await.unwrap();
    let chat_a: Jid = "12025550111@s.whatsapp.net".parse().unwrap();

    let commit_version = |store: whatsapp_rust_sqlite_storage::SqliteStore,
                          ver: u64,
                          label_id: String,
                          chat: Jid| async move {
        let ops = vec![
            LabelMutationOp::UpsertLabel(custom_label(&label_id, &format!("V{ver}"), Some(0))),
            LabelMutationOp::UpsertMembership(ChatLabelMembership::new(&label_id, chat)),
        ];
        store
            .commit_snapshot_with_labels(
                "regular",
                HashState {
                    version: ver,
                    hash: wacore::appstate::hash::AppStateLtHash::from_bytes([ver as u8; 128]),
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                &[],
                Some(LabelCommit {
                    replace: true,
                    ops: &ops,
                }),
            )
            .await
            .unwrap();
    };

    commit_version(store.clone(), 1, "10".into(), chat_a.clone()).await;

    let writer_store = store.clone();
    let writer_chat = chat_a.clone();
    let writer = tokio::spawn(async move {
        for ver in 2..=30u64 {
            commit_version(
                writer_store.clone(),
                ver,
                format!("{}", ver * 10),
                writer_chat.clone(),
            )
            .await;
            tokio::task::yield_now().await;
        }
    });

    for _ in 0..80 {
        let view = store.read_chat_labels().await.unwrap();
        let ChatLabelsSyncState::Synced { version } = view.sync_state else {
            panic!("expected Synced state, got {:?}", view.sync_state);
        };
        let expected_id = format!("{}", version * 10);
        assert_eq!(view.labels.len(), 1);
        assert_eq!(view.labels[0].id, expected_id);
        assert_eq!(
            view.memberships
                .iter()
                .map(|m| m.label_id.as_str())
                .collect::<Vec<_>>(),
            vec![expected_id.as_str()]
        );
        tokio::task::yield_now().await;
    }

    writer.await.unwrap();
}

#[tokio::test]
async fn independent_shared_cache_pools_read_one_committed_label_version() {
    use diesel::connection::{Connection as _, InstrumentationEvent};
    use std::time::Duration;

    let fixture = fixture::Fixture::new();
    let url = format!("file:{}?cache=shared", fixture.url());
    let writer_db = SqliteDatabase::open(&url, Default::default())
        .await
        .unwrap();
    let writer = writer_db.provision_device(1).await.unwrap();
    let reader_db = SqliteDatabase::open(&url, Default::default())
        .await
        .unwrap();
    let reader = reader_db.store(1);

    let commit = |version: u64, label: ChatLabel, member: ChatLabelMembership| {
        let writer = &writer;
        async move {
            let ops = [
                LabelMutationOp::UpsertLabel(label),
                LabelMutationOp::UpsertMembership(member),
            ];
            writer
                .commit_snapshot_with_labels(
                    "regular",
                    HashState {
                        version,
                        hash: wacore::appstate::hash::AppStateLtHash::from_bytes(
                            [version as u8; 128],
                        ),
                        bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                        ..Default::default()
                    },
                    &[],
                    Some(LabelCommit {
                        replace: true,
                        ops: &ops,
                    }),
                )
                .await
                .unwrap();
        }
    };
    let chat = "12025550111@s.whatsapp.net";
    commit(1, custom_label("1", "Old", None), membership("1", chat)).await;
    let mut expected_label = custom_label("2", "Work", Some(11));
    expected_label.color = Some(3);
    expected_label.predefined_id = Some(4);
    expected_label.is_active = Some(false);
    expected_label.is_immutable = Some(true);
    expected_label.mute_end_time_ms = Some(34000);
    expected_label.action_timestamp_ms = Some(12300);
    let mut expected_member = membership("2", chat);
    expected_member.action_timestamp_ms = Some(45600);

    let (entries_started, wait_for_entries) = tokio::sync::oneshot::channel();
    let (committed, wait_for_commit) = std::sync::mpsc::sync_channel(1);
    reader_db
        .shared()
        .run(move |conn| {
            let mut pause = Some((entries_started, wait_for_commit));
            conn.set_instrumentation(move |event: InstrumentationEvent<'_>| {
                if let InstrumentationEvent::StartQuery { query, .. } = event
                    && query.to_string().contains("chat_label_entries")
                    && let Some((entries_started, wait_for_commit)) = pause.take()
                {
                    entries_started.send(()).unwrap();
                    wait_for_commit
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap();
                }
            });
            Ok(())
        })
        .await
        .unwrap();

    let write = async {
        tokio::time::timeout(Duration::from_secs(5), wait_for_entries)
            .await
            .unwrap()
            .unwrap();
        commit(2, expected_label.clone(), expected_member.clone()).await;
        committed.send(()).unwrap();
    };
    let (view, ()) = tokio::join!(reader.read_chat_labels(), write);
    let view = view.unwrap();
    assert_eq!(view.sync_state, ChatLabelsSyncState::Synced { version: 2 });
    assert_eq!(view.labels, [expected_label]);
    assert_eq!(view.memberships, [expected_member]);
}

#[tokio::test]
async fn sqlite_snapshot_without_labels_invalidates_an_equal_version_projection() {
    let fixture = fixture::Fixture::new();
    let db = SqliteDatabase::open(&fixture.url(), Default::default())
        .await
        .unwrap();
    let store = db.provision_device(1).await.unwrap();
    let state = HashState {
        version: 42,
        hash: wacore::appstate::hash::AppStateLtHash::from_bytes([1; 128]),
        bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
        ..Default::default()
    };
    store
        .commit_snapshot_with_labels(
            "regular",
            state.clone(),
            &[],
            Some(LabelCommit {
                replace: true,
                ops: &[LabelMutationOp::UpsertLabel(custom_label("1", "Old", None))],
            }),
        )
        .await
        .unwrap();
    let replacement = HashState {
        hash: wacore::appstate::hash::AppStateLtHash::from_bytes([2; 128]),
        ..state
    };
    store
        .commit_snapshot_with_labels("regular", replacement.clone(), &[], None)
        .await
        .unwrap();
    assert_eq!(
        store.read_chat_labels().await.unwrap().sync_state,
        ChatLabelsSyncState::Uninitialized
    );
    assert_eq!(
        store.get_version("regular").await.unwrap().unwrap().hash,
        replacement.hash
    );
    store
        .commit_snapshot_with_labels(
            "regular",
            replacement,
            &[],
            Some(LabelCommit {
                replace: true,
                ops: &[],
            }),
        )
        .await
        .unwrap();
    assert!(store.read_chat_labels().await.unwrap().is_complete_empty());
}

#[tokio::test]
async fn sqlite_labelless_regular_commit_invalidates_stale_label_projection() {
    let fixture = fixture::Fixture::new();
    let db = SqliteDatabase::open(&fixture.url(), Default::default())
        .await
        .unwrap();
    let store = db.provision_device(1).await.unwrap();
    let chat_a: Jid = "12025550111@s.whatsapp.net".parse().unwrap();

    let snap_ops = vec![
        LabelMutationOp::UpsertLabel(custom_label("1", "Old", Some(0))),
        LabelMutationOp::UpsertMembership(ChatLabelMembership::new("1", chat_a.clone())),
    ];
    store
        .commit_snapshot_with_labels(
            "regular",
            HashState {
                version: 1,
                hash: wacore::appstate::hash::AppStateLtHash::from_bytes([1; 128]),
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            },
            &[],
            Some(LabelCommit {
                replace: true,
                ops: &snap_ops,
            }),
        )
        .await
        .unwrap();

    // Direct store caller writes v2 without label operations.
    store
        .commit_patch(
            "regular",
            HashState {
                version: 2,
                hash: wacore::appstate::hash::AppStateLtHash::from_bytes([2; 128]),
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            },
            &[],
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        store.read_chat_labels().await.unwrap().sync_state,
        ChatLabelsSyncState::Uninitialized
    );

    // A later labeled delta at v3 sees version mismatch (1 != 2) and must clear, not stamp v3.
    let delta_ops = vec![LabelMutationOp::UpsertLabel(custom_label(
        "2",
        "New",
        Some(1),
    ))];
    store
        .commit_patch_with_labels(
            "regular",
            HashState {
                version: 3,
                hash: wacore::appstate::hash::AppStateLtHash::from_bytes([3; 128]),
                bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                ..Default::default()
            },
            &[],
            &[],
            Some(LabelCommit {
                replace: false,
                ops: &delta_ops,
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        store.read_chat_labels().await.unwrap().sync_state,
        ChatLabelsSyncState::Uninitialized
    );
}

#[tokio::test]
async fn sqlite_read_all_chat_labels_persists_and_recovers_predefined_and_favorites() {
    let fixture = fixture::Fixture::new();
    let chat_a = "12025550111@s.whatsapp.net";
    let chat_b = "12025550112@s.whatsapp.net";

    {
        let db = SqliteDatabase::open(&fixture.url(), Default::default())
            .await
            .unwrap();
        let store = db.provision_device(1).await.unwrap();

        let mut predefined = ChatLabel::new("1", "New Customer");
        predefined.predefined_id = Some(1);
        predefined.list_type = Some(2); // ListType::PREDEFINED
        predefined.order_index = Some(0);

        let mut predefined_no_type = ChatLabel::new("2", "Pending Payment");
        predefined_no_type.predefined_id = Some(2);
        predefined_no_type.order_index = Some(1);

        let mut favorites = ChatLabel::new("3", "Favorites");
        favorites.list_type = Some(4); // ListType::FAVORITES
        favorites.order_index = Some(2);

        let snap_ops = vec![
            LabelMutationOp::UpsertLabel(custom_label("5", "Work", Some(3))),
            LabelMutationOp::UpsertLabel(predefined),
            LabelMutationOp::UpsertLabel(predefined_no_type),
            LabelMutationOp::UpsertLabel(favorites),
            LabelMutationOp::UpsertMembership(membership("5", chat_a)),
            LabelMutationOp::UpsertMembership(membership("1", chat_a)),
            LabelMutationOp::UpsertMembership(membership("2", chat_b)),
            LabelMutationOp::UpsertMembership(membership("3", chat_b)),
        ];
        store
            .commit_snapshot_with_labels(
                "regular",
                HashState {
                    version: 1,
                    hash: wacore::appstate::hash::AppStateLtHash::from_bytes([1; 128]),
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                &[],
                Some(LabelCommit {
                    replace: true,
                    ops: &snap_ops,
                }),
            )
            .await
            .unwrap();

        let v2_ops = vec![
            LabelMutationOp::RemoveMembership {
                label_id: "2".into(),
                chat_jid: chat_b.parse().unwrap(),
            },
            LabelMutationOp::UpsertMembership(membership("1", chat_b)),
        ];
        store
            .commit_patch_with_labels(
                "regular",
                HashState {
                    version: 2,
                    hash: wacore::appstate::hash::AppStateLtHash::from_bytes([2; 128]),
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                &[],
                &[],
                Some(LabelCommit {
                    replace: false,
                    ops: &v2_ops,
                }),
            )
            .await
            .unwrap();
    }

    let db = SqliteDatabase::open(&fixture.url(), Default::default())
        .await
        .unwrap();
    let store = db.store(1);

    let custom_view = store.read_chat_labels().await.unwrap();
    assert_eq!(custom_view.verified_version(), Some(2));
    assert_eq!(
        custom_view
            .labels
            .iter()
            .map(|l| l.id.as_str())
            .collect::<Vec<_>>(),
        vec!["5"]
    );
    assert_eq!(custom_view.memberships.len(), 1);

    let all_view = store.read_all_chat_labels().await.unwrap();
    assert_eq!(all_view.verified_version(), Some(2));
    assert_eq!(
        all_view
            .labels
            .iter()
            .map(|l| l.id.as_str())
            .collect::<Vec<_>>(),
        vec!["1", "2", "3", "5"]
    );
    assert_eq!(
        all_view
            .chats_for_label("1")
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        vec![chat_a, chat_b]
    );
    assert_eq!(all_view.chats_for_label("2").count(), 0);
    assert_eq!(
        all_view
            .chats_for_label("3")
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        vec![chat_b]
    );
}
