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

/// WAWebRevoke.isWithinRevokeWindow adds the receiver margin after
/// selecting the base window, including for newsletters.
const RECEIVER_MARGIN_SECS: i64 = 12 * 3600;
const REVOKE_WINDOW_SECS: i64 = 2 * 86_400 + 43_200 + RECEIVER_MARGIN_SECS;
const NEWSLETTER_REVOKE_WINDOW_SECS: i64 = 30 * 86_400 + RECEIVER_MARGIN_SECS;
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
    MissingEditContent,
    TargetChatMismatch,
    AuthorMismatch,
    AdminOutsideGroupOrNewsletter,
    Forwarded,
    OutsideWindow,
    /// Edit/revoke anywhere but the bare top level (or beside a wrapper
    /// whose inner message is what `get_base_message()` consumers see).
    /// Senders emit it top-level only — `device_sent_message` is already
    /// unwrapped upstream — so a wrapped one is never a legitimate shape
    /// to authorize against a second, divergent view of the message.
    Wrapped,
    /// A secret edit whose inner key diverges from the target the
    /// envelope secret authenticated. Decrypting proves the envelope
    /// target only, so the inner edit must not dispatch or be journaled
    /// under any origin.
    DivergentSecretEdit,
}

/// What the envelope alone proves about a legacy edit/revoke target. The
/// parent timestamp is resolved by the caller only for targets that pass
/// this stage, so a forged protocol message costs no store lookup.
pub(super) struct Target<'a> {
    pub(super) kind: EditRevokeKind,
    pub(super) id: &'a str,
    pub(super) author: Jid,
    stanza_ts: i64,
}

pub(super) enum Verdict<'a> {
    /// Not a legacy edit/revoke; dispatch as usual.
    NotApplicable,
    Accept(Target<'a>),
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

/// Compare the fields preserved by `Jid::to_non_ad` without cloning the users.
#[inline(never)]
pub(super) fn same_user(a: &Jid, b: &Jid) -> bool {
    a.user == b.user && a.server == b.server && a.integrator == b.integrator
}

fn own_is(own: [Option<&Jid>; 2], user: &Jid) -> bool {
    own.into_iter().flatten().any(|own| same_user(own, user))
}

fn sender_is(info: &MessageInfo, sender_alt: Option<&Jid>, user: &Jid) -> bool {
    same_user(&info.source.sender, user) || sender_alt.is_some_and(|alt| same_user(alt, user))
}

/// WAWebLidMigrationUtils.toCommonAddressingMode compares the author's
/// alternate identity when a group changes addressing families.
pub(super) fn needs_group_alias(info: &MessageInfo) -> bool {
    info.source.chat.is_group() && !info.source.is_from_me && info.source.sender_alt.is_none()
}

pub(super) fn protocol_kind(msg: &wa::Message) -> Option<EditRevokeKind> {
    match msg.protocol_message.as_option()?.r#type {
        Some(wa::message::protocol_message::Type::MESSAGE_EDIT) => Some(EditRevokeKind::Edit),
        Some(wa::message::protocol_message::Type::REVOKE) => Some(EditRevokeKind::Revoke),
        _ => None,
    }
}

/// Whether `msg` carries a legacy edit/revoke this gate must authorize:
/// a top-level protocol edit/revoke, or one hiding under a wrapper where
/// `get_base_message()` consumers would still act on it. This is the
/// cheap synchronous check every dispatched message pays; everything
/// behind it (own-identity snapshot, parent lookup, AB props) runs only
/// for the rare candidate. Outlined: the wrapper walk must not grow the
/// prepare/dispatch poll frames every receive lane carries.
#[inline(never)]
pub(super) fn needs_authorization(msg: &wa::Message) -> bool {
    needs_authorization_with_base(msg, msg.get_base_message())
}

/// [`needs_authorization`] for a caller that already resolved
/// `msg.get_base_message()` for its own projection: the common path
/// then pays only the two protocol-kind checks, not a second walk.
pub(super) fn needs_authorization_with_base(msg: &wa::Message, base: &wa::Message) -> bool {
    protocol_kind(msg).is_some() || (!std::ptr::eq(base, msg) && protocol_kind(base).is_some())
}

pub(super) enum SecretEditVerdict {
    /// Not a decrypted secret edit; dispatch takes its ordinary path.
    NotApplicable,
    /// The inner edit names the target the secret authenticated.
    Validated,
    /// The inner edit names a different target than the secret
    /// authenticated; it must not dispatch at all.
    Divergent,
}

