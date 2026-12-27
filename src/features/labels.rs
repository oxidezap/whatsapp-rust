//! Labels (etiquetas) via app state sync (syncd).
//!
//! Mirrors WhatsApp Web's `WAWebLabel*`. All label actions live in the
//! `regular` collection:
//! - `label_edit`    (index `["label_edit", labelId]`)         -> `LabelEditAction`
//! - `label_jid`     (index `["label_jid", labelId, chatJid]`) -> `LabelAssociationAction`
//! - `label_message` (index `["label_message", labelId, chatJid, messageId, fromMe, participant]`)
//!   -> `LabelAssociationAction`
//! - `label_sublist` (index `["label_sublist", predefinedId, chatJid]`)
//!   -> `LabelSublistUpdate` (inbound only; Set upserts, Remove deletes)
//!
//! Collection, action version, and index shape come from the generated
//! `schemas::{LABEL_EDIT, LABEL_JID}` registry, except `label_message`, which
//! WA Web names but no longer builds — see
//! [`schemas_unlisted::LABEL_MESSAGE`](wacore::appstate::schemas_unlisted::LABEL_MESSAGE).

use crate::appstate_sync::Mutation;
use crate::client::Client;
use crate::client::{AppStateDispatchOutcome, fingerprint_id, redact_jid};
use crate::features::chat_actions::AppStateError;
use log::debug;
use wacore::appstate::{schemas, schemas_unlisted};
use wacore::types::events::{
    AppStateSyncOrigin, Event, LabelAssociationUpdate, LabelEditUpdate, LabelSublistChange,
    LabelSublistUpdate, MessageLabelAssociationUpdate,
};
use wacore::types::labels::{ChatLabel, ChatLabelsView};
use wacore_binary::Jid;
use waproto::whatsapp as wa;

/// Dispatch inbound label mutations synced from a linked device, returning the
/// [`crate::client::AppStateDispatchOutcome`] for the semantic per-mutation
/// log line.
#[cfg(test)]
pub(crate) fn dispatch_label_mutation_outcome(
    event_bus: &wacore::types::events::CoreEventBus,
    m: &Mutation,
    sync_origin: AppStateSyncOrigin,
) -> AppStateDispatchOutcome {
    dispatch_label_mutation_outcome_with_clock(wacore::time::now_utc, event_bus, m, sync_origin)
}

pub(crate) fn dispatch_label_mutation_outcome_with_clock(
    now: impl FnOnce() -> wacore::time::Timestamp,
    event_bus: &wacore::types::events::CoreEventBus,
    m: &Mutation,
    sync_origin: AppStateSyncOrigin,
) -> AppStateDispatchOutcome {
    if m.index
        .first()
        .is_some_and(|kind| kind == schemas::LABEL_SUBLIST.name)
    {
        return dispatch_sublist_mutation(event_bus, m, sync_origin);
    }
    if m.operation != wa::syncd_mutation::SyncdOperation::Set || m.index.is_empty() {
        return AppStateDispatchOutcome::Unclaimed;
    }

    let kind = m.index[0].as_str();
    if !matches!(kind, "label_edit" | "label_jid" | "label_message") {
        return AppStateDispatchOutcome::Unclaimed;
    }

    let ts = m.action_value.as_ref().and_then(|v| v.timestamp);
    let action_timestamp = ts.and_then(wacore::time::from_millis);
    // Preserve the legacy epoch fallback for absence and local dispatch time
    // for an unrepresentable value. Only `action_timestamp` preserves absence;
    // its presence does not distinguish replayed mutations from live changes.
    let time = wacore::time::from_millis(ts.unwrap_or(0)).unwrap_or_else(now);

    let Some(label_id) = m.index.get(1).cloned() else {
        log::warn!("Skipping label mutation '{kind}': missing label id in index");
        return AppStateDispatchOutcome::Skipped("missing-label-id");
    };

    match kind {
        "label_edit" => {
            if let Some(val) = &m.action_value
                && let Some(act) = val.label_edit_action.as_option().cloned()
            {
                event_bus.dispatch(Event::LabelEditUpdate(
                    LabelEditUpdate::builder()
                        .label_id(label_id)
                        .timestamp(time)
                        .maybe_action_timestamp(action_timestamp)
                        .action(Box::new(act))
                        .sync_origin(sync_origin)
                        .build(),
                ));
                AppStateDispatchOutcome::Event("LabelEditUpdate")
            } else {
                AppStateDispatchOutcome::Malformed("LabelEditUpdate")
            }
        }
        "label_message" => {
            let Some(chat_jid) = parse_association_chat_jid(kind, &m.index) else {
                return AppStateDispatchOutcome::Skipped("bad-chat-jid");
            };
            // Empty is as unusable as absent: the id is what the association
            // hangs off, and an event carrying "" points at no message. The
            // outbound side rejects it for the same reason.
            let Some(message_id) = m.index.get(3).filter(|id| !id.is_empty()).cloned() else {
                log::warn!("Skipping label_message mutation: missing or empty message id in index");
                return AppStateDispatchOutcome::Skipped("missing-message-id");
            };
            if let Some(val) = &m.action_value
                && let Some(act) = val.label_association_action.as_option().cloned()
            {
                event_bus.dispatch(Event::MessageLabelAssociationUpdate(
                    MessageLabelAssociationUpdate::builder()
                        .label_id(label_id)
                        .chat_jid(chat_jid)
                        .message_id(message_id)
                        .timestamp(time)
                        .maybe_action_timestamp(action_timestamp)
                        .action(Box::new(act))
                        .sync_origin(sync_origin)
                        .build(),
                ));
                AppStateDispatchOutcome::Event("MessageLabelAssociationUpdate")
            } else {
                AppStateDispatchOutcome::Malformed("MessageLabelAssociationUpdate")
            }
        }
        "label_jid" => {
            let Some(chat_jid) = parse_association_chat_jid(kind, &m.index) else {
                return AppStateDispatchOutcome::Skipped("bad-chat-jid");
            };
            if let Some(val) = &m.action_value
                && let Some(act) = val.label_association_action.as_option().cloned()
            {
                event_bus.dispatch(Event::LabelAssociationUpdate(
                    LabelAssociationUpdate::builder()
                        .label_id(label_id)
                        .chat_jid(chat_jid)
                        .timestamp(time)
                        .maybe_action_timestamp(action_timestamp)
                        .action(Box::new(act))
                        .sync_origin(sync_origin)
                        .build(),
                ));
                AppStateDispatchOutcome::Event("LabelAssociationUpdate")
            } else {
                AppStateDispatchOutcome::Malformed("LabelAssociationUpdate")
            }
        }
        _ => AppStateDispatchOutcome::Unclaimed,
    }
}

fn dispatch_sublist_mutation(
    event_bus: &wacore::types::events::CoreEventBus,
    m: &Mutation,
    sync_origin: AppStateSyncOrigin,
) -> AppStateDispatchOutcome {
    // WAWebLabelSublistSync keys an upsert/removal by predefinedId + chatJid.
    // Use the signed integer namespace of LabelEditAction.predefinedId, not
    // ListType or an allowlist of the currently known predefined IDs.
    let Some(predefined_id) = m.index.get(1).and_then(|id| id.parse::<i32>().ok()) else {
        return AppStateDispatchOutcome::Skipped("bad-predefined-id");
    };
    let Some(chat_jid) = parse_association_chat_jid("label_sublist", &m.index) else {
        return AppStateDispatchOutcome::Skipped("bad-chat-jid");
    };
    let change = if m.operation == wa::syncd_mutation::SyncdOperation::Remove {
        // Remove's builder carries an empty action value. Never require a
        // subListId here or mistake Set(subListId=0) for this operation.
        LabelSublistChange::Remove
    } else if m.operation == wa::syncd_mutation::SyncdOperation::Set {
        let Some(sub_list_id) = m
            .action_value
            .as_ref()
            .and_then(|value| value.label_sublist_action.as_option())
            .and_then(|action| action.sub_list_id)
        else {
            return AppStateDispatchOutcome::Malformed("LabelSublistUpdate");
        };
        LabelSublistChange::Upsert { sub_list_id }
    } else {
        return AppStateDispatchOutcome::Unclaimed;
    };
    let action_timestamp = m
        .action_value
        .as_ref()
        .and_then(|value| value.timestamp)
        .and_then(wacore::time::from_millis);
    event_bus.dispatch(Event::LabelSublistUpdate(
        LabelSublistUpdate::builder()
            .predefined_id(predefined_id)
            .chat_jid(chat_jid)
            .change(change)
            .maybe_action_timestamp(action_timestamp)
            .sync_origin(sync_origin)
            .build(),
    ));
    AppStateDispatchOutcome::Event("LabelSublistUpdate")
}

/// Association and sublist actions carry the chat JID at index position 2. Returns
/// `None` (with a warning) when it is missing or unparseable, so the caller can
/// claim the mutation without emitting a half-formed event.
fn parse_association_chat_jid(kind: &str, index: &[String]) -> Option<Jid> {
    match index.get(2) {
        Some(s) => match s.parse() {
            Ok(jid) => Some(jid),
            Err(_) => {
                // Fingerprinted: `s` failed JID validation, so it is
                // untrusted wire input — never logged verbatim.
                log::warn!(
                    "Skipping {kind} mutation: malformed chat JID ({})",
                    fingerprint_id(s)
                );
                None
            }
        },
        None => {
            log::warn!("Skipping {kind} mutation: missing chat JID in index");
            None
        }
    }
}

/// The resync verdict and the resulting persisted [`ChatLabelsView`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChatLabelsRebuild {
    pub view: ChatLabelsView,
    pub report: crate::features::AppStateResyncReport,
}

