//! Account-level settings carried by app state sync (syncd).
//!
//! Distinct from the `privacy` IQ namespace (`Client::set_privacy_setting`):
//! these settings have no query/set stanza at all, they exist only as syncd
//! mutations replicated across the user's linked devices.
//!
//! - `setting_disableLinkPreviews` (index `["setting_disableLinkPreviews"]`,
//!   `regular`) -> `PrivacySettingDisableLinkPreviewsAction`
//! - `setting_unarchiveChats` (index `["setting_unarchiveChats"]`,
//!   `regular_low`) -> `UnarchiveChatsSetting`

use crate::appstate_sync::Mutation;
use crate::client::AppStateDispatchOutcome;
use crate::client::Client;
use crate::features::chat_actions::AppStateError;
use log::debug;
use wacore::appstate::schemas;
use wacore::types::events::{
    AppStateSyncOrigin, DisableLinkPreviewsUpdate, Event, UnarchiveChatsSettingUpdate,
};
use waproto::whatsapp as wa;

/// Dispatch inbound syncd setting mutations synced from a linked device,
/// returning the [`crate::client::AppStateDispatchOutcome`] for the semantic
/// per-mutation log line.
///
/// Link-preview settings are persisted by the processor's precommit hook
/// before the cursor advances, so by dispatch time the device snapshot
/// already reflects every applied write. `current_disabled` reads that
/// persisted state back so a stale write the record guard rejected does
/// not emit an event contradicting the getter.
#[cfg(test)]
pub(crate) fn dispatch_app_state_setting_mutation_outcome(
    current_disabled: &dyn Fn() -> Option<(bool, i64)>,
    event_bus: &wacore::types::events::CoreEventBus,
    m: &Mutation,
    sync_origin: AppStateSyncOrigin,
) -> AppStateDispatchOutcome {
    dispatch_app_state_setting_mutation_outcome_with_clock(
        current_disabled,
        wacore::time::now_utc,
        event_bus,
        m,
        sync_origin,
    )
}

pub(crate) fn dispatch_app_state_setting_mutation_outcome_with_clock(
    current_disabled: &dyn Fn() -> Option<(bool, i64)>,
    now: impl FnOnce() -> wacore::time::Timestamp,
    event_bus: &wacore::types::events::CoreEventBus,
    m: &Mutation,
    sync_origin: AppStateSyncOrigin,
) -> AppStateDispatchOutcome {
    if m.operation != wa::syncd_mutation::SyncdOperation::Set {
        return AppStateDispatchOutcome::Unclaimed;
    }
    let Some(name) = m.index.first() else {
        return AppStateDispatchOutcome::Unclaimed;
    };
    let unarchive = if name == schemas::UNARCHIVE_CHATS_SETTING.name {
        true
    } else if name == schemas::DISABLE_LINK_PREVIEWS.name {
        false
    } else {
        return AppStateDispatchOutcome::Unclaimed;
    };

    let ts = m
        .action_value
        .as_ref()
        .and_then(|v| v.timestamp)
        .unwrap_or(0);
    let time = wacore::time::from_millis(ts).unwrap_or_else(now);

    if unarchive {
        // Same rule as the link-preview flag below: with the flag absent there
        // is no choice to report, and a default would invent one.
        return if let Some(val) = &m.action_value
            && let Some(act) = val.unarchive_chats_setting.as_option().cloned()
            && let Some(unarchive_chats) = act.unarchive_chats
        {
            event_bus.dispatch(Event::UnarchiveChatsSettingUpdate(
                UnarchiveChatsSettingUpdate::builder()
                    .unarchive_chats(unarchive_chats)
                    .timestamp(time)
                    .action(Box::new(act))
                    .sync_origin(sync_origin)
                    .build(),
            ));
            AppStateDispatchOutcome::Event("UnarchiveChatsSettingUpdate")
        } else {
            AppStateDispatchOutcome::Malformed("UnarchiveChatsSettingUpdate")
        };
    }

    // WA Web counts a mutation whose `isPreviewsDisabled` is absent as a
    // malformed action value and applies nothing, so there is no flag to report.
    if let Some(val) = &m.action_value
        && let Some(act) = val
            .privacy_setting_disable_link_previews_action
            .as_option()
            .cloned()
        && let Some(disabled) = act.is_previews_disabled
    {
        // The precommit hook already persisted before the cursor moved.
        // If it rejected this write as stale, the snapshot holds a newer
        // timestamp, or the same timestamp with a different value (the
        // guard applies same-timestamp writes in arrival order, so an
        // equal-timestamp disagreement means this entry lost), and
        // emitting would contradict the getter.
        if current_disabled().is_some_and(|(current, current_ms)| {
            current_ms > ts || (current_ms == ts && current != disabled)
        }) {
            return AppStateDispatchOutcome::Skipped("stale-disable-link-previews");
        }
        event_bus.dispatch(Event::DisableLinkPreviewsUpdate(
            DisableLinkPreviewsUpdate::builder()
                .previews_disabled(disabled)
                .timestamp(time)
                .action(Box::new(act))
                .sync_origin(sync_origin)
                .build(),
        ));
        AppStateDispatchOutcome::Event("DisableLinkPreviewsUpdate")
    } else {
        // Warned once centrally by `report` (see above); logging here too
        // would emit the same fact twice.
        AppStateDispatchOutcome::Malformed("DisableLinkPreviewsUpdate")
    }
}

