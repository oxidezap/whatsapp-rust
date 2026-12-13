//! WhatsApp Business chat assignment requires an SMB account with
//! `smb_md_agent_chat_assignment_enabled`. Reads reflect synced regular state.
//! Older sessions may need a full regular sync. Opened status is independent.

use crate::appstate_sync::Mutation;
use crate::client::{AppStateDispatchOutcome, Client};
use crate::features::chat_actions::AppStateError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use wa::syncd_mutation::SyncdOperation;
use wacore::appstate::schemas;
use wacore::store::error::{Result as StoreResult, StoreError};
pub use wacore::types::events::BusinessAgent;
use wacore::types::events::{ChatAssignmentUpdate, DeviceAgentUpdate, Event};
use wacore_binary::Jid;
use waproto::whatsapp as wa;

#[derive(Clone, Serialize, Deserialize)]
struct Agent {
    name: String,
    device_id: Option<i32>,
    deleted: bool,
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub(crate) struct Directory {
    agents: BTreeMap<String, Agent>,
    // Keep entries even when the referenced agent has not synced yet.
    chats: BTreeMap<String, String>,
    #[serde(default)]
    order: BTreeMap<String, u64>,
    #[serde(default)]
    sequence: u64,
    // An unfinished snapshot spans pages. Never serialize the previous view.
    #[serde(skip)]
    previous: Option<Box<Directory>>,
}

impl Directory {
    fn current<'a>(&'a self, jid: &str, alternate: Option<&str>) -> Option<&'a str> {
        let latest = [Some(jid), alternate]
            .into_iter()
            .flatten()
            .filter(|key| self.chats.contains_key(*key))
            .max_by_key(|key| self.order.get(*key).copied().unwrap_or_default())?;
        self.chats
            .get(latest)
            .map(String::as_str)
            .filter(|id| !id.is_empty())
    }

    fn forget(&mut self, key: &str) {
        self.chats.remove(key);
        self.order.remove(key);
    }
}

enum Change {
    Agent(String, Option<Agent>),
    Chat(Jid, Option<String>),
}

fn parse(m: &Mutation) -> Option<Change> {
    let [kind, key] = m.index.as_slice() else {
        return None;
    };
    if key.is_empty() {
        return None;
    }
    if kind == schemas::AGENT.name {
        if m.operation == SyncdOperation::Remove {
            return Some(Change::Agent(key.clone(), None));
        }
        let a = m.action_value.as_ref()?.agent_action.as_option()?;
        return Some(Change::Agent(
            key.clone(),
            Some(Agent {
                name: a.name.clone().unwrap_or_default(),
                device_id: a.device_id,
                deleted: a.is_deleted.unwrap_or_default(),
            }),
        ));
    }
    if kind != schemas::CHAT_ASSIGNMENT.name
        || m.operation != SyncdOperation::Set
        || !key.contains('@')
    {
        return None;
    }
    let chat = key.parse::<Jid>().ok()?.to_non_ad();
    if chat.user.is_empty() {
        return None;
    }
    let a = m.action_value.as_ref()?.chat_assignment.as_option()?;
    Some(Change::Chat(
        chat,
        a.device_agent_id.clone().filter(|s| !s.is_empty()),
    ))
}

/// Linked agents and chat ownership on a WhatsApp Business account with
/// `smb_md_agent_chat_assignment_enabled`. Only the sync format is verified.
///
/// Reads use the synced regular collection. An existing session may need a
/// one-time full sync for historical records. Writes use the standard patch
/// send and resync path. The separate opened-status action is unsupported.
pub struct ChatAssignments<'a>(&'a Client);

impl Client {
    pub fn chat_assignments(&self) -> ChatAssignments<'_> {
        ChatAssignments(self)
    }
}

