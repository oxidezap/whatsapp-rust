//! Encrypted channel comments (threaded replies under a Community
//! Announcement Group post).
//!
//! Mirrors WA Web `WAWebSendCommentMessageAction`: the comment body is a
//! regular `Message` (extended text), encrypted with the parent post's
//! `messageSecret` under the `"Enc Comment"` use-case, and shipped as a
//! top-level `enc_comment_message` envelope. The comment carries its own
//! fresh `messageSecret` so it can itself receive reactions.
//!
//! Incoming comments are decrypted transparently on the receive path and
//! dispatched as their inner body `Message`; the parent post key surfaces on
//! `InboundMessage::comment_target` (and `MessageContext::comment_target` for
//! a bot handler).

use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Jid, JidExt, Node};
use waproto::whatsapp as wa;

use crate::client::Client;
use crate::send::{SendError, SendOptions, SendRequest, SendResult};

pub struct Comments<'a> {
    client: &'a Client,
}

impl<'a> Comments<'a> {
    pub(crate) fn new(client: &'a Client) -> Self {
        Self { client }
    }

    /// Comment on a Community Announcement Group post with a text body.
    /// Requires the parent's captured `messageSecret` and its author's LID.
    /// The caller must supply a CAG post; a generic message reference does
    /// not attest group subtype.
    pub async fn send_text(
        &self,
        parent: &crate::MessageRef<'_>,
        text: &str,
    ) -> Result<SendResult, SendError> {
        self.send_text_raw(parent.chat(), self.parent_key(parent).await?, text)
            .await
    }

    /// Comment with an arbitrary body, preserving the parent's author scope.
    pub async fn send_message(
        &self,
        parent: &crate::MessageRef<'_>,
        body: wa::Message,
    ) -> Result<SendResult, SendError> {
        self.send_message_raw(parent.chat(), self.parent_key(parent).await?, body)
            .await
    }

    async fn parent_key(
        &self,
        parent: &crate::MessageRef<'_>,
    ) -> Result<wa::MessageKey, SendError> {
        parent.require_chat_operation()?;
        if !parent.chat().is_group() {
            return Err(crate::MessageRefError::UnsupportedOrigin.into());
        }
        // MessageRef carries no CAG subtype proof. Do not introduce metadata
        // queries/fallbacks into the captured-secret comment path to obtain one.
        self.client.message_ref_addon_key(parent).await
    }

    /// Explicit raw chat/key interop. `parent_key.participant` is the post
    /// author used for secret resolution and decryption, not the commenter.
    pub async fn send_text_raw(
        &self,
        chat: impl Into<Jid>,
        parent_key: wa::MessageKey,
        text: &str,
    ) -> Result<SendResult, SendError> {
        let chat = &chat.into();
        // WA Web encryptExtendedTextComment: the body is an extendedTextMessage.
        let body = {
            let mut proto = wa::Message::default();
            proto.extended_text_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::ExtendedTextMessage::default();
                proto.text = Some(text.to_string());
                proto
            });
            proto
        };
        self.send_message_raw(chat, parent_key, body).await
    }

    /// Explicit raw chat/key interop with an arbitrary comment body.
    pub async fn send_message_raw(
        &self,
        chat: impl Into<Jid>,
        mut parent_key: wa::MessageKey,
        body: wa::Message,
    ) -> Result<SendResult, SendError> {
        let chat = &chat.into();
        let client = self.client;
        let (author, secret) = client
            .resolve_outgoing_addon_parent(chat, &parent_key)
            .await?;
        let parent_id = parent_key.id.clone().ok_or_else(|| {
            SendError::InvalidRequest(crate::error::InvalidSendRequest::MissingKeyField(
                crate::error::KeyField::MessageId,
            ))
        })?;
        // WA Web comments are authored under the LID identity
        // (getMeLidUserOrThrow); fall back to PN only when no LID is known.
        let commenter = client
            .lid()
            .or_else(|| client.pn())
            .map(|j| j.to_non_ad())
            .ok_or(SendError::NotLoggedIn)?;

        let (enc_payload, iv) = wacore::comment::encrypt_comment_with_secret(
            &body,
            &secret,
            &parent_id,
            &author.to_non_ad_string(),
            &commenter.to_non_ad_string(),
        )?;

        // Receivers resolve the parent author from the envelope key, so it
        // must carry the same identity the HKDF was derived with.
        if parent_key.participant.is_none() {
            parent_key.participant = Some(author.to_non_ad_string());
        }
        let thread_meta = client.comment_thread_meta(&parent_key).await?;

        // Fresh secret so the comment can itself receive encrypted add-ons.
        let comment_secret = super::creation::generate_message_secret().into_bytes();

        let message = {
            let mut proto = wa::Message::default();
            proto.enc_comment_message = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::EncCommentMessage::default();
                proto.target_message_key = waproto::protobuf::MessageField::some(parent_key);
                proto.enc_payload = Some(enc_payload);
                proto.enc_iv = Some(iv.to_vec());
                proto
            });
            proto.message_context_info = waproto::protobuf::MessageField::some({
                let mut proto = wa::MessageContextInfo::default();
                proto.message_secret = Some(comment_secret.to_vec());
                proto
            });
            proto
        };
        let sent_at = crate::send::SendInstant::from_runtime(&client.runtime);
        let options = SendOptions::default().with_extra_stanza_nodes(vec![thread_meta]);
        let result = client
            .send(SendRequest::new(chat, message).with_options(options))
            .await?;

        // The send path only persists reporting-token secrets, so store the
        // comment's own secret here or we could never decrypt add-ons
        // targeting our own comment.
        client
            .persist_outbound_msg_secret(
                chat,
                &commenter,
                result.message_id.as_str(),
                &comment_secret,
                wacore::msg_secret::RetentionClass::Text,
                sent_at,
            )
            .await;
        Ok(result)
    }
}