/// Access via `client.app_state_settings()`.
pub struct AppStateSettings<'a> {
    client: &'a Client,
}

impl<'a> AppStateSettings<'a> {
    pub(crate) fn new(client: &'a Client) -> Self {
        Self { client }
    }

    /// Turn outgoing link previews off or on for the whole account.
    ///
    /// Mirrors WA Web's `WAWebDisableLinkPreviewsSync.getMutation`: a `Set` on
    /// the `regular` collection with an empty index argument list, carrying
    /// `privacySettingDisableLinkPreviewsAction.isPreviewsDisabled`.
    ///
    /// This is the account's stored preference, replicated to the linked
    /// devices. It does not stop this client from attaching a preview it was
    /// explicitly asked to send.
    pub async fn set_link_previews_disabled(&self, disabled: bool) -> Result<(), AppStateError> {
        // Settle any owed backfill first, so its replay cannot dispatch
        // the old choice after this write lands.
        self.client.ensure_link_preview_settings().await;
        debug!("Setting disableLinkPreviews -> {disabled}");
        let at_ms = self.client.runtime.wall_time_millis();
        let value = {
            let mut proto = wa::SyncActionValue::default();
            proto.privacy_setting_disable_link_previews_action =
                waproto::protobuf::MessageField::some({
                    let mut proto =
                        wa::sync_action_value::PrivacySettingDisableLinkPreviewsAction::default();
                    proto.is_previews_disabled = Some(disabled);
                    proto
                });
            proto.timestamp = Some(at_ms);
            proto
        };
        let result = self
            .client
            .send_app_state_action(&schemas::DISABLE_LINK_PREVIEWS, &[], &value)
            .await;
        // The send re-syncs app state before returning, and that re-sync can
        // apply a newer choice from another device. The settings record's
        // timestamp guard keeps this older write from regressing it.
        if result.is_ok() {
            self.client
                .persistence_manager
                .persist_link_previews_disabled(disabled, at_ms)
                .await
                .map_err(|error| AppStateError::Internal(Box::new(error)))?;
        }
        result
    }

    /// Whether outgoing link previews are turned off for this account, as
    /// established by app-state sync or by this client's own setter. `None`
    /// until either has said anything, which is not the same as off.
    ///
    /// The value is persisted in the link-preview settings record and
    /// read back from its snapshot, because app-state collections resume
    /// from saved versions after a restart without redispatching
    /// unchanged mutations.
    ///
    /// For an account that synced `regular` before that record existed,
    /// the first read starts the one-time backfill replay in the
    /// background; this call still answers from what is already known,
    /// and the replayed value is what later reads return. Accounts that
    /// never read the setting never pay the replay.
    pub fn link_previews_disabled(&self) -> Option<bool> {
        self.client.trigger_link_preview_settings_backfill();
        self.link_previews_disabled_snapshot()
    }

    pub(crate) fn link_previews_disabled_snapshot(&self) -> Option<bool> {
        self.client
            .persistence_manager
            .link_preview_settings_snapshot()
            .and_then(|settings| settings.disabled)
    }

    /// Set "Keep chats archived" for this account and its linked devices.
    ///
    /// This changes how new messages affect archived chats. Existing chats
    /// stay where they are. The incoming
    /// [`UnarchiveChatsSettingUpdate`] reports the inverse flag.
    pub async fn set_keep_chats_archived(&self, keep: bool) -> Result<(), AppStateError> {
        let mut value = wa::SyncActionValue::default();
        value
            .unarchive_chats_setting
            .get_or_insert_default()
            .unarchive_chats = Some(!keep);
        value.timestamp = Some(self.client.runtime.wall_time_millis());
        self.client
            .send_app_state_action(&schemas::UNARCHIVE_CHATS_SETTING, &[], &value)
            .await
    }
}

