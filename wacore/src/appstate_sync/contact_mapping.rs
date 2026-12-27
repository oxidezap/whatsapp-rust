use super::{Mutation, WAPatchName, wa};
use crate::appstate::schemas::PN_FOR_LID_CHAT;
use wacore_binary::Jid;

/// A validated pnForLidChat SET pair, with user addresses in LID and PN namespaces.
pub fn pn_for_lid_chat_pair(m: &Mutation) -> Option<(Jid, Jid)> {
    pair(m, false)
}

pub(super) fn observed_pair(collection: &str, m: &Mutation) -> Option<(Jid, Jid)> {
    pair(m, collection == WAPatchName::CriticalUnblockLow.as_str())
}

fn pair(m: &Mutation, include_contacts: bool) -> Option<(Jid, Jid)> {
    let [command, index_jid] = m.index.as_slice() else {
        return None;
    };
    if m.operation != wa::syncd_mutation::SyncdOperation::Set {
        return None;
    }
    let value = m.action_value.as_ref()?;
    let (lid, pn) = if command == PN_FOR_LID_CHAT.name {
        (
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
            value.contact_action.as_option()?.lid_jid.as_deref()?,
            index_jid.as_str(),
        )
    } else {
        return None;
    };
    let lid: Jid = lid.parse().ok()?;
    let pn: Jid = pn.parse().ok()?;
    (lid.is_lid() && pn.is_pn() && bare_user(&lid) && bare_user(&pn)).then_some((lid, pn))
}

fn bare_user(jid: &Jid) -> bool {
    !jid.user.is_empty()
        && jid.user != "0"
        && jid.user.bytes().all(|byte| byte.is_ascii_digit())
        && jid.device == 0
        && jid.agent == 0
        && jid.integrator == 0
}
