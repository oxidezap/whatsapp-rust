//! Exercise the public storage API using only the consumer package sources.
use wacore::appstate::{hash::HashState, processor::AppStateMutationMAC};
use wacore::store::traits::AppSyncStore;

#[test]
fn downstream_consumer_commits_patch_as_one_operation() {
    futures::executor::block_on(async {
        let store = &wacore::store::InMemoryBackend::new();
        let old = AppStateMutationMAC {
            index_mac: wacore::appstate::processor::AppStateIndexMac::from_vec(vec![1; 32]),
            value_mac: wacore::appstate::processor::AppStateValueMac::from_vec(vec![11; 32]),
        };
        let replacement = AppStateMutationMAC {
            index_mac: old.index_mac.clone(),
            value_mac: wacore::appstate::processor::AppStateValueMac::from_vec(vec![22; 32]),
        };
        let removed = AppStateMutationMAC {
            index_mac: wacore::appstate::processor::AppStateIndexMac::from_vec(vec![2; 32]),
            value_mac: wacore::appstate::processor::AppStateValueMac::from_vec(vec![33; 32]),
        };
        for name in ["regular", "regular_low"] {
            store
                .commit_patch(
                    name,
                    HashState {
                        version: 1,
                        ..Default::default()
                    },
                    &[],
                    &[old.clone(), removed.clone()],
                )
                .await
                .unwrap();
        }
        store
            .commit_patch(
                "regular",
                HashState {
                    version: 2,
                    hash: wacore::appstate::hash::AppStateLtHash::from_bytes([2; 128]),
                    ..Default::default()
                },
                &[old.index_mac.clone(), removed.index_mac.clone()],
                std::slice::from_ref(&replacement),
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .get_mutation_mac("regular", &old.index_mac)
                .await
                .unwrap(),
            Some(replacement.value_mac.clone())
        );
        assert!(
            store
                .get_mutation_mac("regular", &removed.index_mac)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store
                .get_mutation_mac("regular_low", &old.index_mac)
                .await
                .unwrap(),
            Some(old.value_mac)
        );
        assert_eq!(
            store
                .get_version("regular_low")
                .await
                .unwrap()
                .unwrap()
                .version,
            1
        );
        let held = store.get_version("regular").await.unwrap().unwrap();
        assert_eq!(held.version, 2);
        assert_eq!(held.hash, [2; 128]);
        store
            .commit_patch("regular", HashState { version: 3, ..held }, &[], &[])
            .await
            .unwrap();
        assert_eq!(
            store.get_version("regular").await.unwrap().unwrap().version,
            3
        );
        assert_eq!(
            store
                .get_mutation_mac("regular", &old.index_mac)
                .await
                .unwrap(),
            Some(replacement.value_mac)
        );
    });
}

#[test]
fn downstream_consumer_commits_and_reads_chat_labels() {
    use wacore::types::labels::{
        ChatLabel, ChatLabelMembership, ChatLabelsSyncState, LabelCommit, LabelMutationOp,
    };

    futures::executor::block_on(async {
        let store = &wacore::store::InMemoryBackend::new();
        assert_eq!(
            store.read_chat_labels().await.unwrap().sync_state,
            ChatLabelsSyncState::Uninitialized
        );
        let jid: wacore_binary::Jid = "12025550111@s.whatsapp.net".parse().unwrap();
        let mut label = ChatLabel::new("5", "Customers");
        label.list_type = Some(5);
        let ops = [
            LabelMutationOp::UpsertLabel(label),
            LabelMutationOp::UpsertMembership(ChatLabelMembership::new("5", jid.clone())),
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
                    ops: &ops,
                }),
            )
            .await
            .unwrap();
        let view = store.read_chat_labels().await.unwrap();
        assert_eq!(view.sync_state, ChatLabelsSyncState::Synced { version: 1 });
        assert_eq!(view.labels_for_chat(&jid).len(), 1);

        let replacement = HashState {
            version: 1,
            hash: wacore::appstate::hash::AppStateLtHash::from_bytes([2; 128]),
            bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
            ..Default::default()
        };
        store
            .commit_snapshot_with_labels("regular", replacement.clone(), &[], None)
            .await
            .unwrap();
        assert_eq!(
            store.read_chat_labels().await.unwrap().sync_state,
            ChatLabelsSyncState::Uninitialized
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
    });
}

#[cfg(feature = "sdk")]
#[test]
fn sdk_reexports_recoverable_chat_label_types() {
    let _empty = whatsapp_rust::ChatLabelsView::uninitialized();
    let _: fn(&whatsapp_rust::ChatLabelsView) -> bool = whatsapp_rust::ChatLabelsView::is_synced;
    let _: fn(&whatsapp_rust::ChatLabelsRebuild) -> bool =
        whatsapp_rust::ChatLabelsRebuild::is_complete;
    let _state = whatsapp_rust::ChatLabelsSyncState::Uninitialized;
    let _label = whatsapp_rust::ChatLabel::new("1", "Test");
    let _membership =
        whatsapp_rust::ChatLabelMembership::new("1", "12025550111@s.whatsapp.net".parse().unwrap());
    let _assignments_view: Option<whatsapp_rust::ChatAssignmentsView> = None;
    let _assignment: Option<whatsapp_rust::ChatAssignment> = None;
    let _readiness = whatsapp_rust::ChatAssignmentsReadiness::Incomplete;
    let _view_all = whatsapp_rust::Labels::view_all;
    let _guarded_view_all = whatsapp_rust::GuardedLabels::view_all;
}