impl Client {
    pub fn comments(&self) -> Comments<'_> {
        Comments::new(self)
    }

    /// The receiver uses the stanza metadata to find the post before
    /// decrypting the comment. WAWebSendMsgMetaNode takes the thread author's
    /// LID even if the encrypted target key still names the original PN.
    pub(crate) async fn comment_thread_meta(
        &self,
        target: &wa::MessageKey,
    ) -> Result<Node, SendError> {
        // Empty and malformed are different refusals from absent: keep
        // them apart so the caller fixes the field it actually sent.
        let id = match target.id.as_deref() {
            Some(id) if !id.is_empty() => id,
            Some(_) => {
                return Err(SendError::InvalidRequest(
                    crate::error::InvalidSendRequest::EmptyField(
                        crate::error::EmptyField::MessageId,
                    ),
                ));
            }
            None => {
                return Err(SendError::InvalidRequest(
                    crate::error::InvalidSendRequest::MissingKeyField(
                        crate::error::KeyField::MessageId,
                    ),
                ));
            }
        };
        let author = match target.participant.as_deref() {
            Some(participant) => match participant.parse::<Jid>() {
                Ok(participant) => participant.to_non_ad(),
                Err(_) => {
                    return Err(SendError::InvalidRequest(
                        crate::error::InvalidSendRequest::InvalidKeyFieldValue {
                            field: crate::error::KeyField::Author,
                            value: participant.to_owned(),
                        },
                    ));
                }
            },
            None => {
                return Err(SendError::InvalidRequest(
                    crate::error::InvalidSendRequest::MissingKeyField(
                        crate::error::KeyField::Author,
                    ),
                ));
            }
        };
        let lid = if author.is_lid() {
            Some(author)
        } else if self.pn().is_some_and(|own| own.to_non_ad() == author) {
            self.lid().map(|own| own.to_non_ad())
        } else {
            self.get_lid_pn_entry(&author)
                .await?
                .map(|entry| Jid::lid_device(entry.lid.as_ref(), 0))
        };
        let lid = lid.ok_or_else(|| {
            SendError::InvalidRequest(crate::error::InvalidSendRequest::MissingMaterial(
                crate::error::MissingMaterial::AuthorLid,
            ))
        })?;
        Ok(NodeBuilder::new("meta")
            .attr("thread_msg_id", id)
            .attr("thread_msg_sender_jid", lid)
            .build())
    }
}