/// Whether a decrypted secret edit may claim secret validation. Decrypting
/// authenticates only the envelope target — this stanza's chat, the editor
/// as parent author, and `target_message_key.id`, the triple the secret
/// lookup and HKDF bound. The inner `protocol_message.key` is plaintext the
/// editor chose freely, so it is normalized against the authenticated
/// envelope exactly as the legacy gate normalizes its key (sender frame,
/// PN/LID alternates) and must land on that same chat, author and id;
/// otherwise an author of one message could spend its secret on an edit
/// naming another.
pub(super) fn secret_edit_verdict(
    envelope: &wa::Message,
    inner: &wa::Message,
    info: &MessageInfo,
    sender_alt: Option<&Jid>,
    own: [Option<&Jid>; 2],
) -> SecretEditVerdict {
    let Some(env) = crate::features::message_edit::extract_secret_encrypted(envelope)
        .filter(|env| env.kind == crate::features::message_edit::SecretEncKind::MessageEdit)
    else {
        return SecretEditVerdict::NotApplicable;
    };
    let validated = env.target_id().is_some_and(|target_id| {
        normalize_target(inner, info, sender_alt, own).is_ok_and(|target| {
            target.kind == EditRevokeKind::Edit
                && target.id == target_id
                && (sender_is(info, sender_alt, &target.author)
                    || (info.source.is_from_me && own_is(own, &target.author)))
        })
    });
    if validated {
        SecretEditVerdict::Validated
    } else {
        SecretEditVerdict::Divergent
    }
}

/// Origin marker for a projected message whose secret validation outcome
/// is already known. The marker is established here, at prepare time, and
/// persisted with the journal occurrence: it must never be re-derived
/// from the carrier on replay, because a carrier can hold a malformed
/// secret envelope beside the legacy edit that actually dispatched, and
/// the envelope's type alone would claim a verification that never
/// happened.
#[inline(never)]
pub(super) fn established_origin(
    projection: &wa::Message,
    secret_validated: bool,
) -> Option<wacore::types::message::MessageEditOrigin> {
    (protocol_kind(projection) == Some(EditRevokeKind::Edit)).then_some(if secret_validated {
        wacore::types::message::MessageEditOrigin::SecretValidated
    } else {
        wacore::types::message::MessageEditOrigin::Legacy
    })
}

