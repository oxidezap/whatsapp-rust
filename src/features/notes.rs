//! WhatsApp Business contact notes via app state sync (syncd).
//!
//! The `note_edit` action in the `regular_low` collection, index
//! `["note_edit", id]`, carrying a `NoteEditAction`. Collection, action
//! version and index shape come from the generated `schemas::NOTE_EDIT`
//! registry entry (`WAWebNoteSync`).
//!
//! Receive-only: the client dispatches notes written on a linked device, it
//! does not author them. Deletion is carried by `NoteEditAction.deleted` on a
//! `Set`, following the quick-reply precedent the proto field exists for, so
//! only `Set` is claimed here. WA Web's note receive side has no entry in the
//! generated validation data yet, so that reading rests on the proto and the
//! verified quick-reply shape rather than on the bundle.

use crate::appstate_sync::Mutation;
use crate::client::AppStateDispatchOutcome;
use crate::features::chat_actions::{IndexedSetClaim, claim_indexed_set_mutation};
use wacore::appstate::schemas;
use wacore::types::events::{AppStateSyncOrigin, Event, NoteEditUpdate};

/// Dispatch an inbound `note_edit` mutation synced from a linked device,
/// returning the [`crate::client::AppStateDispatchOutcome`] for the semantic
/// per-mutation log line.
#[cfg(test)]
pub(crate) fn dispatch_note_mutation_outcome(
    event_bus: &wacore::types::events::CoreEventBus,
    m: &Mutation,
    sync_origin: AppStateSyncOrigin,
) -> AppStateDispatchOutcome {
    dispatch_note_mutation_outcome_with_clock(wacore::time::now_utc, event_bus, m, sync_origin)
}

