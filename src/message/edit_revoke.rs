//! Inbound legacy edit/revoke authorization.
//!
//! WA Web validates these against its message store (`WAWebDBProcessEditProtocolMsgs`,
//! `WAWebDBProcessRevokeMsgs`): the editor/revoker must be the parent author
//! (admin revoke only in group/newsletter), a forwarded parent cannot be
//! edited, and both must land inside their processing windows. This library
//! keeps no message store, so it enforces everything derivable from the
//! authenticated envelope plus the parent timestamp it already retains for
//! message secrets, and leaves the rest to the consumer (see
//! [`InboundMessage::edit_origin`](wacore::types::events::InboundMessage)).
//! The gate sits on live dispatch; PDO recovery republishes the account's
//! own phone-supplied copy and is not re-authorized here.

use super::*;
use wacore::proto_helpers::MessageExt;
use wacore::types::message::EditAttribute;

/// WA Web `WAWebRevokeMsgConstants`: sender/admin revoke window plus the
/// receiver margin, and the longer newsletter window (margin included).
const REVOKE_WINDOW_SECS: i64 = 2 * 86_400 + 43_200 + 43_200;
const NEWSLETTER_REVOKE_WINDOW_SECS: i64 = 30 * 86_400 + 43_200;
/// WA Web `WAWebMessageEditUtils`: newsletter edits process for 30 days
/// regardless of the AB prop.
pub(super) const NEWSLETTER_EDIT_WINDOW_SECS: i64 = 30 * 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EditRevokeKind {
    Edit,
    Revoke,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RejectReason {
    MissingTargetKey,
    TargetChatMismatch,
    AuthorMismatch,
    AdminOutsideGroupOrNewsletter,
    Forwarded,
    OutsideWindow,
}

/// What the envelope alone proves about a legacy edit/revoke target. The
/// parent timestamp is resolved by the caller only for targets that pass
/// this stage, so a forged protocol message costs no store lookup.
pub(super) struct Target {
    pub(super) kind: EditRevokeKind,
    pub(super) id: String,
    pub(super) author: Jid,
    authored_ts: i64,
}

pub(super) enum Verdict {
    /// Not a legacy edit/revoke; dispatch as usual.
    NotApplicable,
    Accept(Target),
    Reject(RejectReason),
}

/// Edit processing window for `chat`: the AB prop (fallback 1200s, as WA
/// Web) or the fixed newsletter window.
pub(super) fn edit_window_secs(chat: &Jid, ab_prop_secs: Option<i64>) -> i64 {
    if chat.is_newsletter() {
        NEWSLETTER_EDIT_WINDOW_SECS
    } else {
        ab_prop_secs.filter(|secs| *secs > 0).unwrap_or(1200)
    }
}

fn same_user(a: &Jid, b: &Jid) -> bool {
    a.to_non_ad() == b.to_non_ad()
}

fn sender_is(info: &MessageInfo, user: &Jid) -> bool {
    same_user(&info.source.sender, user)
        || info
            .source
            .sender_alt
            .as_ref()
            .is_some_and(|alt| same_user(alt, user))
}

/// Authorize a legacy (plaintext protocol) edit/revoke from the envelope.
///
/// `own` is every spelling of this account (PN and LID). The stanza `edit`
/// attribute is server-stamped: `AdminRevoke`/`AdminEdit` are the only
/// evidence of admin standing available without a roster fetch, so they are
/// honoured only where WA Web allows admin action at all (group/newsletter)
/// and never as a substitute for authorship elsewhere.
pub(super) fn authorize(msg: &wa::Message, info: &MessageInfo, own: &[Jid]) -> Verdict {
    let Some(protocol) = msg.protocol_message.as_option() else {
        return Verdict::NotApplicable;
    };
    let kind = match protocol.r#type {
        Some(wa::message::protocol_message::Type::MESSAGE_EDIT) => EditRevokeKind::Edit,
        Some(wa::message::protocol_message::Type::REVOKE) => EditRevokeKind::Revoke,
        _ => return Verdict::NotApplicable,
    };
    let Some(key) = protocol.key.as_option() else {
        return Verdict::Reject(RejectReason::MissingTargetKey);
    };
    let Some(id) = key.id.as_deref().filter(|id| !id.is_empty()) else {
        return Verdict::Reject(RejectReason::MissingTargetKey);
    };
    let chat = &info.source.chat;
    // The target must name this chat. A DM key may spell the peer in the
    // other namespace than the stanza did; group/newsletter keys are exact.
    let remote_matches = key
        .remote_jid
        .as_deref()
        .and_then(|jid| jid.parse::<Jid>().ok())
        .is_some_and(|remote| {
            same_user(&remote, chat)
                || info
                    .source
                    .sender_alt
                    .as_ref()
                    .is_some_and(|alt| same_user(&remote, alt) && sender_is(info, chat))
        });
    if !remote_matches {
        return Verdict::Reject(RejectReason::TargetChatMismatch);
    }

    let participant = key
        .participant
        .as_deref()
        .and_then(|jid| jid.parse::<Jid>().ok());
    let author_is_own = key.from_me == Some(true)
        || participant
            .as_ref()
            .is_some_and(|p| own.iter().any(|own| same_user(own, p)));
    // The author the key claims: the named participant, ourselves for a
    // from-me key, the newsletter itself, or the DM peer.
    let author = match participant {
        Some(participant) => participant,
        None if author_is_own => match own.first() {
            Some(own) => own.clone(),
            None => return Verdict::Reject(RejectReason::AuthorMismatch),
        },
        None if chat.is_newsletter() || chat.is_group() || chat.is_status_broadcast() => {
            // Group/status keys name the author in `participant`; without it
            // there is nobody to authorize against. A newsletter post's
            // author is the newsletter.
            if chat.is_newsletter() {
                chat.clone()
            } else {
                return Verdict::Reject(RejectReason::MissingTargetKey);
            }
        }
        None => chat.clone(),
    };
    if author_is_own && !own.iter().any(|own| same_user(own, &author)) {
        return Verdict::Reject(RejectReason::AuthorMismatch);
    }

    let admin_attr = matches!(
        info.edit,
        EditAttribute::AdminRevoke | EditAttribute::AdminEdit
    );
    let sender_is_author = sender_is(info, &author) || (author_is_own && info.source.is_from_me);
    if !sender_is_author {
        // Only a server-stamped admin action in a group/newsletter may
        // touch another author's message, and only the matching kind:
        // an admin-revoke stamp does not authorize an edit.
        let admin_ok = (chat.is_group() || chat.is_newsletter())
            && matches!(
                (kind, &info.edit),
                (EditRevokeKind::Revoke, EditAttribute::AdminRevoke)
                    | (EditRevokeKind::Edit, EditAttribute::AdminEdit)
            );
        if !admin_ok {
            return Verdict::Reject(if admin_attr {
                RejectReason::AdminOutsideGroupOrNewsletter
            } else {
                RejectReason::AuthorMismatch
            });
        }
    }

    if kind == EditRevokeKind::Edit
        && (msg.is_forwarded()
            || protocol
                .edited_message
                .as_option()
                .is_some_and(|edited| edited.is_forwarded()))
    {
        return Verdict::Reject(RejectReason::Forwarded);
    }

    Verdict::Accept(Target {
        kind,
        id: id.to_owned(),
        author,
        authored_ts: protocol
            .timestamp_ms
            .map(|ms| ms / 1000)
            .filter(|ts| *ts > 0)
            .unwrap_or_else(|| info.timestamp.as_secs()),
    })
}