/// Normalize an edit/revoke target key against the authenticated envelope.
///
/// `own` is every spelling of this account (PN and LID). The target key
/// is written in the *actor's* frame, not the receiver's: a sender
/// edit/revoke carries `from_me = true` (group edits also name the actor
/// in `participant`, sender revokes never do) and, in a DM, names the
/// receiver in `remote_jid`. Only an admin action names the author
/// explicitly (`from_me = false` + `participant`), and a key with neither
/// names the receiver. The key is therefore normalized against who
/// actually sent this stanza before any chat or authorship check reads it.
fn normalize_target<'a>(
    msg: &'a wa::Message,
    info: &MessageInfo,
    sender_alt: Option<&Jid>,
    own: [Option<&Jid>; 2],
) -> Result<Target<'a>, RejectReason> {
    // A wrapped edit/revoke would dispatch past this gate while
    // `get_base_message()` consumers still act on it; the legitimate
    // shape is the bare top-level protocol message.
    let wrapped = !std::ptr::eq(msg.get_base_message(), msg);
    let Some(kind) = protocol_kind(msg) else {
        return Err(RejectReason::Wrapped);
    };
    if wrapped {
        return Err(RejectReason::Wrapped);
    }
    let protocol = msg.protocol_message.as_option().expect("kind checked");
    let Some(key) = protocol.key.as_option() else {
        return Err(RejectReason::MissingTargetKey);
    };
    let Some(id) = key.id.as_deref().filter(|id| !id.is_empty()) else {
        return Err(RejectReason::MissingTargetKey);
    };
    let chat = &info.source.chat;
    let peer_chat = !chat.is_group()
        && !chat.is_newsletter()
        && !chat.is_status_broadcast()
        && !chat.is_broadcast_list();
    let Some(remote) = key
        .remote_jid
        .as_deref()
        .and_then(|jid| jid.parse::<Jid>().ok())
    else {
        return Err(RejectReason::TargetChatMismatch);
    };
    // The target must name this chat. A DM key may spell the peer in the
    // other namespace than the stanza did (either direction: the peer's
    // alternate on an incoming stanza, the recipient's on a self-sync),
    // and a peer's sender-frame DM key names us, the receiver.
    let remote_matches = same_user(&remote, chat)
        || info
            .source
            .sender_alt
            .as_ref()
            .is_some_and(|alt| same_user(&remote, alt) && sender_is(info, sender_alt, chat))
        || info
            .source
            .recipient_alt
            .as_ref()
            .is_some_and(|alt| same_user(&remote, alt) && info.source.is_from_me)
        || (peer_chat && !info.source.is_from_me && own_is(own, &remote));
    if !remote_matches {
        return Err(RejectReason::TargetChatMismatch);
    }

    let participant = key
        .participant
        .as_deref()
        .and_then(|jid| jid.parse::<Jid>().ok());
    let author = if key.from_me == Some(true) {
        // Sender frame: the author is the actor the envelope
        // authenticated. A participant naming anyone else is a claim
        // to another author's message, not an admin action.
        match participant {
            Some(participant)
                if sender_is(info, sender_alt, &participant)
                    || (info.source.is_from_me && own_is(own, &participant)) =>
            {
                participant
            }
            Some(_) => return Err(RejectReason::AuthorMismatch),
            None if info.source.is_from_me => match own.into_iter().flatten().next() {
                Some(own) => own.clone(),
                None => return Err(RejectReason::AuthorMismatch),
            },
            None => info.source.sender.to_non_ad(),
        }
    } else {
        match participant {
            // Admin frame (or a receiver-frame key): the named author.
            Some(participant) => participant,
            None if chat.is_newsletter() => chat.clone(),
            None if peer_chat => {
                // A DM key without a participant names the author by
                // elimination: the peer, unless the key names us as
                // the target's author in the actor's frame.
                if !same_user(&remote, chat) && own_is(own, &remote) {
                    remote
                } else {
                    chat.clone()
                }
            }
            // WA Web `translateRegularMessageKeyToLocalReference`: outside our
            // own frame, a key without a participant is the receiver's own
            // message. Android writes that shape when an admin deletes a group
            // status, and `authorize` still demands the admin stamp for it.
            None => match own.into_iter().flatten().next() {
                Some(own) if key.participant.is_none() && !info.source.is_from_me => own.clone(),
                _ => return Err(RejectReason::MissingTargetKey),
            },
        }
    };
    Ok(Target {
        kind,
        id,
        author,
        stanza_ts: info.timestamp.as_secs(),
    })
}

/// Authorize a legacy (plaintext protocol) edit/revoke from the envelope.
/// The stanza `edit` attribute is server-stamped: `AdminRevoke`/`AdminEdit`
/// are the only evidence of admin standing available without a roster
/// fetch, so they are honoured only where WA Web allows admin action at
/// all (group/newsletter) and never as a substitute for authorship
/// elsewhere.
pub(super) fn authorize<'a>(
    msg: &'a wa::Message,
    info: &MessageInfo,
    sender_alt: Option<&Jid>,
    own: [Option<&Jid>; 2],
) -> Verdict<'a> {
    if !needs_authorization(msg) {
        return Verdict::NotApplicable;
    }
    let target = match normalize_target(msg, info, sender_alt, own) {
        Ok(target) => target,
        Err(reason) => return Verdict::Reject(reason),
    };
    let (kind, author) = (target.kind, &target.author);
    let chat = &info.source.chat;
    let author_is_own = own_is(own, author);

    let admin_attr = matches!(
        info.edit,
        EditAttribute::AdminRevoke | EditAttribute::AdminEdit
    );
    let sender_is_author =
        sender_is(info, sender_alt, author) || (author_is_own && info.source.is_from_me);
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
            || msg
                .protocol_message
                .as_option()
                .and_then(|protocol| protocol.edited_message.as_option())
                .is_some_and(|edited| edited.is_forwarded()))
    {
        return Verdict::Reject(RejectReason::Forwarded);
    }

    Verdict::Accept(target)
}