impl ChatAssignments<'_> {
    fn directory(&self) -> &async_lock::Mutex<Option<Directory>> {
        self.0
            .persistence_manager
            .business_directory
            .get_or_init(|| Box::new(async_lock::Mutex::new(None)))
    }

    fn describe(&self, id: &str, a: &Agent) -> BusinessAgent {
        let me = self.0.persistence_manager.get_device_snapshot();
        let name = if a.device_id == Some(0) && !me.push_name.is_empty() {
            &me.push_name
        } else {
            &a.name
        };
        BusinessAgent::builder()
            .id(id.to_owned())
            .name(name.clone())
            .maybe_device_id(a.device_id)
            .deleted(a.deleted)
            .is_me(
                me.pn
                    .as_ref()
                    .or(me.lid.as_ref())
                    .is_some_and(|jid| Some(i32::from(jid.device)) == a.device_id),
            )
            .build()
    }

    async fn load(&self) -> StoreResult<Directory> {
        self.0
            .persistence_manager
            .backend()
            .read_business_directory()
            .await?
            .map(|b| serde_json::from_slice(&b).map_err(|e| StoreError::Serialization(Box::new(e))))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    async fn read<T>(&self, f: impl FnOnce(&Directory) -> T) -> StoreResult<T> {
        let mut slot = self.directory().lock().await;
        if slot.is_none() {
            *slot = Some(self.load().await?);
        }
        Ok(f(slot.get_or_insert_with(Directory::default)))
    }

    /// Includes soft-deleted agents until a hard removal arrives.
    pub async fn agents(&self) -> StoreResult<Vec<BusinessAgent>> {
        self.read(|d| {
            d.agents
                .iter()
                .map(|(id, a)| self.describe(id, a))
                .collect()
        })
        .await
    }

    /// Returns None for unassigned chats and while the agent record is pending.
    pub async fn assigned_agent(&self, jid: &Jid) -> StoreResult<Option<BusinessAgent>> {
        let chat = jid.to_non_ad();
        let alt = self.alternate(&chat).await;
        self.read(|d| {
            let id = d.current(&chat.to_string(), alt.as_deref())?;
            Some(self.describe(id, d.agents.get(id)?))
        })
        .await
    }

    async fn alternate(&self, chat: &Jid) -> Option<String> {
        self.0
            .swap_pn_lid_namespace(chat)
            .await
            .map(|jid| jid.to_non_ad().to_string())
    }

    async fn is_current(&self, d: &Directory, key: &str, chat: &Jid) -> bool {
        let Some(alt) = self.alternate(chat).await else {
            return true;
        };
        !d.chats.contains_key(&alt) || d.order.get(key) > d.order.get(&alt)
    }

    /// Returns the known agent's chat JIDs in lexical order.
    pub async fn assigned_chats(&self, id: &str) -> StoreResult<Vec<Jid>> {
        let mut slot = self.directory().lock().await;
        if slot.is_none() {
            *slot = Some(self.load().await?);
        }
        let d = slot.get_or_insert_with(Directory::default);
        let mut out = Vec::new();
        if d.agents.contains_key(id) {
            for (key, owner) in &d.chats {
                if owner == id
                    && let Ok(chat) = key.parse()
                    && self.is_current(d, key, &chat).await
                {
                    out.push(chat);
                }
            }
        }
        Ok(out)
    }

    /// Assign or transfer a chat. Supply its LID when available, as for labels.
    pub async fn assign_chat(&self, jid: &Jid, agent_id: &str) -> Result<(), AppStateError> {
        if agent_id.trim().is_empty() {
            return Err(AppStateError::InvalidRequest("empty agent ID".into()));
        }
        self.send(jid, agent_id).await
    }

    pub async fn unassign_chat(&self, jid: &Jid) -> Result<(), AppStateError> {
        self.send(jid, "").await
    }

    async fn send(&self, jid: &Jid, agent_id: &str) -> Result<(), AppStateError> {
        let mut action = wa::sync_action_value::ChatAssignmentAction::default();
        action.device_agent_id = Some(agent_id.to_owned());
        let mut value = wa::SyncActionValue::default();
        value.chat_assignment = waproto::protobuf::MessageField::some(action);
        value.timestamp = Some(self.0.runtime.wall_time_millis());
        self.0
            .send_app_state_action(
                &schemas::CHAT_ASSIGNMENT,
                &[&jid.to_non_ad().to_string()],
                &value,
            )
            .await
    }

    // The store can be several patches ahead of event delivery on a paged sync.
    // Fold the same deltas into the live view only as the committed mutations
    // dispatch, preserving transfers and the order of orphan resolution.
    //
    // This only prepares the directory bytes. The caller commits them
    // atomically with the cursor inside the backend commit, so nothing
    // durable is written here and a failed cursor commit leaves the stored
    // directory at the state the stored cursor still describes.
    pub(crate) async fn prepare(
        &self,
        mutations: &[Mutation],
        replace: bool,
    ) -> StoreResult<Option<Vec<u8>>> {
        let mut live = self.directory().lock().await;
        let mut next = if replace {
            Directory::default()
        } else {
            self.load().await?
        };
        if live.is_none() {
            *live = Some(if replace {
                self.load().await?
            } else {
                next.clone()
            });
        }
        for change in mutations.iter().filter_map(parse) {
            self.apply(&mut next, change, None).await;
        }
        let bytes =
            serde_json::to_vec(&next).map_err(|e| StoreError::Serialization(Box::new(e)))?;
        Ok(Some(bytes))
    }

    // Until the cursor commits, reads keep the view it still describes.
    pub(crate) async fn publish_replacement(&self) {
        let mut live = self.directory().lock().await;
        let mut old = live.take().unwrap_or_default();
        let previous = old.previous.take().unwrap_or_else(|| Box::new(old));
        *live = Some(Directory {
            previous: Some(previous),
            ..Default::default()
        });
    }

    // Diff only after all committed pages have dispatched, including a recovery or 409.
    pub(crate) async fn finish_snapshot(&self) {
        let Some(slot) = self.0.persistence_manager.business_directory.get() else {
            return;
        };
        let mut slot = slot.lock().await;
        let Some(d) = slot.as_mut() else { return };
        let Some(previous) = d.previous.take() else {
            return;
        };
        for (key, owner) in &previous.chats {
            if owner.is_empty() {
                continue;
            }
            let Ok(jid) = key.parse::<Jid>() else {
                continue;
            };
            let alt = self.alternate(&jid).await;
            if alt
                .as_ref()
                .is_some_and(|other| previous.order.get(other) > previous.order.get(key))
            {
                continue;
            }
            // An explicit clear was already announced, even if its alias linked later.
            let cleared = [Some(key.as_str()), alt.as_deref()]
                .into_iter()
                .flatten()
                .any(|k| d.chats.get(k).is_some_and(String::is_empty));
            if !cleared && d.current(key, alt.as_deref()).is_none() {
                self.emit_chat(jid, None, true);
            }
        }
        for id in previous.agents.keys() {
            if !d.agents.contains_key(id) {
                self.0.core.event_bus.dispatch(Event::DeviceAgentUpdate(
                    DeviceAgentUpdate::builder()
                        .agent_id(id.clone())
                        .from_full_sync(true)
                        .build(),
                ));
            }
        }
    }

    pub(crate) async fn dispatch(&self, m: &Mutation, full: bool) -> AppStateDispatchOutcome {
        if m.index[0] == schemas::CHAT_ASSIGNMENT.name && m.operation == SyncdOperation::Remove {
            return AppStateDispatchOutcome::Skipped("unsupported assignment removal");
        }
        let Some(change) = parse(m) else {
            return AppStateDispatchOutcome::Malformed("business assignment");
        };
        let mut slot = self.directory().lock().await;
        self.apply(
            slot.get_or_insert_with(Directory::default),
            change,
            Some(full),
        )
        .await
    }

    fn emit_chat(&self, jid: Jid, id: Option<String>, full: bool) {
        self.0.core.event_bus.dispatch(Event::ChatAssignmentUpdate(
            ChatAssignmentUpdate::builder()
                .chat_jid(jid)
                .maybe_agent_id(id)
                .from_full_sync(full)
                .build(),
        ));
    }

    async fn apply(
        &self,
        d: &mut Directory,
        change: Change,
        emit: Option<bool>,
    ) -> AppStateDispatchOutcome {
        match change {
            Change::Agent(id, agent) => {
                let new = agent.is_some() && !d.agents.contains_key(&id);
                if let Some(a) = agent {
                    d.agents.insert(id.clone(), a);
                } else {
                    d.agents.remove(&id);
                    if let Some(old) = d.previous.as_mut() {
                        old.agents.remove(&id);
                    }
                }
                if let Some(full) = emit {
                    self.0.core.event_bus.dispatch(Event::DeviceAgentUpdate(
                        DeviceAgentUpdate::builder()
                            .agent_id(id.clone())
                            .maybe_agent(d.agents.get(&id).map(|a| self.describe(&id, a)))
                            .from_full_sync(full)
                            .build(),
                    ));
                    if new {
                        for (jid, owner) in &d.chats {
                            if owner == &id
                                && let Ok(chat) = jid.parse()
                                && self.is_current(d, jid, &chat).await
                            {
                                self.emit_chat(chat, Some(id.clone()), full);
                            }
                        }
                    }
                }
                AppStateDispatchOutcome::Event("DeviceAgentUpdate")
            }
            Change::Chat(chat, id) => {
                let key = chat.to_string();
                let alt = self.alternate(&chat).await;
                if let Some(other) = &alt {
                    d.forget(other);
                }
                if id.is_none()
                    && let Some(old) = d.previous.as_mut()
                {
                    old.forget(&key);
                    if let Some(other) = &alt {
                        old.forget(other);
                    }
                }
                if id.is_some()
                    || (alt.is_none()
                        && (chat.server.is_lid_family() || chat.server.is_pn_family()))
                {
                    d.sequence += 1;
                    d.order.insert(key.clone(), d.sequence);
                    d.chats.insert(key, id.clone().unwrap_or_default());
                } else {
                    d.forget(&key);
                }
                if id
                    .as_ref()
                    .is_some_and(|owner| !d.agents.contains_key(owner))
                {
                    return AppStateDispatchOutcome::Skipped("pending agent");
                }
                if let Some(full) = emit {
                    self.emit_chat(chat, id, full);
                }
                AppStateDispatchOutcome::Event("ChatAssignmentUpdate")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::chat_actions::capture_app_state_mutation;
    use std::sync::{Arc, Mutex};
    use wacore::store::commands::DeviceCommand;
    use wacore::types::events::{EventHandler, EventInterest};
    use wacore::types::{LearningSource, LidPnEntry};

    #[derive(Default)]
    struct Recorder(Mutex<Vec<Arc<Event>>>);
    impl EventHandler for Recorder {
        fn handle_event(&self, event: Arc<Event>) {
            self.0.lock().unwrap().push(event);
        }
        fn interest(&self) -> EventInterest {
            EventInterest::ALL
        }
    }

    fn agent(id: &str, device: Option<i32>, deleted: bool) -> Mutation {
        let mut v = wa::SyncActionValue::default();
        let a = v.agent_action.get_or_insert_default();
        a.name = Some(id.to_owned());
        a.device_id = device;
        a.is_deleted = Some(deleted);
        Mutation {
            index: vec!["deviceAgent".into(), id.into()],
            operation: SyncdOperation::Set,
            action_value: Some(v),
        }
    }
    fn chat(jid: &str, id: Option<&str>) -> Mutation {
        let mut v = wa::SyncActionValue::default();
        v.chat_assignment.get_or_insert_default().device_agent_id = id.map(str::to_owned);
        Mutation {
            index: vec!["agentChatAssignment".into(), jid.into()],
            operation: SyncdOperation::Set,
            action_value: Some(v),
        }
    }

    async fn sync(client: &Client, mut batch: Vec<Mutation>, replace: bool) {
        // Simulate the processor commit that follows the directory save: the
        // cursor advances to the state the saved directory was prepared for.
        let backend = client.persistence_manager.backend();
        let version = backend
            .get_version("regular")
            .await
            .unwrap()
            .map_or(1, |s| s.version + 1);
        let mut hash = [0u8; 128];
        hash[0] = version as u8;
        let state = wacore::appstate::hash::HashState {
            version,
            hash,
            bootstrapped: true,
            ..Default::default()
        };
        let directory = client
            .chat_assignments()
            .prepare(&batch, replace)
            .await
            .unwrap();
        backend
            .commit_app_state_with_directory(
                "regular",
                state,
                wacore::store::traits::AppStateCommit::Version,
                None,
                directory,
            )
            .await
            .unwrap();
        if replace {
            client.chat_assignments().publish_replacement().await;
        }
        let total = batch.len();
        for (n, m) in batch.iter_mut().enumerate() {
            client
                .dispatch_app_state_mutation(
                    m,
                    replace,
                    (schemas::WAPatchName::Regular, 1, n + 1, total),
                )
                .await;
        }
    }

    #[tokio::test]
    async fn business_agent_lifecycle_and_orphans() {
        let client = crate::test_utils::create_test_client().await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(
                "self:2@s.whatsapp.net".parse().unwrap(),
            )))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetPushName("Shop".into()))
            .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        let api = client.chat_assignments();
        let pn = "peer@s.whatsapp.net";
        let lid = "alias@lid";
        let peer = pn.parse::<Jid>().unwrap();
        let alias = lid.parse::<Jid>().unwrap();
        sync(&client, vec![chat(lid, Some("a"))], true).await;
        assert!(api.assigned_agent(&peer).await.unwrap().is_none());
        assert!(recorder.0.lock().unwrap().is_empty());
        sync(
            &client,
            vec![agent("a", Some(2), false), agent("b", Some(0), false)],
            false,
        )
        .await;
        assert!(api.assigned_agent(&peer).await.unwrap().unwrap().is_me);
        assert!(
            matches!(&*recorder.0.lock().unwrap()[1],Event::ChatAssignmentUpdate(e) if e.agent_id.as_deref()==Some("a"))
        );
        let mut ignored = chat(pn, None);
        ignored.operation = SyncdOperation::Remove;
        let mut malformed = chat(lid, None);
        malformed.action_value = Some(Default::default());
        let mut bad_agent = agent("b", None, false);
        bad_agent.action_value = None;
        sync(
            &client,
            vec![
                chat(pn, Some("b")),
                ignored,
                malformed,
                bad_agent,
                chat("invalid", Some("a")),
            ],
            false,
        )
        .await;
        assert_eq!(
            api.assigned_agent(&alias).await.unwrap().unwrap().name,
            "Shop"
        );
        assert!(api.assigned_chats("a").await.unwrap().is_empty());
        assert_eq!(
            api.assigned_chats("b").await.unwrap(),
            std::slice::from_ref(&peer)
        );
        for id in [None, Some("")] {
            sync(&client, vec![chat(pn, Some("a")), chat(lid, id)], false).await;
            assert!(api.assigned_agent(&peer).await.unwrap().is_none());
            assert!(
                matches!(&**recorder.0.lock().unwrap().last().unwrap(), Event::ChatAssignmentUpdate(e) if e.agent_id.is_none())
            );
        }
        sync(&client, vec![agent("a", None, true)], false).await;
        let agents = api.agents().await.unwrap();
        assert!(agents[0].deleted);
        assert_eq!(agents[0].device_id, None);
        let mut remove = agent("a", None, false);
        remove.operation = SyncdOperation::Remove;
        remove.action_value = None;
        sync(&client, vec![remove], false).await;
        assert!(
            matches!(&**recorder.0.lock().unwrap().last().unwrap(),Event::DeviceAgentUpdate(e) if e.agent.is_none())
        );
        assert_eq!(api.agents().await.unwrap().len(), 1);
        assert_eq!(api.load().await.unwrap().agents.len(), 1);
        sync(&client, vec![], true).await;
        assert!(api.agents().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn assignment_wire_uses_regular_set_and_present_empty_id() {
        assert_eq!(schemas::CHAT_ASSIGNMENT.version, 7);
        assert_eq!(schemas::CHAT_ASSIGNMENT.collection.as_str(), "regular");
        for id in ["a", ""] {
            let m = capture_app_state_mutation("regular", move |client| async move {
                let chat = "alias@lid".parse().unwrap();
                if id.is_empty() {
                    client.chat_assignments().unassign_chat(&chat).await
                } else {
                    client.chat_assignments().assign_chat(&chat, id).await
                }
            })
            .await;
            assert_eq!(m.operation, SyncdOperation::Set);
            assert_eq!(m.index, ["agentChatAssignment", "alias@lid"]);
            assert_eq!(
                m.action_value
                    .unwrap()
                    .chat_assignment
                    .device_agent_id
                    .as_deref(),
                Some(id)
            );
        }
    }
    async fn late(clear: bool) {
        for (first, second) in [
            ("peer@s.whatsapp.net", "alias@lid"),
            ("alias@lid", "peer@s.whatsapp.net"),
        ] {
            let client = crate::test_utils::create_test_client().await;
            let api = client.chat_assignments();
            let owner = (!clear).then_some("b");
            sync(
                &client,
                vec![
                    agent("a", None, false),
                    agent("b", None, false),
                    chat(first, Some("a")),
                    chat(second, owner),
                ],
                false,
            )
            .await;
            client
                .lid_pn_cache
                .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
                .await;
            for address in [first, second] {
                assert_eq!(
                    api.assigned_agent(&address.parse().unwrap())
                        .await
                        .unwrap()
                        .map(|a| a.id),
                    owner.map(str::to_owned)
                );
            }
            assert!(api.assigned_chats("a").await.unwrap().is_empty());
            assert_eq!(
                api.assigned_chats("b").await.unwrap().len(),
                usize::from(!clear)
            );
        }
    }

    #[tokio::test]
    async fn late_assignment() {
        late(false).await;
    }

    #[tokio::test]
    async fn late_clear() {
        late(true).await;
    }

    #[tokio::test]
    async fn replaced_directory() {
        let client = crate::test_utils::create_test_client().await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        sync(
            &client,
            vec![
                agent("a", None, false),
                chat("peer@s.whatsapp.net", Some("a")),
            ],
            false,
        )
        .await;
        recorder.0.lock().unwrap().clear();
        sync(&client, vec![], true).await;
        client.chat_assignments().finish_snapshot().await;
        client.chat_assignments().finish_snapshot().await;
        let got = recorder.0.lock().unwrap();
        assert_eq!(
            got.iter()
                .filter(|e| matches!(&***e,Event::ChatAssignmentUpdate(c) if c.agent_id.is_none()))
                .count(),
            1
        );
        assert_eq!(
            got.iter()
                .filter(|e| matches!(&***e,Event::DeviceAgentUpdate(a) if a.agent.is_none()))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn clear_before_its_alias_links_is_announced_once() {
        let client = crate::test_utils::create_test_client().await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        sync(
            &client,
            vec![
                agent("a", None, false),
                chat("peer@s.whatsapp.net", Some("a")),
            ],
            false,
        )
        .await;
        recorder.0.lock().unwrap().clear();
        sync(
            &client,
            vec![agent("a", None, false), chat("alias@lid", None)],
            true,
        )
        .await;
        client
            .lid_pn_cache
            .add(&LidPnEntry::new("alias", "peer", LearningSource::Other))
            .await;
        client.chat_assignments().finish_snapshot().await;
        assert_eq!(
            recorder
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|e| matches!(&***e, Event::ChatAssignmentUpdate(_)))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn uncommitted_replacement_keeps_the_view() {
        let client = crate::test_utils::create_test_client().await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let api = client.chat_assignments();
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        recorder.0.lock().unwrap().clear();
        // Prepare a replacement directory, then fail the cursor commit that
        // would have carried it: nothing durable was written.
        let _prepared = api.prepare(&[], true).await.unwrap();
        assert_eq!(api.load().await.unwrap().agents.len(), 1);
        api.finish_snapshot().await;
        assert!(recorder.0.lock().unwrap().is_empty());
        assert!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .is_some()
        );
    }

    #[cfg(feature = "sqlite-storage")]
    #[tokio::test]
    async fn failed_cursor_commit_keeps_committed_directory_across_restart() {
        use portable_atomic::AtomicU64;
        use std::sync::atomic::Ordering;
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wa_assignments_restart_{}_{}.db",
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_file(&path);
        let url = path.to_string_lossy().into_owned();
        let peer = "peer@s.whatsapp.net";
        {
            let store = Arc::new(crate::store::SqliteStore::open(&url).await.unwrap());
            let client = crate::test_utils::create_test_client_with_backend(
                store as Arc<dyn wacore::store::traits::Backend>,
            )
            .await;
            sync(
                &client,
                vec![agent("a", None, false), chat(peer, Some("a"))],
                false,
            )
            .await;
            // The replacement directory is prepared, then the cursor commit
            // fails: no publish, no dispatch, process exits.
            let _prepared = client.chat_assignments().prepare(&[], true).await.unwrap();
        }
        let store = Arc::new(crate::store::SqliteStore::open(&url).await.unwrap());
        let client = crate::test_utils::create_test_client_with_backend(
            store as Arc<dyn wacore::store::traits::Backend>,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let api = client.chat_assignments();
        assert_eq!(
            api.agents().await.unwrap().len(),
            1,
            "committed view must survive a failed cursor commit and restart"
        );
        assert!(
            api.assigned_agent(&peer.parse().unwrap())
                .await
                .unwrap()
                .is_some()
        );
        // The replayed replacement lands and removes the agent exactly once.
        sync(&client, vec![], true).await;
        api.finish_snapshot().await;
        api.finish_snapshot().await;
        let got = recorder.0.lock().unwrap();
        assert_eq!(
            got.iter()
                .filter(|e| matches!(&***e, Event::ChatAssignmentUpdate(c) if c.agent_id.is_none()))
                .count(),
            1
        );
        assert_eq!(
            got.iter()
                .filter(|e| matches!(&***e, Event::DeviceAgentUpdate(a) if a.agent.is_none()))
                .count(),
            1
        );
        drop(got);
        drop(client);
        for suffix in ["", "-wal", "-shm"] {
            let mut p = path.clone().into_os_string();
            p.push(suffix);
            let _ = std::fs::remove_file(p);
        }
    }

    #[tokio::test]
    async fn unrelated_regular_commits_keep_the_committed_directory() {
        let client = crate::test_utils::create_test_client().await;
        let peer = "peer@s.whatsapp.net";
        sync(
            &client,
            vec![agent("a", None, false), chat(peer, Some("a"))],
            false,
        )
        .await;
        // Regular patches that touch no assignments advance the cursor on
        // their own. Fresh loads must still resolve the directory committed
        // with its own cursor step, not a state a later commit moved past.
        let backend = client.persistence_manager.backend();
        for version in [2, 3] {
            backend
                .commit_app_state_with_directory(
                    "regular",
                    wacore::appstate::hash::HashState {
                        version,
                        bootstrapped: true,
                        ..Default::default()
                    },
                    wacore::store::traits::AppStateCommit::Version,
                    None,
                    None,
                )
                .await
                .unwrap();
            let loaded = client.chat_assignments().load().await.unwrap();
            assert_eq!(loaded.agents.len(), 1);
            assert_eq!(loaded.chats.get(peer).map(String::as_str), Some("a"));
        }
    }

    #[tokio::test]
    async fn empty_rebuild_clears_the_directory() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::authenticate_iq_test_client(&client);
        sync(
            &client,
            vec![
                agent("a", None, false),
                chat("peer@s.whatsapp.net", Some("a")),
            ],
            false,
        )
        .await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        // Back to the never-bootstrapped cursor the empty response answers:
        // the seeded directory is committed state a genesis baseline replaces.
        client
            .persistence_manager
            .backend()
            .set_version_with_labels(
                "regular",
                wacore::appstate::hash::HashState::default(),
                None,
            )
            .await
            .unwrap();
        let server = async {
            let request = crate::test_utils::decode_sent_iq(&transport, 0).await;
            let id = request.get().attrs().optional_string("id").unwrap();
            let response = crate::client::batch_result(&id, &[("regular", None)]);
            crate::test_utils::answer_iq(&client, &id, &response).await;
        };
        let (result, ()) = tokio::join!(
            client.process_app_state_sync_task(schemas::WAPatchName::Regular, true),
            server
        );
        result.unwrap();
        let api = client.chat_assignments();
        assert!(api.agents().await.unwrap().is_empty());
        assert!(api.load().await.unwrap().chats.is_empty());
        assert_eq!(
            recorder
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|e| matches!(
                    &***e,
                    Event::ChatAssignmentUpdate(_) | Event::DeviceAgentUpdate(_)
                ))
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn restored_on_last_page() {
        let client = crate::test_utils::create_test_client().await;
        let recorder = Arc::new(Recorder::default());
        client
            .core
            .event_bus
            .subscribe_handler(recorder.clone())
            .detach();
        let batch = || {
            vec![
                agent("a", None, false),
                chat("peer@s.whatsapp.net", Some("a")),
            ]
        };
        sync(&client, batch(), false).await;
        recorder.0.lock().unwrap().clear();
        sync(&client, vec![], true).await;
        sync(&client, batch(), false).await;
        client.chat_assignments().finish_snapshot().await;
        assert_eq!(recorder.0.lock().unwrap().len(), 2);
    }
}
