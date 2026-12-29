use super::{Arc, Event, Jid, TestClient};
use wacore::stanza::groups::GroupNotificationAction;

impl TestClient {
    /// Wait for a w:gp2 group notification.
    pub async fn wait_for_group_notification(
        &mut self,
        timeout_secs: u64,
    ) -> anyhow::Result<Arc<Event>> {
        self.wait_for_event(timeout_secs, |e| {
            matches!(e, Event::Notification(node) if node.get().get_attr("type").is_some_and(|v| v.as_str() == "w:gp2"))
        })
        .await
    }

    /// The add IQ and another member's notification can both arrive before the
    /// sender applies its own roster patch. A send racing that patch can fail.
    pub async fn wait_for_group_add(&mut self, group: &Jid, user: &Jid) -> anyhow::Result<()> {
        self.wait_for_event(10, |event| {
            let Event::GroupUpdate(update) = event else { return false };
            update.group_jid == *group
                && matches!(&*update.action, GroupNotificationAction::Add { participants, .. }
                    if participants.iter().any(|p| p.jid == *user || p.phone_number.as_ref() == Some(user)))
        }).await?;
        Ok(())
    }
}