impl ChatLabelsRebuild {
    /// True when there is a verified `Synced` view and the report has no
    /// unfinished collections.
    pub fn is_complete(&self) -> bool {
        self.report.all_synced() && self.view.is_synced()
    }
}

/// Access via `client.labels()`.
pub struct Labels<'a> {
    client: &'a Client,
}

/// Label reads and writes bound to one authenticated connection of this client.
///
/// Obtain this before reading the view used to validate a write. Once the
/// connection retires, create a new guard and validate again. A stale error
/// never means a patch was sent on the replacement connection. A patch already
/// sent on the old connection may have been accepted, including when a timeout
/// or cancellation prevents its answer from reaching the caller. Reconcile the
/// view before deciding whether to retry.
pub struct GuardedLabels<'a> {
    pub(crate) scope: crate::client::BoundConnection<'a>,
}

/// Whether the accepted label patch was followed by a complete app-state sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LabelWriteOutcome {
    /// The follow-up sync completed and the verified label projection advanced
    /// past the patch's base version on the captured connection.
    Synced,
    /// The patch was accepted, but the projection was not verified as current.
    /// Reconcile the view before treating the write as visible or retrying it.
    SyncPending,
}

/// One chat-label association to apply in a guarded batch.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum ChatLabelChange<'a> {
    /// Add one association.
    Add {
        label_id: &'a str,
        chat_jid: &'a Jid,
    },
    /// Remove one association.
    Remove {
        label_id: &'a str,
        chat_jid: &'a Jid,
    },
}

impl GuardedLabels<'_> {
    /// Read the persisted custom-only view while this guard is current. This
    /// does not fetch changes from the server; a synced view can predate this
    /// connection.
    pub async fn view(&self) -> Result<ChatLabelsView, AppStateError> {
        self.ensure_current()?;
        let view = self.scope.client.labels().view().await;
        self.ensure_current()?;
        view
    }

    /// Read all persisted chat labels (including predefined, favorites, and
    /// system lists) and all persisted memberships while this guard is current.
    /// This does not fetch changes from the server; a synced view can predate
    /// this connection.
    pub async fn view_all(&self) -> Result<ChatLabelsView, AppStateError> {
        self.ensure_current()?;
        let view = self.scope.client.labels().view_all().await;
        self.ensure_current()?;
        view
    }

    /// Rebuild an uninitialized projection on this connection.
    ///
    /// The projection is checked after reserving its collection. A synced or
    /// partial projection is returned with an empty report and no request is
    /// sent. A partial projection can finish through incremental app-state sync.
    ///
    /// A reservation timeout or missing decode keys reports the collection as
    /// retryable. Normal app-state sync handles requesting missing keys.
    ///
    /// Returns [`AppStateError::StaleConnection`] if the connection retires
    /// during the operation. Pages already committed remain available to sync
    /// on the next connection. Inspect [`ChatLabelsRebuild::is_complete`] to
    /// check whether the returned projection is ready to use.
    pub async fn rebuild_if_uninitialized(&self) -> Result<ChatLabelsRebuild, AppStateError> {
        self.scope.client.rebuild_uninitialized_labels(self).await
    }

    /// Write a legacy name/color definition on the captured connection.
    /// Use [`Self::write_label`] to retain list metadata when renaming.
    pub async fn create_label(
        &self,
        label_id: &str,
        name: &str,
        color: i32,
    ) -> Result<LabelWriteOutcome, AppStateError> {
        let outcome = self
            .scope
            .client
            .labels()
            .create_label_in_scope(label_id, name, color, Some(self))
            .await?;
        Ok(self.confirm_write(outcome).await)
    }

    /// Create or replace the complete label definition on the captured connection.
    ///
    /// Clone the label from [`Self::view`], edit its fields and write it back to
    /// rename without dropping metadata. Optional fields preserve their presence
    /// on the wire. An unknown `list_type` returns `InvalidRequest` before I/O.
    /// `action_timestamp_ms` is read metadata, replaced with the current action time.
    ///
    /// For a new list, use [`ChatLabel::custom`]. This is an upsert by ID, so
    /// coordinate ID allocation with other writers to avoid replacing a list.
    /// Returns [`AppStateError::StaleConnection`] if the captured connection
    /// retires before the patch is accepted. Reconcile before retrying.
    ///
    /// ```no_run
    /// # async fn rename(client: &whatsapp_rust::Client, id: &str, name: &str)
    /// # -> Result<Option<whatsapp_rust::LabelWriteOutcome>, whatsapp_rust::AppStateError> {
    /// let guard = client.labels().guard()?;
    /// let view = guard.view().await?;
    /// let Some(mut label) = view.label(id).cloned() else {
    ///     return Ok(None);
    /// };
    /// label.name = name.to_owned();
    /// guard.write_label(&label).await.map(Some)
    /// # }
    /// ```
    pub async fn write_label(&self, label: &ChatLabel) -> Result<LabelWriteOutcome, AppStateError> {
        self.ensure_current()?;
        let outcome = self
            .scope
            .client
            .labels()
            .write_label_in_scope(label, Some(self))
            .await?;
        Ok(self.confirm_write(outcome).await)
    }

    /// Delete a label on the captured connection.
    pub async fn delete_label(&self, label_id: &str) -> Result<LabelWriteOutcome, AppStateError> {
        let outcome = self
            .scope
            .client
            .labels()
            .delete_label_in_scope(label_id, Some(self))
            .await?;
        Ok(self.confirm_write(outcome).await)
    }

    /// Associate a label with a chat on the captured connection.
    pub async fn add_chat_label(
        &self,
        label_id: &str,
        chat_jid: &Jid,
    ) -> Result<LabelWriteOutcome, AppStateError> {
        let outcome = self
            .scope
            .client
            .labels()
            .send_association(label_id, chat_jid, true, Some(self))
            .await?;
        Ok(self.confirm_write(outcome).await)
    }

    /// Remove a chat association on the captured connection.
    pub async fn remove_chat_label(
        &self,
        label_id: &str,
        chat_jid: &Jid,
    ) -> Result<LabelWriteOutcome, AppStateError> {
        let outcome = self
            .scope
            .client
            .labels()
            .send_association(label_id, chat_jid, false, Some(self))
            .await?;
        Ok(self.confirm_write(outcome).await)
    }

    /// Apply distinct chat-label changes in one app-state patch.
    ///
    /// Returns `InvalidRequest` for an empty batch or repeated wire indexes.
    pub async fn apply_chat_labels(
        &self,
        changes: &[ChatLabelChange<'_>],
    ) -> Result<LabelWriteOutcome, AppStateError> {
        self.ensure_current()?;
        if changes.is_empty() {
            return Err(AppStateError::InvalidRequest(
                "label batch cannot be empty".into(),
            ));
        }
        let mut seen = std::collections::HashSet::with_capacity(changes.len());
        let mut indexes = Vec::with_capacity(changes.len());
        for change in changes {
            let (label_id, chat_jid, labeled) = match *change {
                ChatLabelChange::Add { label_id, chat_jid } => (label_id, chat_jid, true),
                ChatLabelChange::Remove { label_id, chat_jid } => (label_id, chat_jid, false),
            };
            if label_id.is_empty() {
                return Err(AppStateError::InvalidRequest(
                    "label_id cannot be empty".into(),
                ));
            }
            let chat = chat_jid.to_string();
            if !seen.insert((label_id, chat.clone())) {
                return Err(AppStateError::InvalidRequest(
                    "duplicate label association in batch".into(),
                ));
            }
            indexes.push((
                crate::features::chat_actions::build_action_index(
                    &schemas::LABEL_JID,
                    &[label_id, &chat],
                )?,
                labeled,
            ));
        }
        let now = self.scope.client.runtime.wall_time_millis();
        let added = association_value(true, now);
        let removed = association_value(false, now);
        let mutations = self
            .scope
            .client
            .encode_app_state_mutations(indexes.iter().map(|(index, labeled)| {
                (
                    index.as_slice(),
                    if *labeled { &added } else { &removed },
                    schemas::LABEL_JID.version as i32,
                    wa::syncd_mutation::SyncdOperation::SET,
                )
            }))
            .await;
        self.ensure_current()?;
        let outcome = self
            .scope
            .client
            .send_encoded_app_state_mutations(
                schemas::LABEL_JID.collection.as_str(),
                mutations?,
                Some(&self.scope),
            )
            .await?;
        Ok(self.confirm_write(outcome).await)
    }

    async fn confirm_write(&self, outcome: crate::client::PatchSendOutcome) -> LabelWriteOutcome {
        if outcome.sync != wacore::sync_engine::app_state::SyncOutcome::Completed
            || self.ensure_current().is_err()
        {
            return LabelWriteOutcome::SyncPending;
        }
        let view = self
            .scope
            .client
            .persistence_manager
            .read_chat_labels()
            .await;
        let version = match view {
            Ok(view) => view.verified_version(),
            Err(error) => {
                log::warn!(
                    "Unable to verify the label projection after an accepted patch: {}",
                    wacore::diagnostics::ErrorSummary(&error)
                );
                None
            }
        };
        if self.ensure_current().is_ok()
            && version.is_some_and(|version| version > outcome.base_version)
        {
            LabelWriteOutcome::Synced
        } else {
            LabelWriteOutcome::SyncPending
        }
    }

    pub(crate) fn ensure_current(&self) -> Result<(), AppStateError> {
        self.scope
            .ensure_current()
            .map_err(|_| AppStateError::StaleConnection)
    }
}

impl<'a> Labels<'a> {
    pub(crate) fn new(client: &'a Client) -> Self {
        Self { client }
    }

