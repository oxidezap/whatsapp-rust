use super::{AppStateMutationPersistence, Mutation, WAPatchName, wa};
use crate::appstate::schemas::PN_FOR_LID_CHAT;
use crate::store::error::Result;
use wacore_binary::Jid;

/// A validated pnForLidChat SET pair, with user addresses in LID and PN namespaces.
pub fn pn_for_lid_chat_pair(m: &Mutation) -> Option<(Jid, Jid)> {
    let (_, lid, pn) = pair(m, false)?;
    Some((lid, pn))
}

pub(super) async fn persist(
    persistence: &impl AppStateMutationPersistence,
    collection: &str,
    mutations: &[Mutation],
) -> Result<()> {
    let include_contacts = collection == WAPatchName::CriticalUnblockLow.as_str();
    let mut chats = Vec::new();
    let mut contacts = Vec::new();
    for (source, lid, pn) in mutations.iter().filter_map(|m| pair(m, include_contacts)) {
        let output = match source {
            PairSource::Chat => &mut chats,
            PairSource::Contact => &mut contacts,
        };
        output.push((lid.user.to_string(), pn.user.to_string()));
    }
    if !chats.is_empty() {
        persistence.persist_lid_pn_mappings(chats).await?;
    }
    if !contacts.is_empty() {
        persistence
            .persist_contact_lid_pn_mappings(contacts)
            .await?;
    }
    Ok(())
}

enum PairSource {
    Chat,
    Contact,
}

fn pair(m: &Mutation, include_contacts: bool) -> Option<(PairSource, Jid, Jid)> {
    let [command, index_jid] = m.index.as_slice() else {
        return None;
    };
    if m.operation != wa::syncd_mutation::SyncdOperation::Set {
        return None;
    }
    let value = m.action_value.as_ref()?;
    let (source, lid, pn) = if command == PN_FOR_LID_CHAT.name {
        (
            PairSource::Chat,
            index_jid.as_str(),
            value
                .pn_for_lid_chat_action
                .as_option()?
                .pn_jid
                .as_deref()?,
        )
    } else if include_contacts && command == "contact" {
        // WAWebContactSync takes the phone from the index and learns a
        // mapping only when the contact carries a LID.
        (
            PairSource::Contact,
            value.contact_action.as_option()?.lid_jid.as_deref()?,
            index_jid.as_str(),
        )
    } else {
        return None;
    };
    let lid: Jid = lid.parse().ok()?;
    let pn: Jid = pn.parse().ok()?;
    (lid.is_lid() && pn.is_pn() && bare_user(&lid) && bare_user(&pn)).then_some((source, lid, pn))
}

fn bare_user(jid: &Jid) -> bool {
    !jid.user.is_empty()
        && jid.user != "0"
        && jid.user.bytes().all(|byte| byte.is_ascii_digit())
        && jid.device == 0
        && jid.agent == 0
        && jid.integrator == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex;

    #[derive(Default)]
    struct ChatOnlyAdapter {
        chats: Mutex<Vec<(String, String)>>,
    }

    #[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
    #[cfg_attr(not(target_arch = "wasm32"), async_trait)]
    impl AppStateMutationPersistence for ChatOnlyAdapter {
        async fn persist_status_privacy(
            &self,
            _: &wa::sync_action_value::StatusPrivacyAction,
        ) -> Result<()> {
            Ok(())
        }

        async fn persist_lid_pn_mappings(&self, pairs: Vec<(String, String)>) -> Result<()> {
            self.chats.lock().unwrap().extend(pairs);
            Ok(())
        }
    }

    #[tokio::test]
    async fn contact_observations_do_not_reach_a_chat_only_adapter() {
        let adapter = ChatOnlyAdapter::default();
        let mut chat = wa::SyncActionValue::default();
        chat.pn_for_lid_chat_action.get_or_insert_default().pn_jid =
            Some("12025550111@s.whatsapp.net".into());
        let mut contact = wa::SyncActionValue::default();
        contact.contact_action.get_or_insert_default().lid_jid = Some("111111111111112@lid".into());
        let mutations = [
            Mutation {
                index: vec![PN_FOR_LID_CHAT.name.into(), "111111111111111@lid".into()],
                operation: wa::syncd_mutation::SyncdOperation::Set,
                action_value: Some(chat),
            },
            Mutation {
                index: vec!["contact".into(), "12025550112@s.whatsapp.net".into()],
                operation: wa::syncd_mutation::SyncdOperation::Set,
                action_value: Some(contact),
            },
        ];
        persist(
            &adapter,
            WAPatchName::CriticalUnblockLow.as_str(),
            &mutations,
        )
        .await
        .unwrap();
        assert_eq!(
            *adapter.chats.lock().unwrap(),
            [("111111111111111".to_string(), "12025550111".to_string())]
        );
    }
}