pub(crate) fn dispatch_note_mutation_outcome_with_clock(
    now: impl FnOnce() -> wacore::time::Timestamp,
    event_bus: &wacore::types::events::CoreEventBus,
    m: &Mutation,
    sync_origin: AppStateSyncOrigin,
) -> AppStateDispatchOutcome {
    let (id, time, action_timestamp) = match claim_indexed_set_mutation(
        m,
        &[schemas::NOTE_EDIT.name],
        "missing-id",
        "Skipping note_edit mutation: missing id in index",
        now,
    ) {
        IndexedSetClaim::Unclaimed => return AppStateDispatchOutcome::Unclaimed,
        IndexedSetClaim::Skipped(reason) => return AppStateDispatchOutcome::Skipped(reason),
        IndexedSetClaim::Claimed {
            id,
            timestamp,
            action_timestamp,
            ..
        } => (id, timestamp, action_timestamp),
    };

    if let Some(val) = &m.action_value
        && let Some(act) = val.note_edit_action.as_option().cloned()
    {
        event_bus.dispatch(Event::NoteEditUpdate(
            NoteEditUpdate::builder()
                .id(id)
                .timestamp(time)
                .maybe_action_timestamp(action_timestamp)
                .action(Box::new(act))
                .sync_origin(sync_origin)
                .build(),
        ));
        AppStateDispatchOutcome::Event("NoteEditUpdate")
    } else {
        // Claimed but undeliverable: warned once centrally by `report`
        // (Malformed authority). Nothing is logged here because the note
        // content and chat are user data.
        AppStateDispatchOutcome::Malformed("NoteEditUpdate")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::chat_actions::build_action_index;
    use std::sync::{Arc, Mutex};
    use wacore::types::events::{CoreEventBus, EventHandler, EventInterest};
    use waproto::whatsapp as wa;

    #[derive(Default)]
    struct Recorder {
        events: Mutex<Vec<Arc<Event>>>,
    }
    impl EventHandler for Recorder {
        fn handle_event(&self, event: Arc<Event>) {
            self.events.lock().unwrap().push(event);
        }
        fn interest(&self) -> EventInterest {
            EventInterest::ALL
        }
    }

    fn run(m: &Mutation) -> (AppStateDispatchOutcome, Vec<Arc<Event>>) {
        let bus = CoreEventBus::new();
        let rec = Arc::new(Recorder::default());
        bus.subscribe_handler(rec.clone()).detach();
        let outcome =
            dispatch_note_mutation_outcome(&bus, &m.clone(), AppStateSyncOrigin::Incremental);
        let events = rec.events.lock().unwrap().clone();
        (outcome, events)
    }

    fn note_value(action: wa::sync_action_value::NoteEditAction) -> wa::SyncActionValue {
        let mut proto = wa::SyncActionValue::default();
        proto.note_edit_action = waproto::protobuf::MessageField::some(action);
        proto.timestamp = Some(1000);
        proto
    }

    fn note_mutation(
        operation: wa::syncd_mutation::SyncdOperation,
        action: wa::sync_action_value::NoteEditAction,
    ) -> Mutation {
        Mutation {
            index: vec!["note_edit".into(), "1700000000000".into()],
            operation,
            action_value: Some(note_value(action)),
        }
    }

    #[test]
    fn note_edit_index_matches_wa_web() {
        let index = build_action_index(&schemas::NOTE_EDIT, &["1700000000000"]).unwrap();
        let parts: Vec<String> = serde_json::from_slice(&index).unwrap();
        assert_eq!(parts, vec!["note_edit", "1700000000000"]);
        assert_eq!(schemas::NOTE_EDIT.version, 7);
        assert_eq!(
            schemas::NOTE_EDIT.collection,
            schemas::Collection::RegularLow
        );
        assert_eq!(
            schemas::NOTE_EDIT.value_field,
            Some("noteEditAction"),
            "note_edit must ride on SyncActionValue.noteEditAction"
        );
    }

    #[test]
    fn inbound_set_dispatches_update() {
        let mut action = wa::sync_action_value::NoteEditAction::default();
        action.r#type = Some(wa::sync_action_value::note_edit_action::NoteType::Unstructured);
        action.chat_jid = Some("15550000001@s.whatsapp.net".into());
        action.created_at = Some(1_700_000_000);
        action.deleted = Some(false);
        action.unstructured_content = Some("follow up on Monday".into());
        let m = note_mutation(wa::syncd_mutation::SyncdOperation::Set, action);

        let (outcome, events) = run(&m);
        assert_eq!(outcome, AppStateDispatchOutcome::Event("NoteEditUpdate"));
        assert_eq!(events.len(), 1);
        match &*events[0] {
            Event::NoteEditUpdate(u) => {
                assert_eq!(u.id, "1700000000000");
                assert_eq!(u.timestamp.as_millis(), 1000);
                assert_eq!(
                    u.action_timestamp.map(|t| t.as_millis()),
                    Some(1000),
                    "the carried timestamp is preserved without a fallback"
                );
                assert!(!u.sync_origin.is_full_sync());
                assert_eq!(
                    u.action.chat_jid.as_deref(),
                    Some("15550000001@s.whatsapp.net")
                );
                assert_eq!(
                    u.action.unstructured_content.as_deref(),
                    Some("follow up on Monday")
                );
                assert_eq!(u.action.created_at, Some(1_700_000_000));
                assert_eq!(u.action.deleted, Some(false));
            }
            other => panic!("expected NoteEditUpdate, got {other:?}"),
        }
    }

    #[test]
    fn inbound_delete_is_a_set_carrying_the_deleted_flag() {
        let mut action = wa::sync_action_value::NoteEditAction::default();
        action.deleted = Some(true);
        let m = note_mutation(wa::syncd_mutation::SyncdOperation::Set, action);

        let (outcome, events) = run(&m);
        assert_eq!(outcome, AppStateDispatchOutcome::Event("NoteEditUpdate"));
        match &*events[0] {
            Event::NoteEditUpdate(u) => assert_eq!(u.action.deleted, Some(true)),
            other => panic!("expected NoteEditUpdate, got {other:?}"),
        }
    }

    #[test]
    fn full_sync_flag_is_carried_on_the_event() {
        let m = note_mutation(
            wa::syncd_mutation::SyncdOperation::Set,
            wa::sync_action_value::NoteEditAction::default(),
        );
        let bus = CoreEventBus::new();
        let rec = Arc::new(Recorder::default());
        bus.subscribe_handler(rec.clone()).detach();
        dispatch_note_mutation_outcome(&bus, &m.clone(), AppStateSyncOrigin::FullSync);
        match &*rec.events.lock().unwrap()[0] {
            Event::NoteEditUpdate(u) => assert!(u.sync_origin.is_full_sync()),
            other => panic!("expected NoteEditUpdate, got {other:?}"),
        }
    }

    #[test]
    fn missing_id_is_skipped() {
        // An empty id addresses no note, so it is the missing case too.
        for index in [
            vec!["note_edit".to_string()],
            vec!["note_edit".into(), String::new()],
        ] {
            let m = Mutation {
                index,
                operation: wa::syncd_mutation::SyncdOperation::Set,
                action_value: Some(note_value(Default::default())),
            };
            let (outcome, events) = run(&m);
            assert_eq!(outcome, AppStateDispatchOutcome::Skipped("missing-id"));
            assert!(events.is_empty());
        }
    }

    #[test]
    fn absent_timestamp_uses_the_clock_and_keeps_absence_in_action_timestamp() {
        // No wire timestamp: the event time is the injected clock, never the
        // epoch, and `action_timestamp` stays `None` so a consumer can tell
        // absence from an explicit zero, which stays `Some` epoch below.
        let now = wacore::time::Timestamp::from_millis(2_000).expect("representable");
        for (wire_ts, want_time, want_action) in [
            (None, now, None),
            (
                Some(0),
                wacore::time::Timestamp::UNIX_EPOCH,
                Some(wacore::time::Timestamp::UNIX_EPOCH),
            ),
        ] {
            let mut value = note_value(Default::default());
            value.timestamp = wire_ts;
            let m = Mutation {
                index: vec!["note_edit".into(), "1700000000000".into()],
                operation: wa::syncd_mutation::SyncdOperation::Set,
                action_value: Some(value),
            };
            let bus = CoreEventBus::new();
            let rec = Arc::new(Recorder::default());
            bus.subscribe_handler(rec.clone()).detach();
            let outcome = dispatch_note_mutation_outcome_with_clock(
                || now,
                &bus,
                &m,
                AppStateSyncOrigin::Incremental,
            );
            assert_eq!(outcome, AppStateDispatchOutcome::Event("NoteEditUpdate"));
            match &*rec.events.lock().unwrap()[0] {
                Event::NoteEditUpdate(u) => {
                    assert_eq!(u.timestamp, want_time);
                    assert_eq!(u.action_timestamp, want_action);
                }
                other => panic!("expected NoteEditUpdate, got {other:?}"),
            }
        }
    }

    #[test]
    fn missing_action_is_claimed_but_not_dispatched() {
        for action_value in [Some(wa::SyncActionValue::default()), None] {
            let m = Mutation {
                index: vec!["note_edit".into(), "1700000000000".into()],
                operation: wa::syncd_mutation::SyncdOperation::Set,
                action_value,
            };
            let (outcome, events) = run(&m);
            assert_eq!(
                outcome,
                AppStateDispatchOutcome::Malformed("NoteEditUpdate")
            );
            assert!(events.is_empty());
        }
    }

    #[test]
    fn remove_and_other_kinds_are_not_claimed() {
        let remove = note_mutation(
            wa::syncd_mutation::SyncdOperation::Remove,
            wa::sync_action_value::NoteEditAction::default(),
        );
        let other = Mutation {
            index: vec!["quick_reply".into(), "1".into()],
            operation: wa::syncd_mutation::SyncdOperation::Set,
            action_value: Some(wa::SyncActionValue::default()),
        };
        for m in [remove, other] {
            let (outcome, events) = run(&m);
            assert_eq!(outcome, AppStateDispatchOutcome::Unclaimed);
            assert!(events.is_empty());
        }
    }
}