    /// Bind label operations to the current authenticated connection. Capture
    /// this before reading or validating state, and discard it after reconnect.
    pub fn guard(&self) -> Result<GuardedLabels<'a>, AppStateError> {
        let scope = self
            .client
            .capture_connection_scope()
            .map_err(|error| match error {
                crate::client::ClientError::StaleConnectionGeneration => {
                    AppStateError::StaleConnection
                }
                _ => AppStateError::NotConnected,
            })?;
        Ok(GuardedLabels { scope })
    }

    /// Read custom chat labels and current chat memberships at the persisted,
    /// verified `regular` app-state collection position.
    ///
    /// Check [`ChatLabelsView::sync_state`] (or [`ChatLabelsView::is_synced`] /
    /// [`ChatLabelsView::is_complete_empty`]) to distinguish a confirmed empty
    /// collection (`Synced { version: 0 }`) from an uninitialized store or an
    /// unfinished multi-page rebuild (`Partial { version }`).
    pub async fn view(&self) -> Result<ChatLabelsView, AppStateError> {
        self.client
            .persistence_manager
            .read_chat_labels()
            .await
            .map_err(|error| AppStateError::Internal(Box::new(error)))
    }

    /// Read all persisted chat labels (including predefined, favorites, and
    /// system lists) and all persisted chat memberships at the persisted,
    /// verified `regular` app-state collection position.
    ///
    /// Use [`ChatLabel::is_custom`] or [`ChatLabel::list_type_enum`] to narrow
    /// the returned definitions when needed. Check [`ChatLabelsView::sync_state`]
    /// (or [`ChatLabelsView::is_synced`] / [`ChatLabelsView::is_complete_empty`])
    /// to distinguish a confirmed empty collection (`Synced { version: 0 }`)
    /// from an uninitialized store or an unfinished multi-page rebuild
    /// (`Partial { version }`).
    pub async fn view_all(&self) -> Result<ChatLabelsView, AppStateError> {
        self.client
            .persistence_manager
            .read_all_chat_labels()
            .await
            .map_err(|error| AppStateError::Internal(Box::new(error)))
    }

    /// Rebuild `regular` from the server's snapshot and return both the resync
    /// verdict and the resulting [`ChatLabelsView`].
    ///
    /// Inspect [`ChatLabelsRebuild::is_complete`] (and [`ChatLabelsRebuild::report`])
    /// rather than relying on `view.is_synced()` alone: if another writer held
    /// `regular` and the resync stood down without clearing the old baseline,
    /// `report.all_synced()` is `false` even while the prior projection remains `Synced`.
    pub async fn rebuild(&self) -> Result<ChatLabelsRebuild, AppStateError> {
        let report = self
            .client
            .resync_app_state(
                [wacore::appstate::patch_decode::WAPatchName::Regular],
                crate::features::AppStateResyncMode::Snapshot,
            )
            .await?;
        let view = self.view().await?;
        Ok(ChatLabelsRebuild { view, report })
    }

    /// Write a legacy name/color definition, replacing the entry keyed by `label_id`.
    /// Use [`Self::write_label`] with [`ChatLabel::custom`] for a chat list, or
    /// with a definition read from [`Self::view`] to retain metadata on rename.
    ///
    /// `color` is a palette index, not RGB. Legacy Android/iPhone palettes have
    /// indices `0..=19`; the newer list-pill palette has `0..=21`, reserving `0`
    /// and `10` for AI lists. Appearance depends on the receiving client's UI.
    pub async fn create_label(
        &self,
        label_id: &str,
        name: &str,
        color: i32,
    ) -> Result<(), AppStateError> {
        self.create_label_in_scope(label_id, name, color, None)
            .await
            .map(|_| ())
    }

    async fn create_label_in_scope(
        &self,
        label_id: &str,
        name: &str,
        color: i32,
        guard: Option<&GuardedLabels<'_>>,
    ) -> Result<crate::client::PatchSendOutcome, AppStateError> {
        let mut label = ChatLabel::new(label_id, name);
        label.color = Some(color);
        self.write_label_in_scope(&label, guard).await
    }

    /// Create or replace a complete label definition. Use [`Self::guard`] before
    /// reading the definition used to validate a write across reconnects.
    /// See [`GuardedLabels::write_label`] for field and allocation semantics.
    pub async fn write_label(&self, label: &ChatLabel) -> Result<(), AppStateError> {
        self.write_label_in_scope(label, None).await.map(|_| ())
    }

    async fn write_label_in_scope(
        &self,
        label: &ChatLabel,
        guard: Option<&GuardedLabels<'_>>,
    ) -> Result<crate::client::PatchSendOutcome, AppStateError> {
        if let Some(guard) = guard {
            guard.ensure_current()?;
        }
        if label.id.is_empty() {
            return Err(AppStateError::InvalidRequest(
                "label_id cannot be empty".into(),
            ));
        }
        if label.name.is_empty() {
            return Err(AppStateError::InvalidRequest(
                "label name cannot be empty".into(),
            ));
        }
        let list_type = label
            .list_type
            .map(|_| {
                label.list_type_enum().ok_or_else(|| {
                    AppStateError::InvalidRequest(
                        "unknown label list_type cannot be encoded".into(),
                    )
                })
            })
            .transpose()?;
        debug!(
            "Setting label {} (name_len={}, color={:?})",
            fingerprint_id(&label.id),
            label.name.len(),
            label.color,
        );
        let value = {
            let mut proto = wa::SyncActionValue::default();
            proto.label_edit_action = waproto::protobuf::MessageField::some({
                let mut proto = wa::sync_action_value::LabelEditAction::default();
                proto.name = Some(label.name.clone());
                proto.color = label.color;
                proto.predefined_id = label.predefined_id;
                proto.deleted = Some(false);
                proto.order_index = label.order_index;
                proto.is_active = label.is_active;
                proto.r#type = list_type;
                proto.is_immutable = label.is_immutable;
                proto.mute_end_time_ms = label.mute_end_time_ms;
                proto
            });
            proto.timestamp = Some(self.client.runtime.wall_time_millis());
            proto
        };
        self.send_label_action(&schemas::LABEL_EDIT, &[&label.id], &value, guard)
            .await
    }

    /// Delete a label. Chats keep their association rows; WA Web prunes them
    /// from the local DB on receipt of the delete.
    pub async fn delete_label(&self, label_id: &str) -> Result<(), AppStateError> {
        self.delete_label_in_scope(label_id, None).await.map(|_| ())
    }

    async fn delete_label_in_scope(
        &self,
        label_id: &str,
        guard: Option<&GuardedLabels<'_>>,
    ) -> Result<crate::client::PatchSendOutcome, AppStateError> {
        if label_id.is_empty() {
            return Err(AppStateError::InvalidRequest(
                "label_id cannot be empty".into(),
            ));
        }
        debug!("Deleting label {}", fingerprint_id(label_id));
        let value = {
            let mut proto = wa::SyncActionValue::default();
            proto.label_edit_action = waproto::protobuf::MessageField::some({
                let mut proto = wa::sync_action_value::LabelEditAction::default();
                proto.deleted = Some(true);
                proto
            });
            proto.timestamp = Some(self.client.runtime.wall_time_millis());
            proto
        };
        self.send_label_action(&schemas::LABEL_EDIT, &[label_id], &value, guard)
            .await
    }

    /// Associate a label with a chat.
    pub async fn add_chat_label(
        &self,
        label_id: &str,
        chat_jid: &Jid,
    ) -> Result<(), AppStateError> {
        self.send_association(label_id, chat_jid, true, None)
            .await
            .map(|_| ())
    }

    /// Remove a label association from a chat.
    pub async fn remove_chat_label(
        &self,
        label_id: &str,
        chat_jid: &Jid,
    ) -> Result<(), AppStateError> {
        self.send_association(label_id, chat_jid, false, None)
            .await
            .map(|_| ())
    }

    /// Associate a label with a single message.
    ///
    /// Distinct from [`add_chat_label`](Self::add_chat_label): the association
    /// is keyed by the message as well as the chat, under the `label_message`
    /// action. WA Web no longer builds this mutation (its action table lists
    /// only the chat association), so the schema is declared out of the
    /// generated registry — see
    /// [`schemas_unlisted::LABEL_MESSAGE`](wacore::appstate::schemas_unlisted::LABEL_MESSAGE)
    /// for the evidence behind its collection, version and index.
    ///
    /// One message per mutation, mirroring the wire: every message-scoped syncd
    /// action keys on a single message key, so labelling several messages means
    /// calling this once each.
    pub async fn add_message_label(
        &self,
        label_id: &str,
        chat_jid: &Jid,
        message_id: &crate::MessageId,
    ) -> Result<(), AppStateError> {
        self.send_message_association(label_id, chat_jid, message_id, true)
            .await
    }

    /// Remove a label association from a single message.
    pub async fn remove_message_label(
        &self,
        label_id: &str,
        chat_jid: &Jid,
        message_id: &crate::MessageId,
    ) -> Result<(), AppStateError> {
        self.send_message_association(label_id, chat_jid, message_id, false)
            .await
    }

    async fn send_association(
        &self,
        label_id: &str,
        chat_jid: &Jid,
        labeled: bool,
        guard: Option<&GuardedLabels<'_>>,
    ) -> Result<crate::client::PatchSendOutcome, AppStateError> {
        if label_id.is_empty() {
            return Err(AppStateError::InvalidRequest(
                "label_id cannot be empty".into(),
            ));
        }
        debug!(
            "{} label {} {} chat {}",
            if labeled { "Adding" } else { "Removing" },
            fingerprint_id(label_id),
            if labeled { "to" } else { "from" },
            redact_jid(chat_jid),
        );
        let chat = chat_jid.to_string();
        self.send_label_action(
            &schemas::LABEL_JID,
            &[label_id, chat.as_str()],
            &association_value(labeled, self.client.runtime.wall_time_millis()),
            guard,
        )
        .await
    }

    async fn send_label_action(
        &self,
        schema: &schemas::Schema,
        args: &[&str],
        value: &wa::SyncActionValue,
        guard: Option<&GuardedLabels<'_>>,
    ) -> Result<crate::client::PatchSendOutcome, AppStateError> {
        let index = crate::features::chat_actions::build_action_index(schema, args)?;
        self.client
            .send_app_state_mutation_in_scope(
                schema.collection.as_str(),
                &index,
                value,
                schema.version as i32,
                wa::syncd_mutation::SyncdOperation::SET,
                guard.map(|guard| &guard.scope),
            )
            .await
    }

    async fn send_message_association(
        &self,
        label_id: &str,
        chat_jid: &Jid,
        message_id: &crate::MessageId,
        labeled: bool,
    ) -> Result<(), AppStateError> {
        if label_id.is_empty() {
            return Err(AppStateError::InvalidRequest(
                "label_id cannot be empty".into(),
            ));
        }
        debug!(
            "{} label {} {} message {} in {}",
            if labeled { "Adding" } else { "Removing" },
            fingerprint_id(label_id),
            if labeled { "to" } else { "from" },
            fingerprint_id(message_id.as_str()),
            redact_jid(chat_jid),
        );
        let chat = chat_jid.to_string();
        self.client
            .send_app_state_action(
                &schemas_unlisted::LABEL_MESSAGE,
                // The message-key tail is pinned to its defaults: no source —
                // WA Web's protobuf action table, whatsmeow, or Baileys — shows
                // `label_message` carrying a set `fromMe` or a participant, and
                // guessing one would key the association off a row the server
                // does not have.
                &[label_id, chat.as_str(), message_id.as_str(), "0", "0"],
                &association_value(labeled, self.client.runtime.wall_time_millis()),
            )
            .await
    }
}

