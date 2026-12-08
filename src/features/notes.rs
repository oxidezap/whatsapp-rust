//! WhatsApp Business contact notes via app state sync (syncd).
//!
//! Mirrors WhatsApp Web's `WAWebNoteSync`: the `note_edit` action in the
//! `regular_low` collection, index `["note_edit", id]`, carrying a
//! `NoteEditAction`. Collection, action version and index shape come from the
//! generated `schemas::NOTE_EDIT` registry entry.
//!
//! Receive-only: the client dispatches notes written on a linked device, it
//! does not author them. Deletion is carried by `NoteEditAction.deleted` on a
//! `Set`, not by a syncd `Remove` (the proto has the flag for exactly that),
//! so only `Set` is claimed here.

use crate::appstate_sync::Mutation;
use crate::client::AppStateDispatchOutcome;
use wacore::appstate::schemas;
use wacore::types::events::{Event, NoteEditUpdate};
use waproto::whatsapp as wa;

/// Dispatch an inbound `note_edit` mutation synced from a linked device,
/// returning the [`crate::client::AppStateDispatchOutcome`] for the semantic
/// per-mutation log line.
#[cfg(test)]
pub(crate) fn dispatch_note_mutation_outcome(
    event_bus: &wacore::types::events::CoreEventBus,
    m: &mut Mutation,
    event_full_sync: bool,
) -> AppStateDispatchOutcome {
    dispatch_note_mutation_outcome_with_clock(wacore::time::now_utc, event_bus, m, event_full_sync)
}

pub(crate) fn dispatch_note_mutation_outcome_with_clock(
    now: impl FnOnce() -> wacore::time::Timestamp,
    event_bus: &wacore::types::events::CoreEventBus,
    m: &mut Mutation,
    event_full_sync: bool,
) -> AppStateDispatchOutcome {
    if m.operation != wa::syncd_mutation::SyncdOperation::Set
        || m.index.first().map(String::as_str) != Some(schemas::NOTE_EDIT.name)
    {
        return AppStateDispatchOutcome::Unclaimed;
    }

    let Some(id) = m.index.get(1).cloned() else {
        log::warn!("Skipping note_edit mutation: missing id in index");
        return AppStateDispatchOutcome::Skipped("missing-id");
    };

    let ts = m
        .action_value
        .as_ref()
        .and_then(|v| v.timestamp)
        .unwrap_or(0);
    let time = wacore::time::from_millis(ts).unwrap_or_else(now);

    if let Some(val) = &mut m.action_value
        && let Some(act) = val.note_edit_action.take()
    {
        event_bus.dispatch(Event::NoteEditUpdate(
            NoteEditUpdate::builder()
                .id(id)
                .timestamp(time)
                .action(Box::new(act))
                .from_full_sync(event_full_sync)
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
        let outcome = dispatch_note_mutation_outcome(&bus, &mut m.clone(), false);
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
                assert!(!u.from_full_sync);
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
        dispatch_note_mutation_outcome(&bus, &mut m.clone(), true);
        match &*rec.events.lock().unwrap()[0] {
            Event::NoteEditUpdate(u) => assert!(u.from_full_sync),
            other => panic!("expected NoteEditUpdate, got {other:?}"),
        }
    }

    #[test]
    fn missing_id_is_skipped() {
        let m = Mutation {
            index: vec!["note_edit".into()],
            operation: wa::syncd_mutation::SyncdOperation::Set,
            action_value: Some(note_value(Default::default())),
        };
        let (outcome, events) = run(&m);
        assert_eq!(outcome, AppStateDispatchOutcome::Skipped("missing-id"));
        assert!(events.is_empty());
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
