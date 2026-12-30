use super::{Arc, Event, Jid, TestClient};
use wacore::stanza::groups::{GroupNotificationAction, GroupParticipantInfo};

fn added_member(p: &GroupParticipantInfo, phone: &Jid, lid: Option<&Jid>) -> bool {
    p.jid == *phone
        || p.phone_number.as_ref() == Some(phone)
        || lid.is_some_and(|lid| p.jid == *lid || p.lid.as_ref() == Some(lid))
}

#[test]
fn group_add_matches_the_members_lid_without_a_phone_hint() {
    let phone = Jid::pn("12025550102");
    let lid = Jid::lid("100000000000102");
    let participant = GroupParticipantInfo::builder().jid(lid.clone()).build();
    assert!(added_member(&participant, &phone, Some(&lid)));
    assert!(!added_member(&participant, &phone, None));
    let other = GroupParticipantInfo::builder()
        .jid(Jid::lid(phone.user.as_str()))
        .build();
    assert!(!added_member(&other, &phone, Some(&lid)));
}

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
    pub async fn wait_for_group_add(
        &mut self,
        group: &Jid,
        member: &TestClient,
    ) -> anyhow::Result<()> {
        let phone = member.jid().await;
        let lid = member.client.lid().map(|jid| jid.to_non_ad());
        self.wait_for_event(10, |event| {
            let Event::GroupUpdate(update) = event else {
                return false;
            };
            update.group_jid == *group
                && matches!(&*update.action, GroupNotificationAction::Add { participants, .. }
                    if participants.iter().any(|p| added_member(p, &phone, lid.as_ref())))
        })
        .await?;
        Ok(())
    }
}