fn association_value(labeled: bool, timestamp_ms: i64) -> wa::SyncActionValue {
    {
        let mut proto = wa::SyncActionValue::default();
        proto.label_association_action = waproto::protobuf::MessageField::some({
            let mut proto = wa::sync_action_value::LabelAssociationAction::default();
            proto.labeled = Some(labeled);
            proto
        });
        proto.timestamp = Some(timestamp_ms);
        proto
    }
}

impl Client {
    pub fn labels(&self) -> Labels<'_> {
        Labels::new(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::chat_actions::capture_app_state_mutation as capture;
    use std::sync::{Arc, Mutex};
    use wacore::appstate::schemas_unlisted::LABEL_MESSAGE;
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

    fn set_mutation(index: Vec<&str>, value: wa::SyncActionValue) -> Mutation {
        Mutation {
            index: index.into_iter().map(String::from).collect(),
            operation: wa::syncd_mutation::SyncdOperation::Set,
            action_value: Some(value),
        }
    }

    fn run(m: &Mutation) -> (AppStateDispatchOutcome, Vec<Arc<Event>>) {
        let bus = CoreEventBus::new();
        let rec = Arc::new(Recorder::default());
        bus.subscribe_handler(rec.clone()).detach();
        let outcome =
            dispatch_label_mutation_outcome(&bus, &m.clone(), AppStateSyncOrigin::Incremental);
        let events = rec.events.lock().unwrap().clone();
        (outcome, events)
    }

    fn sublist_mutation(sub_list_id: Option<i32>) -> Mutation {
        // WAWebLabelSublistSync, verified WA 2.3000.1045368834:
        // regular/version 1, [label_sublist, predefinedId, chatJid].
        // predefinedId 11 is the lead parent, not ListType::AiResponding.
        let mut value = wa::SyncActionValue::default();
        value
            .label_sublist_action
            .get_or_insert_default()
            .sub_list_id = sub_list_id;
        set_mutation(
            vec!["label_sublist", "11", "12025550111@s.whatsapp.net"],
            value,
        )
    }

    #[test]
    fn label_sublist_preserves_ids_timestamps_and_sync_provenance() {
        for sub_list_id in [i32::MIN, 0, 2, i32::MAX] {
            for raw_timestamp in [
                None,
                Some(0),
                Some(1_700_000_000_123),
                Some(i64::MIN),
                Some(i64::MAX),
            ] {
                for full_sync in [false, true] {
                    let mut mutation = sublist_mutation(Some(sub_list_id));
                    mutation.index[1] = "2147483647".into();
                    mutation.index[2] = "120363000000000042@lid".into();
                    mutation.action_value.as_mut().unwrap().timestamp = raw_timestamp;
                    let bus = CoreEventBus::new();
                    let recorder = Arc::new(Recorder::default());
                    let _subscription = bus.subscribe_handler(recorder.clone());
                    for operation in [
                        wa::syncd_mutation::SyncdOperation::Set,
                        wa::syncd_mutation::SyncdOperation::Remove,
                    ] {
                        mutation.operation = operation;
                        assert_eq!(
                            dispatch_label_mutation_outcome(
                                &bus,
                                &mutation,
                                AppStateSyncOrigin::from_full_sync(full_sync)
                            ),
                            AppStateDispatchOutcome::Event("LabelSublistUpdate")
                        );
                    }
                    let events = recorder.events.lock().unwrap();
                    assert_eq!(events.len(), 2);
                    for (index, event) in events.iter().enumerate() {
                        let Event::LabelSublistUpdate(update) = &**event else {
                            panic!("wrong event: {event:?}")
                        };
                        assert_eq!(update.predefined_id, i32::MAX);
                        assert_eq!(update.chat_jid.to_string(), "120363000000000042@lid");
                        assert_eq!(
                            update.action_timestamp,
                            raw_timestamp.and_then(wacore::time::from_millis)
                        );
                        assert_eq!(update.sync_origin.is_full_sync(), full_sync);
                        assert_eq!(
                            update.change,
                            if index == 0 {
                                LabelSublistChange::Upsert { sub_list_id }
                            } else {
                                LabelSublistChange::Remove
                            }
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn label_sublist_set_requires_a_value_but_remove_does_not() {
        let mut absent = sublist_mutation(None);
        let mut no_action = absent.clone();
        no_action.action_value = Some(wa::SyncActionValue::default());
        let mut no_value = absent.clone();
        no_value.action_value = None;
        for mutation in [&mut absent, &mut no_action, &mut no_value] {
            let (outcome, events) = run(mutation);
            assert_eq!(
                outcome,
                AppStateDispatchOutcome::Malformed("LabelSublistUpdate")
            );
            assert!(events.is_empty());
            mutation.operation = wa::syncd_mutation::SyncdOperation::Remove;
            let (outcome, events) = run(mutation);
            assert_eq!(
                outcome,
                AppStateDispatchOutcome::Event("LabelSublistUpdate")
            );
            let Event::LabelSublistUpdate(update) = &*events[0] else {
                panic!("wrong event")
            };
            assert_eq!(update.change, LabelSublistChange::Remove);
            assert_eq!(update.action_timestamp, None);
        }
    }

    #[test]
    fn label_sublist_rejects_unusable_keys_without_partial_events() {
        for index in [
            vec!["label_sublist"],
            vec!["label_sublist", ""],
            vec!["label_sublist", "NaN", "12025550111@s.whatsapp.net"],
            vec!["label_sublist", "2147483648", "12025550111@s.whatsapp.net"],
            vec!["label_sublist", "1.5", "12025550111@s.whatsapp.net"],
            vec!["label_sublist", "11"],
            vec!["label_sublist", "11", ""],
            vec!["label_sublist", "11", "not a jid"],
        ] {
            for operation in [
                wa::syncd_mutation::SyncdOperation::Set,
                wa::syncd_mutation::SyncdOperation::Remove,
            ] {
                let mut mutation = sublist_mutation(Some(2));
                mutation.index = index.iter().map(|s| (*s).into()).collect();
                mutation.operation = operation;
                let (outcome, events) = run(&mutation);
                assert!(
                    matches!(outcome, AppStateDispatchOutcome::Skipped(_)),
                    "{index:?}"
                );
                assert!(events.is_empty(), "{index:?}");
            }
        }
    }

    #[test]
    fn label_sublist_replay_replaces_then_removes_without_label_assignment() {
        let mut state = std::collections::HashMap::new();
        for sub_list_id in [Some(1), Some(1), Some(0), Some(-1), None, None] {
            let mut mutation = sublist_mutation(sub_list_id);
            // As with existing label handlers, future index suffixes do not
            // erase the fields this version understands.
            mutation.index.push("future-extension".into());
            if sub_list_id.is_none() {
                mutation.operation = wa::syncd_mutation::SyncdOperation::Remove;
                mutation.action_value = None;
            }
            let (_, events) = run(&mutation);
            assert_eq!(events.len(), 1);
            let Event::LabelSublistUpdate(update) = &*events[0] else {
                panic!("must not fabricate a parent-label event")
            };
            let key = (update.predefined_id, update.chat_jid.clone());
            match update.change {
                LabelSublistChange::Upsert { sub_list_id } => {
                    state.insert(key.clone(), sub_list_id);
                }
                LabelSublistChange::Remove => {
                    state.remove(&key);
                }
                _ => panic!("unexpected future sublist change"),
            }
            assert_eq!(state.get(&key).copied(), sub_list_id);
        }
        for kind in [
            "label_jid",
            "label_edit",
            "label_message",
            "label_reordering",
        ] {
            let mut mutation = sublist_mutation(Some(2));
            mutation.index[0] = kind.into();
            mutation.operation = wa::syncd_mutation::SyncdOperation::Remove;
            let (outcome, events) = run(&mutation);
            assert_eq!(outcome, AppStateDispatchOutcome::Unclaimed);
            assert!(events.is_empty());
        }
    }

    #[test]
    fn label_timestamps_preserve_presence_and_legacy_fallbacks() {
        let epoch = wacore::time::from_millis(0).unwrap();
        let valid = wacore::time::from_millis(1_700_000_000_123).unwrap();
        for (raw, expected) in [
            (None, None),
            (Some(0), Some(epoch)),
            (Some(1_700_000_000_123), Some(valid)),
            (Some(i64::MIN), None),
            (Some(i64::MAX), None),
        ] {
            for from_full_sync in [false, true] {
                for index in [
                    vec!["label_edit", "5"],
                    vec!["label_jid", "5", "12025550111@s.whatsapp.net"],
                    vec![
                        "label_message",
                        "5",
                        "12025550111@s.whatsapp.net",
                        "MSGID",
                        "0",
                        "0",
                    ],
                ] {
                    let kind = index[0];
                    let mut mutation = set_mutation(index, wa::SyncActionValue::default());
                    let value = mutation.action_value.as_mut().unwrap();
                    value.timestamp = raw;
                    if kind == "label_edit" {
                        value.label_edit_action =
                            waproto::protobuf::MessageField::some(Default::default());
                    } else {
                        value.label_association_action =
                            waproto::protobuf::MessageField::some(Default::default());
                        value
                            .label_association_action
                            .as_option_mut()
                            .unwrap()
                            .labeled = Some(true);
                    }
                    let bus = CoreEventBus::new();
                    let rec = Arc::new(Recorder::default());
                    bus.subscribe_handler(rec.clone()).detach();
                    let before = wacore::time::now_utc();
                    let outcome = dispatch_label_mutation_outcome(
                        &bus,
                        &mutation,
                        AppStateSyncOrigin::from_full_sync(from_full_sync),
                    );
                    let after = wacore::time::now_utc();
                    let events = rec.events.lock().unwrap();
                    assert_eq!(events.len(), 1, "{kind} {raw:?}");
                    let (name, timestamp, full_sync, json) = match &*events[0] {
                        Event::LabelEditUpdate(u) => (
                            "LabelEditUpdate",
                            u.timestamp,
                            u.sync_origin.is_full_sync(),
                            serde_json::to_value(u).unwrap(),
                        ),
                        Event::LabelAssociationUpdate(u) => (
                            "LabelAssociationUpdate",
                            u.timestamp,
                            u.sync_origin.is_full_sync(),
                            serde_json::to_value(u).unwrap(),
                        ),
                        Event::MessageLabelAssociationUpdate(u) => (
                            "MessageLabelAssociationUpdate",
                            u.timestamp,
                            u.sync_origin.is_full_sync(),
                            serde_json::to_value(u).unwrap(),
                        ),
                        other => panic!("unexpected event: {other:?}"),
                    };
                    assert_eq!(outcome, AppStateDispatchOutcome::Event(name));
                    assert_eq!(full_sync, from_full_sync);
                    assert_eq!(
                        json.get("action_timestamp"),
                        Some(&serde_json::to_value(expected).unwrap()),
                        "{kind} {raw:?}"
                    );
                    match raw {
                        None | Some(0) => assert_eq!(timestamp, epoch),
                        Some(1_700_000_000_123) => assert_eq!(timestamp, valid),
                        _ => assert!(timestamp >= before && timestamp <= after),
                    }
                }
            }
        }
    }

    #[test]
    fn label_edit_dispatches_update() {
        let m = set_mutation(vec!["label_edit", "5"], {
            let mut proto = wa::SyncActionValue::default();
            proto.label_edit_action = waproto::protobuf::MessageField::some({
                let mut proto = wa::sync_action_value::LabelEditAction::default();
                proto.name = Some("Work".into());
                proto.color = Some(2);
                proto.deleted = Some(false);
                proto
            });
            proto.timestamp = Some(1000);
            proto
        });
        let (outcome, events) = run(&m);
        assert!(outcome != AppStateDispatchOutcome::Unclaimed);
        assert_eq!(events.len(), 1);
        match &*events[0] {
            Event::LabelEditUpdate(u) => {
                assert_eq!(u.label_id, "5");
                assert_eq!(u.action.name.as_deref(), Some("Work"));
                assert_eq!(u.action.color, Some(2));
                assert_eq!(u.action.deleted, Some(false));
            }
            other => panic!("expected LabelEditUpdate, got {other:?}"),
        }
    }

    #[test]
    fn label_jid_dispatches_association() {
        let m = set_mutation(vec!["label_jid", "5", "12025550111@s.whatsapp.net"], {
            let mut proto = wa::SyncActionValue::default();
            proto.label_association_action = waproto::protobuf::MessageField::some({
                let mut proto = wa::sync_action_value::LabelAssociationAction::default();
                proto.labeled = Some(true);
                proto
            });
            proto.timestamp = Some(1000);
            proto
        });
        let (outcome, events) = run(&m);
        assert!(outcome != AppStateDispatchOutcome::Unclaimed);
        assert_eq!(events.len(), 1);
        match &*events[0] {
            Event::LabelAssociationUpdate(u) => {
                assert_eq!(u.label_id, "5");
                assert_eq!(u.chat_jid.to_string(), "12025550111@s.whatsapp.net");
                assert_eq!(u.action.labeled, Some(true));
            }
            other => panic!("expected LabelAssociationUpdate, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn label_methods_reject_empty_id() {
        // Validation fires before any network/app-state work, so a key-less test
        // client still exercises the guard.
        let client = crate::test_utils::create_test_client().await;
        let jid: Jid = "12025550111@s.whatsapp.net".parse().unwrap();

        let err = client
            .labels()
            .create_label("", "Work", 0)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("label_id cannot be empty"));

        let err = client.labels().create_label("5", "", 0).await.unwrap_err();
        assert!(err.to_string().contains("label name cannot be empty"));

        let mut unknown_type = ChatLabel::custom("5", "Work");
        unknown_type.list_type = Some(12345);
        for label in [
            ChatLabel::custom("", "Work"),
            ChatLabel::custom("5", ""),
            unknown_type,
        ] {
            assert!(matches!(
                client.labels().write_label(&label).await,
                Err(AppStateError::InvalidRequest(_))
            ));
        }

        assert!(client.labels().delete_label("").await.is_err());
        assert!(client.labels().add_chat_label("", &jid).await.is_err());
        assert!(client.labels().remove_chat_label("", &jid).await.is_err());
    }

    /// The exact index `label_message` puts on the wire.
    ///
    /// `["label_message", labelId, chatJid, messageId, "0", "0"]` — the same
    /// bytes whatsmeow's `BuildLabelMessage` and Baileys' `addMessageLabel`
    /// send, on the `regular` collection at version 3. An index that drifts from
    /// this doesn't fail anywhere in CI; it corrupts the user's synced state.
    #[tokio::test]
    async fn message_label_index_and_value_match_the_wire() {
        let chat: Jid = "12025550111@s.whatsapp.net".parse().expect("test JID");
        let collection = LABEL_MESSAGE.collection.as_str();
        assert_eq!(collection, "regular");
        assert_eq!(LABEL_MESSAGE.version, 3);

        let added = capture(collection, {
            let chat = chat.clone();
            move |client| async move {
                client
                    .labels()
                    .add_message_label("5", &chat, &crate::MessageId::new("3EB0MSGID").unwrap())
                    .await
            }
        })
        .await;
        assert_eq!(
            added.index,
            vec![
                "label_message",
                "5",
                "12025550111@s.whatsapp.net",
                "3EB0MSGID",
                "0",
                "0",
            ]
        );
        assert_eq!(added.operation, wa::syncd_mutation::SyncdOperation::Set);
        assert_eq!(
            added
                .action_value
                .as_ref()
                .and_then(|v| v.label_association_action.as_option())
                .and_then(|a| a.labeled),
            Some(true),
            "the association rides on SyncActionValue.labelAssociationAction"
        );

        let removed = capture(collection, {
            let chat = chat.clone();
            move |client| async move {
                client
                    .labels()
                    .remove_message_label("5", &chat, &crate::MessageId::new("3EB0MSGID").unwrap())
                    .await
            }
        })
        .await;
        assert_eq!(
            removed.index, added.index,
            "removal is the same index with labeled=false, not a syncd Remove"
        );
        assert_eq!(removed.operation, wa::syncd_mutation::SyncdOperation::Set);
        assert_eq!(
            removed
                .action_value
                .as_ref()
                .and_then(|v| v.label_association_action.as_option())
                .and_then(|a| a.labeled),
            Some(false)
        );
    }

    /// What we emit, a linked device must be able to hand back.
    #[tokio::test]
    async fn message_label_round_trips_through_the_inbound_dispatch() {
        let chat: Jid = "12025550111@s.whatsapp.net".parse().expect("test JID");
        let mutation = capture(LABEL_MESSAGE.collection.as_str(), {
            let chat = chat.clone();
            move |client| async move {
                client
                    .labels()
                    .add_message_label("5", &chat, &crate::MessageId::new("3EB0MSGID").unwrap())
                    .await
            }
        })
        .await;

        let (outcome, events) = run(&mutation);
        assert!(outcome != AppStateDispatchOutcome::Unclaimed);
        assert_eq!(events.len(), 1);
        match &*events[0] {
            Event::MessageLabelAssociationUpdate(u) => {
                assert_eq!(u.label_id, "5");
                assert_eq!(u.chat_jid, chat);
                assert_eq!(u.message_id, "3EB0MSGID");
                assert_eq!(u.action.labeled, Some(true));
            }
            other => panic!("expected MessageLabelAssociationUpdate, got {other:?}"),
        }
    }

    #[test]
    fn message_label_index_rejects_a_wrong_argument_count() {
        use crate::features::chat_actions::build_action_index;
        // Five index parts are non-literal; anything else is a caller bug that
        // must surface before the mutation is encrypted and sent.
        assert!(build_action_index(&LABEL_MESSAGE, &["5", "1@s.whatsapp.net", "ID"]).is_err());
        assert!(
            build_action_index(
                &LABEL_MESSAGE,
                &["5", "1@s.whatsapp.net", "ID", "0", "0", "x"]
            )
            .is_err()
        );
        assert!(
            build_action_index(&LABEL_MESSAGE, &["5", "1@s.whatsapp.net", "ID", "0", "0"]).is_ok()
        );
    }

    #[tokio::test]
    async fn message_label_methods_reject_empty_ids() {
        let client = crate::test_utils::create_test_client().await;
        let jid: Jid = "12025550111@s.whatsapp.net".parse().unwrap();

        let err = client
            .labels()
            .add_message_label("", &jid, &crate::MessageId::new("MSGID").unwrap())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("label_id cannot be empty"));

        assert!(crate::MessageId::new("").is_err());

        assert!(
            client
                .labels()
                .remove_message_label("", &jid, &crate::MessageId::new("MSGID").unwrap())
                .await
                .is_err()
        );
    }

    #[test]
    fn message_label_missing_index_parts_are_claimed_but_not_dispatched() {
        for index in [
            vec!["label_message", "5"],
            vec!["label_message", "5", "not a jid", "MSGID", "0", "0"],
            vec!["label_message", "5", "12025550111@s.whatsapp.net"],
            // Present but empty: an association keyed off no message at all.
            vec![
                "label_message",
                "5",
                "12025550111@s.whatsapp.net",
                "",
                "0",
                "0",
            ],
        ] {
            let m = set_mutation(index.clone(), {
                let mut proto = wa::SyncActionValue::default();
                proto.label_association_action = waproto::protobuf::MessageField::some({
                    let mut proto = wa::sync_action_value::LabelAssociationAction::default();
                    proto.labeled = Some(true);
                    proto
                });
                proto
            });
            let (outcome, events) = run(&m);
            assert!(
                outcome != AppStateDispatchOutcome::Unclaimed,
                "{index:?} must not be retried by another handler"
            );
            assert!(events.is_empty(), "{index:?} must not emit a partial event");
        }
    }

    #[test]
    fn non_label_kind_is_not_claimed() {
        // A chat-action mutation must fall through so its own handler runs.
        let m = set_mutation(
            vec!["mute", "12025550111@s.whatsapp.net"],
            wa::SyncActionValue::default(),
        );
        let (outcome, events) = run(&m);
        assert_eq!(outcome, AppStateDispatchOutcome::Unclaimed);
        assert!(events.is_empty());
    }

    #[test]
    fn label_jid_with_malformed_chat_is_claimed_but_not_dispatched() {
        // Claimed (a non-`Unclaimed` outcome) so it isn't re-tried, but no event is emitted.
        let m = set_mutation(vec!["label_jid", "5", "not a jid"], {
            let mut proto = wa::SyncActionValue::default();
            proto.label_association_action = waproto::protobuf::MessageField::some({
                let mut proto = wa::sync_action_value::LabelAssociationAction::default();
                proto.labeled = Some(true);
                proto
            });
            proto
        });
        let (outcome, events) = run(&m);
        assert!(outcome != AppStateDispatchOutcome::Unclaimed);
        assert!(events.is_empty());
    }

    async fn setup_app_state_keys(
        client: &Client,
    ) -> (
        crate::AppStateKeyId,
        wacore::appstate::keys::ExpandedAppStateKeys,
    ) {
        let key_id = crate::AppStateKeyId::from_vec(b"label-test-key".to_vec());
        let master = [0x42u8; 32];
        let keys = wacore::appstate::keys::expand_app_state_keys(&master);
        client
            .persistence_manager
            .backend()
            .set_sync_key(
                &key_id,
                wacore::store::traits::AppStateSyncKey {
                    key_data: crate::AppStateKeyData::from_vec(master.to_vec()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        (key_id, keys)
    }

    fn encrypt_label_mutation(
        op: wa::syncd_mutation::SyncdOperation,
        index_json: &str,
        value: wa::SyncActionValue,
        keys: &wacore::appstate::keys::ExpandedAppStateKeys,
        key_id: &[u8],
    ) -> wa::SyncdMutation {
        use wacore::appstate::hash::{generate_content_mac, generate_index_mac};
        use wacore::libsignal::crypto::aes_256_cbc_encrypt_into;

        let index_mac = generate_index_mac(index_json.as_bytes(), keys.index.as_bytes());
        let plaintext = waproto::codec::sync_action_data_to_vec(index_json.as_bytes(), &value, 3);
        let iv = vec![0u8; 16];
        let mut ciphertext = Vec::new();
        aes_256_cbc_encrypt_into(
            &plaintext,
            keys.value_encryption.as_bytes(),
            &iv,
            &mut ciphertext,
        )
        .unwrap();
        let mut value_with_iv = iv;
        value_with_iv.extend_from_slice(&ciphertext);
        let value_mac = generate_content_mac(op, &value_with_iv, key_id, keys.value_mac.as_bytes());
        let mut value_blob = value_with_iv;
        value_blob.extend_from_slice(&value_mac);

        let mut mutation = wa::SyncdMutation::default();
        mutation.operation = Some(op.into());
        mutation.record = waproto::protobuf::MessageField::some({
            let mut rec = wa::SyncdRecord::default();
            rec.index = waproto::protobuf::MessageField::some({
                let mut idx = wa::SyncdIndex::default();
                idx.blob = Some(index_mac.to_vec());
                idx
            });
            rec.value = waproto::protobuf::MessageField::some({
                let mut val = wa::SyncdValue::default();
                val.blob = Some(value_blob);
                val
            });
            rec.key_id = waproto::protobuf::MessageField::some({
                let mut kid = wa::KeyId::default();
                kid.id = Some(key_id.to_vec());
                kid
            });
            rec
        });
        mutation
    }

    fn build_patch(
        mutations: Vec<wa::SyncdMutation>,
        version: u64,
        state: &mut wacore::appstate::hash::HashState,
        prev_macs: &mut std::collections::HashMap<Vec<u8>, Vec<u8>>,
        keys: &wacore::appstate::keys::ExpandedAppStateKeys,
        key_id: &[u8],
    ) -> wa::SyncdPatch {
        use wacore::appstate::hash::generate_patch_mac;
        let (_, res) = state.update_hash(&mutations, |idx, _| Ok(prev_macs.get(idx).cloned()));
        res.unwrap();
        state.version = version;
        for m in &mutations {
            let rec = m.record.as_option().unwrap();
            let idx = rec
                .index
                .as_option()
                .unwrap()
                .blob
                .as_ref()
                .unwrap()
                .clone();
            let val = rec.value.as_option().unwrap().blob.as_ref().unwrap();
            let vmac = val[val.len() - 32..].to_vec();
            prev_macs.insert(idx, vmac);
        }
        let snap_mac = state.generate_snapshot_mac("regular", keys.snapshot_mac.as_bytes());
        let mut patch = wa::SyncdPatch::default();
        patch.version = waproto::protobuf::MessageField::some({
            let mut v = wa::SyncdVersion::default();
            v.version = Some(version);
            v
        });
        patch.snapshot_mac = Some(snap_mac);
        patch.key_id = waproto::protobuf::MessageField::some({
            let mut kid = wa::KeyId::default();
            kid.id = Some(key_id.to_vec());
            kid
        });
        patch.mutations = mutations;
        patch.patch_mac = Some(generate_patch_mac(
            &patch,
            "regular",
            keys.patch_mac.as_bytes(),
            version,
        ));
        patch
    }

    #[tokio::test]
    async fn labels_view_removal_then_stale_replay_never_restores_membership() {
        let client = crate::test_utils::create_test_client().await;
        let (key_id, keys) = setup_app_state_keys(&client).await;
        let chat_a = "12025550111@s.whatsapp.net";
        let chat_jid: Jid = chat_a.parse().unwrap();

        let label_work = {
            let mut val = wa::SyncActionValue::default();
            val.label_edit_action = waproto::protobuf::MessageField::some({
                let mut act = wa::sync_action_value::LabelEditAction::default();
                act.name = Some("Work".into());
                act.color = Some(3);
                act.order_index = Some(2);
                act.r#type = Some(wa::sync_action_value::label_edit_action::ListType::CUSTOM);
                act
            });
            val.timestamp = Some(1_000);
            encrypt_label_mutation(
                wa::syncd_mutation::SyncdOperation::SET,
                r#"["label_edit","5"]"#,
                val,
                &keys,
                key_id.as_slice(),
            )
        };
        let label_unread = {
            let mut val = wa::SyncActionValue::default();
            val.label_edit_action = waproto::protobuf::MessageField::some({
                let mut act = wa::sync_action_value::LabelEditAction::default();
                act.name = Some("Unread".into());
                act.predefined_id = Some(1);
                act.r#type = Some(wa::sync_action_value::label_edit_action::ListType::UNREAD);
                act
            });
            encrypt_label_mutation(
                wa::syncd_mutation::SyncdOperation::SET,
                r#"["label_edit","1"]"#,
                val,
                &keys,
                key_id.as_slice(),
            )
        };
        let add_chat = {
            let mut val = wa::SyncActionValue::default();
            val.label_association_action = waproto::protobuf::MessageField::some({
                let mut act = wa::sync_action_value::LabelAssociationAction::default();
                act.labeled = Some(true);
                act
            });
            val.timestamp = Some(1_001);
            encrypt_label_mutation(
                wa::syncd_mutation::SyncdOperation::SET,
                r#"["label_jid","5","12025550111@s.whatsapp.net"]"#,
                val,
                &keys,
                key_id.as_slice(),
            )
        };
        let add_unread_assoc = {
            let mut val = wa::SyncActionValue::default();
            val.label_association_action = waproto::protobuf::MessageField::some({
                let mut act = wa::sync_action_value::LabelAssociationAction::default();
                act.labeled = Some(true);
                act
            });
            encrypt_label_mutation(
                wa::syncd_mutation::SyncdOperation::SET,
                r#"["label_jid","1","12025550111@s.whatsapp.net"]"#,
                val,
                &keys,
                key_id.as_slice(),
            )
        };

        let mut sim_state = wacore::appstate::hash::HashState::default();
        let snap_mutations = vec![
            label_work.clone(),
            label_unread.clone(),
            add_chat.clone(),
            add_unread_assoc,
        ];
        let mut snap_macs = std::collections::HashMap::new();
        let (_, res) = sim_state.update_hash(&snap_mutations, |_, _| Ok(None));
        res.unwrap();
        sim_state.version = 1;
        for m in &snap_mutations {
            let rec = m.record.as_option().unwrap();
            let idx = rec
                .index
                .as_option()
                .unwrap()
                .blob
                .as_ref()
                .unwrap()
                .clone();
            let val = rec.value.as_option().unwrap().blob.as_ref().unwrap();
            snap_macs.insert(idx, val[val.len() - 32..].to_vec());
        }
        let snapshot_v1 = {
            let mut proto = wa::SyncdSnapshot::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut v = wa::SyncdVersion::default();
                v.version = Some(1);
                v
            });
            proto.records = snap_mutations
                .iter()
                .map(|m| m.record.as_option().unwrap().clone())
                .collect();
            proto.mac =
                Some(sim_state.generate_snapshot_mac("regular", keys.snapshot_mac.as_bytes()));
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut kid = wa::KeyId::default();
                kid.id = Some(key_id.as_slice().to_vec());
                kid
            });
            proto
        };

        let proc = client.get_app_state_processor();
        proc.process_patch_list(
            wacore::appstate::patch_decode::PatchList {
                name: wacore::appstate::patch_decode::WAPatchName::Regular,
                has_more_patches: false,
                patches: Vec::new(),
                snapshot: Some(snapshot_v1.clone().into()),
                snapshot_ref: None,
                error: None,
            },
            wacore::appstate::MacValidation::Enabled,
        )
        .await
        .unwrap();

        let v1_view = client.labels().view().await.unwrap();
        assert_eq!(
            v1_view.sync_state,
            crate::ChatLabelsSyncState::Synced { version: 1 }
        );
        assert_eq!(v1_view.labels.len(), 1);
        assert_eq!(v1_view.labels[0].id, "5");
        assert_eq!(v1_view.labels[0].order_index, Some(2));
        assert_eq!(v1_view.memberships.len(), 1);
        assert_eq!(v1_view.labels_for_chat(&chat_jid).len(), 1);

        // Apply v2 patch: rename without order_index AND remove chat membership.
        let rename_without_order = {
            let mut val = wa::SyncActionValue::default();
            val.label_edit_action = waproto::protobuf::MessageField::some({
                let mut act = wa::sync_action_value::LabelEditAction::default();
                act.name = Some("Work Renamed".into());
                act.r#type = Some(wa::sync_action_value::label_edit_action::ListType::CUSTOM);
                act
            });
            encrypt_label_mutation(
                wa::syncd_mutation::SyncdOperation::SET,
                r#"["label_edit","5"]"#,
                val,
                &keys,
                key_id.as_slice(),
            )
        };
        let remove_chat = {
            let mut val = wa::SyncActionValue::default();
            val.label_association_action = waproto::protobuf::MessageField::some({
                let mut act = wa::sync_action_value::LabelAssociationAction::default();
                act.labeled = Some(false);
                act
            });
            encrypt_label_mutation(
                wa::syncd_mutation::SyncdOperation::SET,
                r#"["label_jid","5","12025550111@s.whatsapp.net"]"#,
                val,
                &keys,
                key_id.as_slice(),
            )
        };
        let patch_v2 = build_patch(
            vec![rename_without_order, remove_chat],
            2,
            &mut sim_state,
            &mut snap_macs,
            &keys,
            key_id.as_slice(),
        );
        proc.process_patch_list(
            wacore::appstate::patch_decode::PatchList {
                name: wacore::appstate::patch_decode::WAPatchName::Regular,
                has_more_patches: false,
                patches: vec![patch_v2],
                snapshot: None,
                snapshot_ref: None,
                error: None,
            },
            wacore::appstate::MacValidation::Enabled,
        )
        .await
        .unwrap();

        // Replay older v1 snapshot carrying the positive membership -> must be ignored as stale!
        proc.process_patch_list(
            wacore::appstate::patch_decode::PatchList {
                name: wacore::appstate::patch_decode::WAPatchName::Regular,
                has_more_patches: false,
                patches: Vec::new(),
                snapshot: Some(snapshot_v1.into()),
                snapshot_ref: None,
                error: None,
            },
            wacore::appstate::MacValidation::Enabled,
        )
        .await
        .unwrap();

        let v2_view = client.labels().view().await.unwrap();
        assert_eq!(
            v2_view.sync_state,
            crate::ChatLabelsSyncState::Synced { version: 2 }
        );
        assert_eq!(v2_view.labels[0].name, "Work Renamed");
        assert_eq!(v2_view.labels[0].order_index, Some(2));
        assert!(v2_view.memberships.is_empty());
        assert!(v2_view.labels_for_chat(&chat_jid).is_empty());
    }

    #[tokio::test]
    async fn labels_rebuild_distinguishes_empty_vs_unserved_vs_partial_for_paired_device() {
        use futures::FutureExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use wacore_binary::builder::NodeBuilder;

        type RebuildReplyFn = Arc<dyn Fn(usize, &str) -> wacore_binary::node::Node + Send + Sync>;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.set_logged_in_for_test(true, Ordering::Relaxed);
        client.authenticated_generation.store(
            client.connection_generation.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );
        let (key_id, keys) = setup_app_state_keys(&client).await;

        // Seed an already-paired store at v3 with a label that will be wiped by rebuild.
        client
            .persistence_manager
            .backend()
            .set_version_with_labels(
                "regular",
                wacore::appstate::hash::HashState {
                    version: 3,
                    hash: wacore::appstate::hash::AppStateLtHash::from_bytes([1; 128]),
                    bootstrap: wacore::appstate::hash::CollectionBootstrap::Complete,
                    ..Default::default()
                },
                Some(wacore::types::labels::LabelCommit {
                    replace: true,
                    ops: &[wacore::types::labels::LabelMutationOp::UpsertLabel(
                        ChatLabel::new("99", "Stale"),
                    )],
                }),
            )
            .await
            .unwrap();
        assert_eq!(
            client.labels().view().await.unwrap().sync_state,
            crate::ChatLabelsSyncState::Synced { version: 3 }
        );

        let drive_rebuild = |client: &Arc<Client>,
                             transport: &Arc<crate::transport::mock::CapturingMockTransport>,
                             reply: RebuildReplyFn| {
            let client = Arc::clone(client);
            let transport = Arc::clone(transport);
            async move {
                let mut rebuild = tokio::spawn({
                    let client = Arc::clone(&client);
                    async move { client.labels().rebuild().await }
                });
                let base = transport.sent().len();
                let server = async {
                    let mut offset = 0usize;
                    loop {
                        let node =
                            crate::test_utils::decode_sent_iq(&transport, base + offset).await;
                        let id = node
                            .get()
                            .attrs()
                            .optional_string("id")
                            .expect("IQ id")
                            .into_owned();
                        let resp = reply(offset, &id);
                        crate::test_utils::answer_iq(&client, &id, &resp).await;
                        offset += 1;
                    }
                };
                futures::pin_mut!(server);
                futures::select! {
                    res = (&mut rebuild).fuse() => res.unwrap().unwrap(),
                    () = server.as_mut().fuse() => unreachable!(),
                }
            }
        };

        // 1. Server returns non-zero version without snapshot -> must stay Uninitialized.
        let unserved_res = drive_rebuild(
            &client,
            &transport,
            Arc::new(|_, id| {
                NodeBuilder::new("iq")
                    .attr("id", id)
                    .attr("type", "result")
                    .children([NodeBuilder::new("sync")
                        .children([NodeBuilder::new("collection")
                            .attr("name", "regular")
                            .attr("version", "12")
                            .attr("has_more_patches", "false")
                            .build()])
                        .build()])
                    .build()
            }),
        )
        .await;
        assert!(!unserved_res.is_complete());
        assert!(!unserved_res.report.all_synced());
        let unserved = unserved_res.view;
        assert_eq!(
            unserved.sync_state,
            crate::ChatLabelsSyncState::Uninitialized
        );
        assert!(!unserved.is_synced());
        assert!(!unserved.is_complete_empty());

        // 2. Page 1 sends genesis patch v1 with has_more_patches=true; page 2 returns 409 Conflict.
        // Multi-page rebuild is unfinished -> must stay Partial { version: 1 }, never Synced.
        let label_v1 = {
            let mut val = wa::SyncActionValue::default();
            val.label_edit_action = waproto::protobuf::MessageField::some({
                let mut act = wa::sync_action_value::LabelEditAction::default();
                act.name = Some("VIP".into());
                act.r#type = Some(wa::sync_action_value::label_edit_action::ListType::CUSTOM);
                act
            });
            encrypt_label_mutation(
                wa::syncd_mutation::SyncdOperation::SET,
                r#"["label_edit","5"]"#,
                val,
                &keys,
                key_id.as_slice(),
            )
        };
        let mut sim_state = wacore::appstate::hash::HashState::default();
        let mut macs = std::collections::HashMap::new();
        let patch1 = build_patch(
            vec![label_v1],
            1,
            &mut sim_state,
            &mut macs,
            &keys,
            key_id.as_slice(),
        );
        let patch1_bytes = waproto::codec::syncd_patch_to_vec(&patch1);
        let page_counter = Arc::new(AtomicUsize::new(0));
        let partial_res = drive_rebuild(
            &client,
            &transport,
            Arc::new({
                let patch1_bytes = patch1_bytes.clone();
                let page_counter = Arc::clone(&page_counter);
                move |idx, id| {
                    page_counter.fetch_add(1, Ordering::Relaxed);
                    if idx == 0 {
                        NodeBuilder::new("iq")
                            .attr("id", id)
                            .attr("type", "result")
                            .children([NodeBuilder::new("sync")
                                .children([NodeBuilder::new("collection")
                                    .attr("name", "regular")
                                    .attr("version", "2")
                                    .attr("has_more_patches", "true")
                                    .children([NodeBuilder::new("patches")
                                        .children([NodeBuilder::new("patch")
                                            .bytes(patch1_bytes.clone())
                                            .build()])
                                        .build()])
                                    .build()])
                                .build()])
                            .build()
                    } else {
                        NodeBuilder::new("iq")
                            .attr("id", id)
                            .attr("type", "result")
                            .children([NodeBuilder::new("sync")
                                .children([NodeBuilder::new("collection")
                                    .attr("name", "regular")
                                    .attr("type", "error")
                                    .attr("has_more_patches", "false")
                                    .children([NodeBuilder::new("error")
                                        .attr("code", "409")
                                        .attr("text", "conflict")
                                        .build()])
                                    .build()])
                                .build()])
                            .build()
                    }
                }
            }),
        )
        .await;
        assert_eq!(page_counter.load(Ordering::Relaxed), 2);
        assert!(!partial_res.is_complete());
        assert!(!partial_res.report.all_synced());
        let partial = partial_res.view;
        assert_eq!(
            partial.sync_state,
            crate::ChatLabelsSyncState::Partial { version: 1 }
        );
        assert!(!partial.is_synced());
        assert!(!partial.is_complete_empty());

        // 3. Resuming from Partial with another terminal 409 Conflict must remain retryable,
        // never reporting Synced over an incomplete Partial baseline.
        let resumed_report = {
            let mut fut = tokio::spawn({
                let client = Arc::clone(&client);
                async move {
                    client
                        .resync_app_state(
                            [wacore::appstate::patch_decode::WAPatchName::Regular],
                            crate::features::AppStateResyncMode::Incremental,
                        )
                        .await
                }
            });
            let base = transport.sent().len();
            let server = async {
                let node = crate::test_utils::decode_sent_iq(&transport, base).await;
                let id = node
                    .get()
                    .attrs()
                    .optional_string("id")
                    .expect("IQ id")
                    .into_owned();
                let resp = NodeBuilder::new("iq")
                    .attr("id", &id)
                    .attr("type", "result")
                    .children([NodeBuilder::new("sync")
                        .children([NodeBuilder::new("collection")
                            .attr("name", "regular")
                            .attr("type", "error")
                            .attr("has_more_patches", "false")
                            .children([NodeBuilder::new("error")
                                .attr("code", "409")
                                .attr("text", "conflict")
                                .build()])
                            .build()])
                        .build()])
                    .build();
                crate::test_utils::answer_iq(&client, &id, &resp).await;
                futures::future::pending::<()>().await;
            };
            futures::pin_mut!(server);
            futures::select! {
                res = (&mut fut).fuse() => res.unwrap().unwrap(),
                () = server.as_mut().fuse() => unreachable!(),
            }
        };
        assert!(!resumed_report.all_synced());
        assert_eq!(
            resumed_report.retryable,
            vec![wacore::appstate::patch_decode::WAPatchName::Regular]
        );

        // 4. Genuine empty server response (version="0" / omitted, no snapshot/patches) -> Synced empty.
        let empty_res = drive_rebuild(
            &client,
            &transport,
            Arc::new(|_, id| crate::client::batch_result(id, &[("regular", None)])),
        )
        .await;
        assert!(empty_res.is_complete());
        let empty = empty_res.view;
        assert_eq!(
            empty.sync_state,
            crate::ChatLabelsSyncState::Synced { version: 0 }
        );
        assert!(empty.is_synced());
        assert!(empty.is_complete_empty());
    }

    #[tokio::test]
    async fn client_labels_view_all_recovers_predefined_and_favorites_while_view_stays_custom_only()
    {
        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);

        let key_id = crate::AppStateKeyId::from_vec(b"key-1".to_vec());
        let master = [7u8; 32];
        let keys = wacore::appstate::keys::expand_app_state_keys(&master);
        client
            .persistence_manager
            .backend()
            .set_sync_key(
                &key_id,
                wacore::store::traits::AppStateSyncKey {
                    key_data: crate::AppStateKeyData::from_vec(master.to_vec()),
                    fingerprint: crate::AppStateKeyFingerprint::from_vec(vec![]),
                    timestamp: 0,
                },
            )
            .await
            .unwrap();

        let make_label =
            |id: &str,
             name: &str,
             predefined_id: Option<i32>,
             list_type: Option<wa::sync_action_value::label_edit_action::ListType>| {
                let mut val = wa::SyncActionValue::default();
                val.label_edit_action = waproto::protobuf::MessageField::some({
                    let mut act = wa::sync_action_value::LabelEditAction::default();
                    act.name = Some(name.into());
                    act.predefined_id = predefined_id;
                    act.r#type = list_type;
                    act
                });
                encrypt_label_mutation(
                    wa::syncd_mutation::SyncdOperation::SET,
                    &format!(r#"["label_edit","{id}"]"#),
                    val,
                    &keys,
                    key_id.as_slice(),
                )
            };
        let make_assoc = |label_id: &str, chat: &str, labeled: bool| {
            let mut val = wa::SyncActionValue::default();
            val.label_association_action = waproto::protobuf::MessageField::some({
                let mut act = wa::sync_action_value::LabelAssociationAction::default();
                act.labeled = Some(labeled);
                act
            });
            encrypt_label_mutation(
                wa::syncd_mutation::SyncdOperation::SET,
                &format!(r#"["label_jid","{label_id}","{chat}"]"#),
                val,
                &keys,
                key_id.as_slice(),
            )
        };

        let chat_a = "12025550111@s.whatsapp.net";
        let chat_b = "12025550112@s.whatsapp.net";
        let chat_a_jid: Jid = chat_a.parse().unwrap();
        let chat_b_jid: Jid = chat_b.parse().unwrap();

        let snap_mutations = vec![
            make_label(
                "5",
                "Work",
                None,
                Some(wa::sync_action_value::label_edit_action::ListType::CUSTOM),
            ),
            make_label(
                "1",
                "New Customer",
                Some(1),
                Some(wa::sync_action_value::label_edit_action::ListType::PREDEFINED),
            ),
            make_label(
                "3",
                "Favorites",
                None,
                Some(wa::sync_action_value::label_edit_action::ListType::FAVORITES),
            ),
            make_assoc("5", chat_a, true),
            make_assoc("1", chat_a, true),
            make_assoc("3", chat_b, true),
        ];

        let mut sim_state = wacore::appstate::hash::HashState::default();
        let (_, res) = sim_state.update_hash(&snap_mutations, |_, _| Ok(None));
        res.unwrap();
        sim_state.version = 1;
        let snapshot_v1 = {
            let mut proto = wa::SyncdSnapshot::default();
            proto.version = waproto::protobuf::MessageField::some({
                let mut v = wa::SyncdVersion::default();
                v.version = Some(1);
                v
            });
            proto.records = snap_mutations
                .iter()
                .map(|m| m.record.as_option().unwrap().clone())
                .collect();
            proto.mac =
                Some(sim_state.generate_snapshot_mac("regular", keys.snapshot_mac.as_bytes()));
            proto.key_id = waproto::protobuf::MessageField::some({
                let mut kid = wa::KeyId::default();
                kid.id = Some(key_id.as_slice().to_vec());
                kid
            });
            proto
        };

        client
            .get_app_state_processor()
            .process_patch_list(
                wacore::appstate::patch_decode::PatchList {
                    name: wacore::appstate::patch_decode::WAPatchName::Regular,
                    has_more_patches: false,
                    patches: Vec::new(),
                    snapshot: Some(snapshot_v1.into()),
                    snapshot_ref: None,
                    error: None,
                },
                wacore::appstate::MacValidation::Enabled,
            )
            .await
            .unwrap();

        let custom_view = client.labels().view().await.unwrap();
        assert_eq!(custom_view.verified_version(), Some(1));
        assert_eq!(
            custom_view
                .labels
                .iter()
                .map(|l| l.id.as_str())
                .collect::<Vec<_>>(),
            vec!["5"]
        );
        assert_eq!(custom_view.memberships.len(), 1);

        let all_view = client.labels().view_all().await.unwrap();
        let guarded_all_view = client.labels().guard().unwrap().view_all().await.unwrap();
        assert_eq!(all_view, guarded_all_view);
        assert_eq!(all_view.verified_version(), Some(1));
        assert_eq!(
            all_view
                .labels
                .iter()
                .map(|l| l.id.as_str())
                .collect::<Vec<_>>(),
            vec!["1", "3", "5"]
        );
        assert_eq!(
            all_view.chats_for_label("1").collect::<Vec<_>>(),
            vec![&chat_a_jid]
        );
        assert_eq!(
            all_view.chats_for_label("3").collect::<Vec<_>>(),
            vec![&chat_b_jid]
        );
        assert_eq!(
            all_view
                .labels_for_chat(&chat_a_jid)
                .into_iter()
                .map(|l| l.id.as_str())
                .collect::<Vec<_>>(),
            vec!["1", "5"]
        );
    }
}