impl Client {
    pub fn app_state_settings(&self) -> AppStateSettings<'_> {
        AppStateSettings::new(self)
    }

    /// The primary phone's link-preview support from its last synced
    /// `primary_feature` flag list: `(link_preview, link_preview_hq_thumbnail)`
    /// presence, or `None` until the first such mutation arrives. Only
    /// these two bits are retained, persisted in the settings record, because
    /// retaining the whole flag list would grow every connected client's
    /// heap for a capability advertisement readers only branch on.
    ///
    /// Like [`AppStateSettings::link_previews_disabled`], the first read
    /// on an account that predates the record starts its one-time
    /// backfill in the background and answers from what is known.
    pub fn primary_link_preview_support(&self) -> Option<(bool, bool)> {
        self.trigger_link_preview_settings_backfill();
        self.primary_link_preview_support_snapshot()
    }

    pub(crate) fn primary_link_preview_support_snapshot(&self) -> Option<(bool, bool)> {
        self.persistence_manager
            .link_preview_settings_snapshot()
            .and_then(|settings| settings.primary_link_preview_support())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::chat_actions::{
        build_action_index, capture_app_state_mutation as capture,
    };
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
        run_current(m, &|| None)
    }

    fn run_current(
        m: &Mutation,
        current_disabled: &dyn Fn() -> Option<(bool, i64)>,
    ) -> (AppStateDispatchOutcome, Vec<Arc<Event>>) {
        let bus = CoreEventBus::new();
        let rec = Arc::new(Recorder::default());
        bus.subscribe_handler(rec.clone()).detach();
        let outcome = dispatch_app_state_setting_mutation_outcome(
            current_disabled,
            &bus,
            &m.clone(),
            AppStateSyncOrigin::Incremental,
        );
        let events = rec.events.lock().unwrap().clone();
        (outcome, events)
    }

    fn set_mutation(value: wa::SyncActionValue) -> Mutation {
        Mutation {
            index: vec!["setting_disableLinkPreviews".into()],
            operation: wa::syncd_mutation::SyncdOperation::Set,
            action_value: Some(value),
        }
    }

    #[test]
    fn disable_link_previews_index_matches_wa_web() {
        // WAWebDisableLinkPreviewsSync passes `indexArgs: []`, so the index is
        // the bare action name.
        let index = build_action_index(&schemas::DISABLE_LINK_PREVIEWS, &[]).unwrap();
        let parts: Vec<String> = serde_json::from_slice(&index).unwrap();
        assert_eq!(parts, vec!["setting_disableLinkPreviews"]);
        assert_eq!(schemas::DISABLE_LINK_PREVIEWS.version, 8);
        assert_eq!(
            schemas::DISABLE_LINK_PREVIEWS.collection,
            schemas::Collection::Regular
        );
        assert_eq!(
            schemas::DISABLE_LINK_PREVIEWS.value_field,
            Some("privacySettingDisableLinkPreviewsAction")
        );
    }

    #[test]
    fn index_rejects_any_argument() {
        assert!(build_action_index(&schemas::DISABLE_LINK_PREVIEWS, &["1"]).is_err());
    }

    /// The exact bytes `set_link_previews_disabled` puts on the wire, against
    /// `WAWebDisableLinkPreviewsSync.getMutation`.
    #[tokio::test]
    async fn link_preview_setting_matches_wa_webs_builder_on_the_wire() {
        let collection = schemas::DISABLE_LINK_PREVIEWS.collection.as_str();
        for disabled in [true, false] {
            let mutation = capture(collection, move |client| async move {
                client
                    .app_state_settings()
                    .set_link_previews_disabled(disabled)
                    .await
            })
            .await;
            assert_eq!(mutation.index, vec!["setting_disableLinkPreviews"]);
            assert_eq!(mutation.operation, wa::syncd_mutation::SyncdOperation::Set);
            assert_eq!(
                mutation
                    .action_value
                    .as_ref()
                    .and_then(|v| v.privacy_setting_disable_link_previews_action.as_option())
                    .and_then(|a| a.is_previews_disabled),
                Some(disabled),
                "the flag rides on SyncActionValue.privacySettingDisableLinkPreviewsAction"
            );

            // What we emit, a linked device must be able to hand back.
            let (outcome, events) = run(&mutation);
            assert!(outcome != AppStateDispatchOutcome::Unclaimed);
            assert_eq!(events.len(), 1);
            match &*events[0] {
                Event::DisableLinkPreviewsUpdate(u) => assert_eq!(u.previews_disabled, disabled),
                other => panic!("expected DisableLinkPreviewsUpdate, got {other:?}"),
            }
        }
    }

    #[test]
    fn inbound_set_dispatches_the_flag() {
        for disabled in [true, false] {
            let m = set_mutation({
                let mut proto = wa::SyncActionValue::default();
                proto.privacy_setting_disable_link_previews_action =
                    waproto::protobuf::MessageField::some({
                        let mut proto =
                            wa::sync_action_value::PrivacySettingDisableLinkPreviewsAction::default(
                            );
                        proto.is_previews_disabled = Some(disabled);
                        proto
                    });
                proto.timestamp = Some(1000);
                proto
            });
            let (outcome, events) = run(&m);
            assert!(outcome != AppStateDispatchOutcome::Unclaimed);
            assert_eq!(events.len(), 1);
            match &*events[0] {
                Event::DisableLinkPreviewsUpdate(u) => {
                    assert_eq!(u.previews_disabled, disabled);
                    assert_eq!(u.action.is_previews_disabled, Some(disabled));
                }
                other => panic!("expected DisableLinkPreviewsUpdate, got {other:?}"),
            }
        }
    }

    #[test]
    fn absent_flag_is_claimed_but_not_dispatched() {
        // WA Web logs it as a malformed action value and applies nothing; an
        // event with a made-up default would be worse than none.
        let m = set_mutation({
            let mut proto = wa::SyncActionValue::default();
            proto.privacy_setting_disable_link_previews_action =
                waproto::protobuf::MessageField::some({
                    let mut proto =
                        wa::sync_action_value::PrivacySettingDisableLinkPreviewsAction::default();
                    proto.is_previews_disabled = None;
                    proto
                });
            proto
        });
        let (outcome, events) = run(&m);
        assert!(outcome != AppStateDispatchOutcome::Unclaimed);
        assert!(events.is_empty());
    }

    fn unarchive_mutation(unarchive_chats: Option<bool>) -> Mutation {
        Mutation {
            index: vec!["setting_unarchiveChats".into()],
            operation: wa::syncd_mutation::SyncdOperation::Set,
            action_value: Some({
                let mut proto = wa::SyncActionValue::default();
                proto.unarchive_chats_setting = waproto::protobuf::MessageField::some({
                    let mut proto = wa::sync_action_value::UnarchiveChatsSetting::default();
                    proto.unarchive_chats = unarchive_chats;
                    proto
                });
                proto.timestamp = Some(1000);
                proto
            }),
        }
    }

    #[test]
    fn unarchive_chats_index_matches_wa_web() {
        let index = build_action_index(&schemas::UNARCHIVE_CHATS_SETTING, &[]).unwrap();
        let parts: Vec<String> = serde_json::from_slice(&index).unwrap();
        assert_eq!(parts, vec!["setting_unarchiveChats"]);
        assert_eq!(
            schemas::UNARCHIVE_CHATS_SETTING.collection,
            schemas::Collection::RegularLow
        );
    }

    #[test]
    fn inbound_unarchive_chats_dispatches_the_flag() {
        for unarchive in [true, false] {
            let (outcome, events) = run(&unarchive_mutation(Some(unarchive)));
            assert_eq!(
                outcome,
                AppStateDispatchOutcome::Event("UnarchiveChatsSettingUpdate")
            );
            assert_eq!(events.len(), 1);
            match &*events[0] {
                Event::UnarchiveChatsSettingUpdate(u) => {
                    assert_eq!(u.unarchive_chats, unarchive);
                    assert_eq!(u.action.unarchive_chats, Some(unarchive));
                    assert_eq!(u.timestamp.as_millis(), 1000);
                }
                other => panic!("expected UnarchiveChatsSettingUpdate, got {other:?}"),
            }
        }
    }

    #[test]
    fn absent_unarchive_flag_is_claimed_but_not_dispatched() {
        let (outcome, events) = run(&unarchive_mutation(None));
        assert_eq!(
            outcome,
            AppStateDispatchOutcome::Malformed("UnarchiveChatsSettingUpdate")
        );
        assert!(events.is_empty());
    }

    #[tokio::test]
    async fn keep_chats_archived_round_trips_the_inverse_wire_flag() {
        let schema = &schemas::UNARCHIVE_CHATS_SETTING;
        assert_eq!(schema.collection.as_str(), "regular_low");
        assert_eq!(schema.version, 4);
        assert_eq!(schema.value_field, Some("unarchiveChatsSetting"));
        assert_eq!(schema.module, "WAWebArchiveSettingSync");

        for (keep, unarchive) in [(true, false), (false, true)] {
            let mutation = capture("regular_low", move |client| async move {
                client
                    .app_state_settings()
                    .set_keep_chats_archived(keep)
                    .await
            })
            .await;
            assert_eq!(mutation.index, ["setting_unarchiveChats"]);
            assert_eq!(mutation.operation, wa::syncd_mutation::SyncdOperation::Set);
            let value = mutation.action_value.as_ref().unwrap();
            assert_eq!(
                value
                    .unarchive_chats_setting
                    .as_option()
                    .unwrap()
                    .unarchive_chats,
                Some(unarchive)
            );
            let (outcome, events) = run(&mutation);
            assert_eq!(
                outcome,
                AppStateDispatchOutcome::Event("UnarchiveChatsSettingUpdate")
            );
            assert_eq!(events.len(), 1);
            let Event::UnarchiveChatsSettingUpdate(update) = &*events[0] else {
                panic!("expected UnarchiveChatsSettingUpdate");
            };
            assert_eq!(update.unarchive_chats, unarchive);
            assert_eq!(update.action.unarchive_chats, Some(unarchive));
            assert_eq!(Some(update.timestamp.as_millis()), value.timestamp);
        }
    }

    #[test]
    fn stale_preference_write_emits_no_event() {
        // The persisted record already holds a newer choice. The mutation
        // is stale, so dispatch skips it instead of emitting an event that
        // contradicts the getter.
        let m = set_mutation({
            let mut proto = wa::SyncActionValue::default();
            proto.privacy_setting_disable_link_previews_action =
                waproto::protobuf::MessageField::some({
                    let mut proto =
                        wa::sync_action_value::PrivacySettingDisableLinkPreviewsAction::default();
                    proto.is_previews_disabled = Some(false);
                    proto
                });
            proto.timestamp = Some(1000);
            proto
        });
        let (outcome, events) = run_current(&m, &|| Some((true, 2000)));
        assert_eq!(
            outcome,
            AppStateDispatchOutcome::Skipped("stale-disable-link-previews")
        );
        assert!(events.is_empty());

        // Equal timestamps with a different stored value: this mutation
        // lost the arrival-order tiebreak in the record guard, so it must
        // not emit either. The matching value at the same timestamp does.
        let (outcome, events) = run_current(&m, &|| Some((true, 1000)));
        assert_eq!(
            outcome,
            AppStateDispatchOutcome::Skipped("stale-disable-link-previews")
        );
        assert!(events.is_empty());
        let (outcome, events) = run_current(&m, &|| Some((false, 1000)));
        assert_eq!(
            outcome,
            AppStateDispatchOutcome::Event("DisableLinkPreviewsUpdate")
        );
        assert_eq!(events.len(), 1);

        // Unknown persisted state (no hook installed) keeps the event.
        let (outcome, events) = run_current(&m, &|| None);
        assert_eq!(
            outcome,
            AppStateDispatchOutcome::Event("DisableLinkPreviewsUpdate")
        );
        assert_eq!(events.len(), 1);
    }

    #[tokio::test]
    async fn persisted_settings_are_queryable_on_the_client() {
        let client = crate::test_utils::create_test_client().await;
        assert_eq!(client.app_state_settings().link_previews_disabled(), None);
        assert_eq!(client.primary_link_preview_support(), None);

        client
            .persistence_manager
            .persist_link_previews_disabled(true, 1_700_000_000_000)
            .await
            .expect("persist disabled setting");
        client
            .persistence_manager
            .persist_primary_link_preview_flags(true, false, 1_700_000_000_000)
            .await
            .expect("persist primary flags");
        assert_eq!(
            client.app_state_settings().link_previews_disabled(),
            Some(true)
        );
        assert_eq!(client.primary_link_preview_support(), Some((true, false)));

        // An older write must not regress the persisted value.
        client
            .persistence_manager
            .persist_link_previews_disabled(false, 1_699_827_200_000)
            .await
            .expect("persist disabled setting");
        assert_eq!(
            client.app_state_settings().link_previews_disabled(),
            Some(true)
        );

        client
            .persistence_manager
            .persist_link_previews_disabled(false, 1_700_172_800_000)
            .await
            .expect("persist disabled setting");
        assert_eq!(
            client.app_state_settings().link_previews_disabled(),
            Some(false)
        );
    }

    #[test]
    fn other_kinds_are_not_claimed() {
        let m = Mutation {
            index: vec!["setting_pushName".into()],
            operation: wa::syncd_mutation::SyncdOperation::Set,
            action_value: Some(wa::SyncActionValue::default()),
        };
        let (outcome, events) = run(&m);
        assert_eq!(outcome, AppStateDispatchOutcome::Unclaimed);
        assert!(events.is_empty());
    }
}