impl Target<'_> {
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
        // One clock for both kinds, as WA Web: the stanza `t`
        // (`WAWebDBProcessEditProtocolMsgs` compares the protocol
        // msgData's `t`; revoke passes that same `t` as
        // `revokeTimestamp`). It is server-stamped and preserved on
        // offline redelivery, so a delivery gap does not expire a
        // validly authored edit/revoke — while the inner
        // `timestamp_ms` is sender-chosen (WA Web keeps it only as
        // `latestEditSenderTimestampMs` for ordering) and must never
        // move the window. The secret-edit path reads the same stanza
        // time.
        let inside = match self.kind {
            EditRevokeKind::Edit => {
                note_to_self_forever || self.stanza_ts < parent_ts.saturating_add(edit_window_secs)
            }
            EditRevokeKind::Revoke => {
                let window = if chat.is_newsletter() {
                    NEWSLETTER_REVOKE_WINDOW_SECS
                } else {
                    REVOKE_WINDOW_SECS
                };
                self.stanza_ts.saturating_sub(parent_ts) <= window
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
    use crate::send::{build_edit_message, build_revoke_message};

    fn jid(s: &str) -> Jid {
        s.parse().unwrap()
    }

    #[test]
    fn borrowed_identity_matches_non_ad_equality() {
        let mut device = Jid::pn_device("12025550111", 7);
        device.agent = 2;
        let mut interop = device.clone();
        interop.integrator = 19;
        let mut bot = jid("12025550111@bot");
        bot.agent = 1;
        let cases = [
            device,
            interop,
            bot,
            jid("12025550111@bot"),
            Jid::pn("12025550111"),
            Jid::lid("12025550111"),
            Jid::pn("12025550112"),
        ];
        for a in &cases {
            for b in &cases {
                assert_eq!(same_user(a, b), a.to_non_ad() == b.to_non_ad());
            }
        }
    }

    #[tokio::test]
    async fn edit_window_keeps_the_note_to_self_exception_local() {
        use wacore::iq::abprops::web::{
            MESSAGE_EDIT_WINDOW_DURATION_SECONDS, MESSAGE_YOURSELF_EDIT_WINDOW_IS_FOREVER_ENABLED,
        };
        let client = crate::test_utils::create_test_client().await;
        let chat = jid(AUTHOR);
        for (raw, expected) in [("73", 73), ("0", 1200), ("invalid", 1200)] {
            client
                .ab_props
                .apply_props(
                    wacore::store::ab_props::PropsUpdate::Full,
                    [
                        (MESSAGE_EDIT_WINDOW_DURATION_SECONDS.code, raw.into()),
                        (
                            MESSAGE_YOURSELF_EDIT_WINDOW_IS_FOREVER_ENABLED.code,
                            "1".into(),
                        ),
                    ]
                    .into_iter(),
                )
                .await;
            assert_eq!(client.edit_window(&chat, false).await, (expected, false));
            assert_eq!(client.edit_window(&chat, true).await, (expected, true));
        }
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

    // Fixtures go through the send builders, so the key under test is
    // the sender-frame shape a peer actually transmits, not a
    // receiver-frame reconstruction of it.
    fn sender_revoke(to: &str) -> wa::Message {
        build_revoke_message(&jid(to), true, "PARENT".to_owned(), None)
    }

    fn admin_revoke(group: &str, author: &str) -> wa::Message {
        build_revoke_message(
            &jid(group),
            false,
            "PARENT".to_owned(),
            Some(author.to_owned()),
        )
    }

    fn sender_edit(to: &str, participant: Option<&str>) -> wa::Message {
        let mut content = wa::Message::default();
        content.conversation = Some("edited".to_owned());
        build_edit_message(
            &jid(to),
            "PARENT".to_owned(),
            participant.map(str::to_owned),
            Box::new(content),
            1_700_000_000_000,
        )
    }

    const GROUP: &str = "120000000001@g.us";
    const AUTHOR: &str = "5511000000001@s.whatsapp.net";
    const OTHER: &str = "5511000000002@s.whatsapp.net";
    const OWN: &str = "5511000000009@s.whatsapp.net";
    const OWN_LID: &str = "100000000000009@lid";
    const AUTHOR_LID: &str = "100000000000001@lid";

    fn verdict<'a>(msg: &'a wa::Message, info: &MessageInfo) -> Verdict<'a> {
        let own = [jid(OWN), jid(OWN_LID)];
        authorize(
            msg,
            info,
            info.source.sender_alt.as_ref(),
            [Some(&own[0]), Some(&own[1])],
        )
    }

    fn accepted_author(msg: &wa::Message, info: &MessageInfo) -> Jid {
        match verdict(msg, info) {
            Verdict::Accept(target) => target.author,
            Verdict::Reject(reason) => panic!("expected accept, rejected: {reason:?}"),
            Verdict::NotApplicable => panic!("expected accept, not applicable"),
        }
    }

    #[test]
    fn group_sender_revoke_and_edit_authorize_the_actor() {
        // Sender revoke: from_me=true, no participant, remote=group.
        let revoke = sender_revoke(GROUP);
        assert_eq!(
            accepted_author(&revoke, &info(GROUP, AUTHOR, EditAttribute::SenderRevoke)),
            jid(AUTHOR)
        );
        // Group edit names the actor in participant.
        let edit = sender_edit(GROUP, Some(AUTHOR));
        assert_eq!(
            accepted_author(&edit, &info(GROUP, AUTHOR, EditAttribute::MessageEdit)),
            jid(AUTHOR)
        );
        // The same edit stanza from anyone else claims the author's
        // message: participant no longer matches the envelope actor.
        assert!(matches!(
            verdict(&edit, &info(GROUP, OTHER, EditAttribute::MessageEdit)),
            Verdict::Reject(RejectReason::AuthorMismatch)
        ));
        // A receiver/admin-frame key naming the author, sent by a
        // non-author without the admin stamp, is a forgery.
        let forged = admin_revoke(GROUP, AUTHOR);
        assert!(matches!(
            verdict(&forged, &info(GROUP, OTHER, EditAttribute::Empty)),
            Verdict::Reject(RejectReason::AuthorMismatch)
        ));
        // The author sending that same key shape is still the author.
        assert!(matches!(
            verdict(&forged, &info(GROUP, AUTHOR, EditAttribute::SenderRevoke)),
            Verdict::Accept(_)
        ));
    }

    #[test]
    fn admin_revoke_needs_group_or_newsletter_and_matching_stamp() {
        let msg = admin_revoke(GROUP, AUTHOR);
        assert_eq!(
            accepted_author(&msg, &info(GROUP, OTHER, EditAttribute::AdminRevoke)),
            jid(AUTHOR)
        );
        // An admin may revoke our message too: participant names us.
        let ours = admin_revoke(GROUP, OWN);
        assert!(matches!(
            verdict(&ours, &info(GROUP, OTHER, EditAttribute::AdminRevoke)),
            Verdict::Accept(_)
        ));
        // An admin stamp does not authorize the other kind.
        let mut edit = sender_edit(GROUP, Some(AUTHOR));
        edit.protocol_message
            .as_option_mut()
            .unwrap()
            .key
            .as_option_mut()
            .unwrap()
            .from_me = Some(false);
        assert!(matches!(
            verdict(&edit, &info(GROUP, OTHER, EditAttribute::AdminRevoke)),
            Verdict::Reject(_)
        ));
        assert!(matches!(
            verdict(&edit, &info(GROUP, OTHER, EditAttribute::AdminEdit)),
            Verdict::Accept(_)
        ));
        // Admin revoke in a DM is rejected even with the stamp: the key
        // names us as the target author in the actor's frame.
        let dm = build_revoke_message(&jid(OWN), false, "PARENT".to_owned(), None);
        assert!(matches!(
            verdict(&dm, &info(AUTHOR, AUTHOR, EditAttribute::AdminRevoke)),
            Verdict::Reject(RejectReason::AdminOutsideGroupOrNewsletter)
        ));
        // Without the stamp it is a plain author mismatch.
        assert!(matches!(
            verdict(&dm, &info(AUTHOR, AUTHOR, EditAttribute::SenderRevoke)),
            Verdict::Reject(RejectReason::AuthorMismatch)
        ));
    }

    #[test]
    fn group_key_without_participant_names_the_receiver() {
        let msg = build_revoke_message(&jid(GROUP), false, "PARENT".to_owned(), None);
        assert_eq!(
            accepted_author(&msg, &info(GROUP, OTHER, EditAttribute::AdminRevoke)),
            jid(OWN)
        );
        // Without the admin stamp nobody else may revoke our message.
        for edit in [EditAttribute::SenderRevoke, EditAttribute::Empty] {
            assert!(matches!(
                verdict(&msg, &info(GROUP, OTHER, edit)),
                Verdict::Reject(RejectReason::AuthorMismatch)
            ));
        }
        // A participant that does not parse is a malformed key, not a missing one.
        for participant in ["", "not a jid"] {
            assert!(matches!(
                verdict(
                    &admin_revoke(GROUP, participant),
                    &info(GROUP, OTHER, EditAttribute::AdminRevoke)
                ),
                Verdict::Reject(RejectReason::MissingTargetKey)
            ));
        }
        // In our own frame the key names nobody.
        let mut ours = info(GROUP, OWN, EditAttribute::AdminRevoke);
        ours.source.is_from_me = true;
        assert!(matches!(
            verdict(&msg, &ours),
            Verdict::Reject(RejectReason::MissingTargetKey)
        ));
    }

    #[test]
    fn dm_sender_frame_names_the_receiver_and_authorizes_the_peer() {
        // The peer's key names us (remote=OWN); the chat is the peer.
        for msg in [sender_revoke(OWN), sender_edit(OWN, None)] {
            assert_eq!(
                accepted_author(&msg, &info(AUTHOR, AUTHOR, EditAttribute::SenderRevoke)),
                jid(AUTHOR)
            );
        }
        // Our own self-synced action names the peer and authorizes us.
        for msg in [sender_revoke(AUTHOR), sender_edit(AUTHOR, None)] {
            let mut self_info = info(AUTHOR, OWN, EditAttribute::SenderRevoke);
            self_info.source.is_from_me = true;
            assert_eq!(accepted_author(&msg, &self_info), jid(OWN));
        }
        // Note-to-self: chat, sender and remote are all us.
        let mut self_info = info(OWN, OWN, EditAttribute::SenderRevoke);
        self_info.source.is_from_me = true;
        assert!(matches!(
            verdict(&sender_revoke(OWN), &self_info),
            Verdict::Accept(_)
        ));
    }

    #[test]
    fn peer_actions_survive_pn_and_lid_addressing() {
        // LID-addressed DM: chat/sender are the peer's LID, the key
        // names our PN (the spelling the peer addressed).
        let mut lid_info = info(AUTHOR_LID, AUTHOR_LID, EditAttribute::SenderRevoke);
        lid_info.source.sender_alt = Some(jid(AUTHOR));
        assert_eq!(
            accepted_author(&sender_revoke(OWN), &lid_info),
            jid(AUTHOR_LID)
        );
        // PN-addressed DM: the key names our LID instead.
        let mut pn_info = info(AUTHOR, AUTHOR, EditAttribute::SenderRevoke);
        pn_info.source.sender_alt = Some(jid(AUTHOR_LID));
        assert_eq!(
            accepted_author(&sender_edit(OWN_LID, None), &pn_info),
            jid(AUTHOR)
        );
        // Receiver-frame DM key spelling the peer in the alternate
        // family still names this chat.
        let receiver_frame =
            build_revoke_message(&jid(AUTHOR_LID), false, "PARENT".to_owned(), None);
        assert!(matches!(
            verdict(&receiver_frame, &pn_info),
            Verdict::Accept(_)
        ));
        // LID-addressing group edit: participant is the actor's LID
        // while the stanza sender carries the PN (and vice versa).
        let mut group_info = info(GROUP, AUTHOR, EditAttribute::MessageEdit);
        group_info.source.sender_alt = Some(jid(AUTHOR_LID));
        assert_eq!(
            accepted_author(&sender_edit(GROUP, Some(AUTHOR_LID)), &group_info),
            jid(AUTHOR_LID)
        );
        let mut group_lid_info = info(GROUP, AUTHOR_LID, EditAttribute::SenderRevoke);
        group_lid_info.source.sender_alt = Some(jid(AUTHOR));
        assert_eq!(
            accepted_author(&sender_revoke(GROUP), &group_lid_info),
            jid(AUTHOR_LID)
        );
        // Admin revoke naming the author in either family.
        assert!(matches!(
            verdict(
                &admin_revoke(GROUP, AUTHOR_LID),
                &info(GROUP, OTHER, EditAttribute::AdminRevoke)
            ),
            Verdict::Accept(_)
        ));
    }

    #[test]
    fn wrapped_edit_revoke_is_rejected_not_skipped() {
        let wrap = |inner: wa::Message, view_once: bool| {
            let mut wrapper = wa::message::FutureProofMessage::default();
            wrapper.message = waproto::protobuf::MessageField::some(inner);
            let mut msg = wa::Message::default();
            if view_once {
                msg.view_once_message = waproto::protobuf::MessageField::some(wrapper);
            } else {
                msg.ephemeral_message = waproto::protobuf::MessageField::some(wrapper);
            }
            msg
        };
        // Even the author's own wrapped revoke: consumers reading the
        // base message must never see an action this gate skipped.
        for view_once in [false, true] {
            let msg = wrap(sender_revoke(GROUP), view_once);
            assert!(matches!(
                verdict(&msg, &info(GROUP, AUTHOR, EditAttribute::SenderRevoke)),
                Verdict::Reject(RejectReason::Wrapped)
            ));
            let msg = wrap(sender_edit(OWN, None), view_once);
            assert!(matches!(
                verdict(&msg, &info(AUTHOR, AUTHOR, EditAttribute::MessageEdit)),
                Verdict::Reject(RejectReason::Wrapped)
            ));
        }
        // A top-level edit beside a wrapper is the same ambiguity.
        let mut ambiguous = wrap(
            {
                let mut text = wa::Message::default();
                text.conversation = Some("hi".to_owned());
                text
            },
            false,
        );
        ambiguous.protocol_message = sender_revoke(GROUP).protocol_message;
        assert!(matches!(
            verdict(
                &ambiguous,
                &info(GROUP, AUTHOR, EditAttribute::SenderRevoke)
            ),
            Verdict::Reject(RejectReason::Wrapped)
        ));
        // Wrapped ordinary content is not this gate's business.
        let mut text = wa::Message::default();
        text.conversation = Some("hi".to_owned());
        assert!(matches!(
            verdict(
                &wrap(text, false),
                &info(GROUP, AUTHOR, EditAttribute::Empty)
            ),
            Verdict::NotApplicable
        ));
    }

    #[test]
    fn target_chat_mismatch_and_missing_key_reject() {
        let msg = sender_revoke("120000000002@g.us");
        assert!(matches!(
            verdict(&msg, &info(GROUP, AUTHOR, EditAttribute::SenderRevoke)),
            Verdict::Reject(RejectReason::TargetChatMismatch)
        ));
        // A group key naming us instead of the group is not a DM frame.
        assert!(matches!(
            verdict(
                &sender_revoke(OWN),
                &info(GROUP, AUTHOR, EditAttribute::SenderRevoke)
            ),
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
    fn common_messages_never_enter_authorization() {
        // The gate is the only edit/revoke work a common message pays:
        // text, SKDM and secret envelopes are not candidates, while
        // top-level and wrapped edit/revoke are.
        let mut text = wa::Message::default();
        text.conversation = Some("hi".to_owned());
        assert!(!needs_authorization(&text));
        let mut skdm = wa::Message::default();
        skdm.sender_key_distribution_message.get_or_insert_default();
        assert!(!needs_authorization(&skdm));
        let mut secret = wa::Message::default();
        secret.secret_encrypted_message.get_or_insert_default();
        assert!(!needs_authorization(&secret));
        assert!(needs_authorization(&sender_revoke(GROUP)));
        assert!(needs_authorization(&sender_edit(OWN, None)));
        let mut wrapper = wa::message::FutureProofMessage::default();
        wrapper.message = waproto::protobuf::MessageField::some(sender_revoke(GROUP));
        let mut wrapped = wa::Message::default();
        wrapped.ephemeral_message = waproto::protobuf::MessageField::some(wrapper);
        assert!(needs_authorization(&wrapped));
    }

    #[test]
    fn windows_use_stanza_time_and_newsletter_lengths() {
        let parent = 1_700_000_000;
        let edit = sender_edit(OWN, None);
        let Verdict::Accept(target) =
            verdict(&edit, &info(AUTHOR, AUTHOR, EditAttribute::MessageEdit))
        else {
            panic!("author edit must accept");
        };
        // Stanza timestamp is the parent time here; inside 1200s.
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

        let revoke = sender_revoke(OWN);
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
        let newsletter = jid("120000000001@newsletter");
        let boundary = parent - (30 * 86_400 + 12 * 3600);
        assert_eq!(
            target.within_window(&newsletter, Some(boundary), 1200, false),
            Ok(())
        );
        assert_eq!(
            target.within_window(&newsletter, Some(boundary - 1), 1200, false),
            Err(RejectReason::OutsideWindow)
        );
        assert_eq!(
            edit_window_secs(&newsletter, Some(5)),
            NEWSLETTER_EDIT_WINDOW_SECS
        );
        assert_eq!(edit_window_secs(&jid(AUTHOR), Some(0)), 1200);
        assert_eq!(edit_window_secs(&jid(AUTHOR), Some(3600)), 3600);
    }

    #[test]
    fn window_ignores_sender_chosen_inner_timestamp() {
        // Divergent clocks: inner `timestamp_ms` inside the window but
        // stanza `t` outside it must reject (and the reverse must
        // accept — the stanza time survives offline redelivery), for
        // edit and revoke alike, matching the secret-edit path.
        let parent = 1_700_000_000;
        for (mut msg, attr, window) in [
            (sender_edit(OWN, None), EditAttribute::MessageEdit, 1200),
            (
                sender_revoke(OWN),
                EditAttribute::SenderRevoke,
                REVOKE_WINDOW_SECS,
            ),
        ] {
            let protocol = msg.protocol_message.as_option_mut().unwrap();
            protocol.timestamp_ms = Some((parent + 60) * 1000);
            let mut late = info(AUTHOR, AUTHOR, attr.clone());
            late.timestamp = wacore::time::Timestamp::from_secs(parent + window + 60).unwrap();
            let Verdict::Accept(target) = verdict(&msg, &late) else {
                panic!("author action must accept");
            };
            assert_eq!(
                target.within_window(&jid(AUTHOR), Some(parent), 1200, false),
                Err(RejectReason::OutsideWindow)
            );

            msg.protocol_message.as_option_mut().unwrap().timestamp_ms =
                Some((parent + window + 60) * 1000);
            let mut early = info(AUTHOR, AUTHOR, attr);
            early.timestamp = wacore::time::Timestamp::from_secs(parent + 60).unwrap();
            let Verdict::Accept(target) = verdict(&msg, &early) else {
                panic!("author action must accept");
            };
            assert!(
                target
                    .within_window(&jid(AUTHOR), Some(parent), 1200, false)
                    .is_ok()
            );
        }
    }
    #[test]
    fn secret_edit_inner_key_must_name_the_authenticated_target() {
        let envelope = |remote: &str, participant: Option<&str>| {
            let mut proto = wa::Message::default();
            proto.secret_encrypted_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::SecretEncryptedMessage::default();
                proto.target_message_key = waproto::protobuf::MessageField::some({
                    let mut key = wa::MessageKey::default();
                    key.remote_jid = Some(remote.to_owned());
                    key.from_me = Some(true);
                    key.id = Some("PARENT".to_owned());
                    key.participant = participant.map(str::to_owned);
                    key
                });
                proto.enc_payload = Some(vec![1]);
                proto.enc_iv = Some(vec![0; 12]);
                proto.secret_enc_type =
                    Some(wa::message::secret_encrypted_message::SecretEncType::MessageEdit);
                proto
            });
            proto
        };
        let verdict = |env: &wa::Message, inner: &wa::Message, info: &MessageInfo| {
            let own = [jid(OWN), jid(OWN_LID)];
            secret_edit_verdict(
                env,
                inner,
                info,
                info.source.sender_alt.as_ref(),
                [Some(&own[0]), Some(&own[1])],
            )
        };
        let group_env = envelope(GROUP, Some(AUTHOR));
        let group_info = info(GROUP, AUTHOR, EditAttribute::MessageEdit);
        // Legitimate shapes: group participant, DM sender frame naming the
        // receiver, and the author's LID alternate as participant.
        assert!(matches!(
            verdict(&group_env, &sender_edit(GROUP, Some(AUTHOR)), &group_info),
            SecretEditVerdict::Validated
        ));
        assert!(matches!(
            verdict(
                &envelope(OWN, None),
                &sender_edit(OWN, None),
                &info(AUTHOR, AUTHOR, EditAttribute::MessageEdit)
            ),
            SecretEditVerdict::Validated
        ));
        let mut lid_info = info(GROUP, AUTHOR, EditAttribute::MessageEdit);
        lid_info.source.sender_alt = Some(jid(AUTHOR_LID));
        assert!(matches!(
            verdict(&group_env, &sender_edit(GROUP, Some(AUTHOR_LID)), &lid_info),
            SecretEditVerdict::Validated
        ));
        // The editor spends the parent secret on a different message id,
        // a different chat, or another author's message: all divergent,
        // including the admin-frame key normalize alone would accept.
        let mut other_id = sender_edit(GROUP, Some(AUTHOR));
        other_id
            .protocol_message
            .as_option_mut()
            .unwrap()
            .key
            .as_option_mut()
            .unwrap()
            .id = Some("OTHER".to_owned());
        assert!(matches!(
            verdict(&group_env, &other_id, &group_info),
            SecretEditVerdict::Divergent
        ));
        assert!(matches!(
            verdict(
                &group_env,
                &sender_edit("120000000002@g.us", Some(AUTHOR)),
                &group_info
            ),
            SecretEditVerdict::Divergent
        ));
        let mut other_author = sender_edit(GROUP, Some(OTHER));
        other_author
            .protocol_message
            .as_option_mut()
            .unwrap()
            .key
            .as_option_mut()
            .unwrap()
            .from_me = Some(false);
        assert!(matches!(
            verdict(&group_env, &other_author, &group_info),
            SecretEditVerdict::Divergent
        ));
    }
}