impl Target {
    /// Window check against the parent's event time when the secret store
    /// retained one. Unknown parent time stays permissive: the consumer's
    /// store is the only place that fact exists, and WA Web's orphan
    /// handling likewise defers rather than drops.
    pub(super) fn within_window(
        &self,
        chat: &Jid,
        parent_ts: Option<i64>,
        edit_window_secs: i64,
        note_to_self_forever: bool,
    ) -> Result<(), RejectReason> {
        let Some(parent_ts) = parent_ts.filter(|ts| *ts > 0) else {
            return Ok(());
        };
        let inside = match self.kind {
            // WA Web compares authored time, so an offline delivery gap
            // does not expire a validly authored edit/revoke.
            EditRevokeKind::Edit => {
                note_to_self_forever
                    || self.authored_ts < parent_ts.saturating_add(edit_window_secs)
            }
            EditRevokeKind::Revoke => {
                let window = if chat.is_newsletter() {
                    NEWSLETTER_REVOKE_WINDOW_SECS
                } else {
                    REVOKE_WINDOW_SECS
                };
                self.authored_ts.saturating_sub(parent_ts) <= window
            }
        };
        if inside {
            Ok(())
        } else {
            Err(RejectReason::OutsideWindow)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jid(s: &str) -> Jid {
        s.parse().unwrap()
    }

    fn info(chat: &str, sender: &str, edit: EditAttribute) -> MessageInfo {
        MessageInfo {
            timestamp: wacore::time::Timestamp::from_secs(1_700_000_000).unwrap(),
            edit,
            source: crate::types::message::MessageSource {
                chat: jid(chat),
                sender: jid(sender),
                is_group: chat.ends_with("@g.us"),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn protocol(
        kind: wa::message::protocol_message::Type,
        remote: &str,
        participant: Option<&str>,
        from_me: Option<bool>,
    ) -> wa::Message {
        let mut key = wa::MessageKey::default();
        key.remote_jid = Some(remote.to_owned());
        key.id = Some("PARENT".to_owned());
        key.participant = participant.map(str::to_owned);
        key.from_me = from_me;
        let mut protocol = wa::message::ProtocolMessage::default();
        protocol.r#type = Some(kind);
        protocol.key = waproto::protobuf::MessageField::some(key);
        let mut msg = wa::Message::default();
        msg.protocol_message = waproto::protobuf::MessageField::some(protocol);
        msg
    }

    const GROUP: &str = "120000000001@g.us";
    const AUTHOR: &str = "5511000000001@s.whatsapp.net";
    const OTHER: &str = "5511000000002@s.whatsapp.net";
    const OWN: &str = "5511000000009@s.whatsapp.net";

    fn verdict(msg: &wa::Message, info: &MessageInfo) -> Verdict {
        authorize(msg, info, &[jid(OWN)])
    }

    #[test]
    fn group_member_cannot_revoke_or_edit_anothers_message() {
        for kind in [
            wa::message::protocol_message::Type::REVOKE,
            wa::message::protocol_message::Type::MESSAGE_EDIT,
        ] {
            let msg = protocol(kind, GROUP, Some(AUTHOR), Some(false));
            assert!(matches!(
                verdict(&msg, &info(GROUP, OTHER, EditAttribute::Empty)),
                Verdict::Reject(RejectReason::AuthorMismatch)
            ));
            // The author themselves passes.
            assert!(matches!(
                verdict(&msg, &info(GROUP, AUTHOR, EditAttribute::Empty)),
                Verdict::Accept(_)
            ));
        }
    }

    #[test]
    fn admin_revoke_needs_group_or_newsletter_and_matching_stamp() {
        let msg = protocol(
            wa::message::protocol_message::Type::REVOKE,
            GROUP,
            Some(AUTHOR),
            Some(false),
        );
        assert!(matches!(
            verdict(&msg, &info(GROUP, OTHER, EditAttribute::AdminRevoke)),
            Verdict::Accept(_)
        ));
        // An admin stamp does not authorize the other kind.
        let edit = protocol(
            wa::message::protocol_message::Type::MESSAGE_EDIT,
            GROUP,
            Some(AUTHOR),
            Some(false),
        );
        assert!(matches!(
            verdict(&edit, &info(GROUP, OTHER, EditAttribute::AdminRevoke)),
            Verdict::Reject(_)
        ));
        // Admin revoke in a DM is rejected even with the stamp.
        let dm = protocol(
            wa::message::protocol_message::Type::REVOKE,
            AUTHOR,
            None,
            Some(false),
        );
        assert!(matches!(
            verdict(&dm, &info(AUTHOR, OTHER, EditAttribute::AdminRevoke)),
            Verdict::Reject(RejectReason::AdminOutsideGroupOrNewsletter)
        ));
    }

    #[test]
    fn dm_peer_cannot_revoke_our_message_and_we_can() {
        let ours = protocol(
            wa::message::protocol_message::Type::REVOKE,
            AUTHOR,
            None,
            Some(true),
        );
        assert!(matches!(
            verdict(&ours, &info(AUTHOR, AUTHOR, EditAttribute::SenderRevoke)),
            Verdict::Reject(RejectReason::AuthorMismatch)
        ));
        let mut self_info = info(AUTHOR, OWN, EditAttribute::SenderRevoke);
        self_info.source.is_from_me = true;
        assert!(matches!(verdict(&ours, &self_info), Verdict::Accept(_)));
    }

    #[test]
    fn target_chat_mismatch_and_missing_key_reject() {
        let msg = protocol(
            wa::message::protocol_message::Type::REVOKE,
            "120000000002@g.us",
            Some(AUTHOR),
            Some(false),
        );
        assert!(matches!(
            verdict(&msg, &info(GROUP, AUTHOR, EditAttribute::Empty)),
            Verdict::Reject(RejectReason::TargetChatMismatch)
        ));
        let mut bare = wa::Message::default();
        let mut protocol = wa::message::ProtocolMessage::default();
        protocol.r#type = Some(wa::message::protocol_message::Type::REVOKE);
        bare.protocol_message = waproto::protobuf::MessageField::some(protocol);
        assert!(matches!(
            verdict(&bare, &info(GROUP, AUTHOR, EditAttribute::Empty)),
            Verdict::Reject(RejectReason::MissingTargetKey)
        ));
    }

    #[test]
    fn windows_use_authored_time_and_newsletter_lengths() {
        let parent = 1_700_000_000;
        let edit = protocol(
            wa::message::protocol_message::Type::MESSAGE_EDIT,
            AUTHOR,
            None,
            Some(false),
        );
        let Verdict::Accept(target) = verdict(&edit, &info(AUTHOR, AUTHOR, EditAttribute::Empty))
        else {
            panic!("author edit must accept");
        };
        // info timestamp is the parent time here; authored inside 1200s.
        assert!(
            target
                .within_window(&jid(AUTHOR), Some(parent), 1200, false)
                .is_ok()
        );
        assert_eq!(
            target.within_window(&jid(AUTHOR), Some(parent - 1200), 1200, false),
            Err(RejectReason::OutsideWindow)
        );
        // Note-to-self forever exempts the edit window.
        assert!(
            target
                .within_window(&jid(AUTHOR), Some(parent - 999_999), 1200, true)
                .is_ok()
        );
        // Unknown parent time is permissive (consumer store decides).
        assert!(
            target
                .within_window(&jid(AUTHOR), None, 1200, false)
                .is_ok()
        );

        let revoke = protocol(
            wa::message::protocol_message::Type::REVOKE,
            AUTHOR,
            None,
            Some(false),
        );
        let Verdict::Accept(target) =
            verdict(&revoke, &info(AUTHOR, AUTHOR, EditAttribute::SenderRevoke))
        else {
            panic!("author revoke must accept");
        };
        // 2.5d + 12h margin boundary.
        assert!(
            target
                .within_window(&jid(AUTHOR), Some(parent - REVOKE_WINDOW_SECS), 1200, false)
                .is_ok()
        );
        assert_eq!(
            target.within_window(
                &jid(AUTHOR),
                Some(parent - REVOKE_WINDOW_SECS - 1),
                1200,
                false
            ),
            Err(RejectReason::OutsideWindow)
        );
        assert_eq!(
            edit_window_secs(&jid("120000000001@newsletter"), Some(5)),
            NEWSLETTER_EDIT_WINDOW_SECS
        );
        assert_eq!(edit_window_secs(&jid(AUTHOR), Some(0)), 1200);
        assert_eq!(edit_window_secs(&jid(AUTHOR), Some(3600)), 3600);
    }
}
