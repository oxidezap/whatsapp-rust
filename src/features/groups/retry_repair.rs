use super::*;

impl Groups<'_> {
    pub(crate) async fn can_repair_cold_retry(&self, chat: &Jid, forms: &[Jid; 2]) -> bool {
        let blocked = || {
            recovery_state::retry_blocked(self.client, chat)
                || recovery_state::warm_rejected_contains(self.client, chat)
                || recovery_state::aliases_pending(self.client, chat, None)
        };
        if blocked() {
            return false;
        }
        // A saved roster can rule out repair after a departure. It never
        // supplies the missing authorization to retransmit.
        let Ok(Ok(stored)) = self.read_group_blob_bounded(chat).await else {
            return false;
        };
        if let Some(bytes) = stored {
            let Ok(roster) = serde_json::from_slice::<GroupRoutingInfo>(&bytes) else {
                return false;
            };
            if !roster
                .participants
                .iter()
                .any(|member| forms.iter().any(|jid| same_participant_jid(member, jid)))
            {
                return false;
            }
            if forms[0].is_pn() != forms[1].is_pn() {
                let (pn, lid) = if forms[0].is_pn() {
                    (&forms[0], &forms[1])
                } else {
                    (&forms[1], &forms[0])
                };
                let alias = crate::retry::RetryAlias {
                    pn: pn.user.clone(),
                    lid: lid.user.clone(),
                };
                if !alias.agrees_with(&roster) {
                    return false;
                }
            }
        }
        matches!(self.routing_snapshot_bounded(chat).await, Some(None)) && !blocked()
    }
}
