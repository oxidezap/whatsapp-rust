//! Poll creation, voting, and vote decryption.

use std::collections::HashMap;

use thiserror::Error;
use wacore::poll;
use wacore_binary::{Jid, JidExt};
use waproto::whatsapp as wa;

use crate::client::Client;
use crate::send::{SendError, SendResult};

pub use wacore::poll::PollVoteCiphertext;

super::creation::creation_types!(CreatedPoll, PollRef, poll_ref);

/// Errors from poll operations (creation, voting, and vote decryption).
#[derive(Error)]
#[non_exhaustive]
pub enum PollError {
    /// Sending the poll/vote stanza failed (embeds the send path error).
    #[error("{0}")]
    Send(#[from] SendError),
    /// The poll definition is invalid (option count, duplicate names, bad
    /// quiz index, selectable count out of range).
    #[error("invalid poll: {0}")]
    InvalidPoll(String),
    #[error("{0}")]
    InvalidSecret(#[from] crate::InvalidMessageSecret),
    #[error("{0}")]
    Reference(#[from] crate::MessageRefError),
    /// The client is not logged in, so the voter identity can't be resolved.
    #[error("client is not logged in")]
    NotLoggedIn,
    /// Vote decryption/encryption (HKDF/GCM) failed.
    #[error("poll vote crypto failed: {0}")]
    Crypto(#[source] poll::PollVoteError),
}

impl std::fmt::Debug for PollError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

#[derive(Debug, Clone)]
pub struct PollOptionResult {
    pub name: String,
    pub voters: Vec<String>,
}

pub struct Polls<'a> {
    client: &'a Client,
}

impl<'a> Polls<'a> {
    pub(crate) fn new(client: &'a Client) -> Self {
        Self { client }
    }

    /// Create an E2E poll. Use the returned `poll_ref()` for voting or
    /// `secret()` for explicit crypto/persistence interop.
    /// For plaintext channel polls, use [`super::Newsletter::send_poll`].
    ///
    /// ```no_run
    /// # use whatsapp_rust::{Client, Jid};
    /// # async fn example(client: &Client, chat: &Jid) -> Result<(), Box<dyn std::error::Error>> {
    /// let options = ["Yes".to_owned(), "No".to_owned()];
    /// let created = client.polls().create(chat, "Question", &options, 1).await?;
    /// let target = created.poll_ref()?;
    /// client.polls().vote(&target, &["Yes".to_owned()]).await?;
    /// // Do not log created.send_result(): its protobuf contains the secret.
    /// # Ok(()) }
    /// ```
    pub async fn create(
        &self,
        to: impl Into<Jid>,
        name: &str,
        options: &[String],
        selectable_count: u32,
    ) -> Result<CreatedPoll, PollError> {
        let to = &to.into();
        self.create_inner(to, name, options, selectable_count, None)
            .await
    }

    /// Create a quiz poll: a single-select poll with exactly one correct option.
    ///
    /// `correct_index` is the 0-based index into `options` of the right answer.
    /// Quizzes are inherently single-select (WA Web forces `selectableOptionsCount=1`),
    /// so the count is fixed at 1. Returns [`CreatedPoll`]; use its `poll_ref()`
    /// for voting or [`CreatedPoll::secret`] for explicit decryption interop.
    pub async fn create_quiz(
        &self,
        to: impl Into<Jid>,
        name: &str,
        options: &[String],
        correct_index: usize,
    ) -> Result<CreatedPoll, PollError> {
        let to = &to.into();
        self.create_inner(to, name, options, 1, Some(correct_index))
            .await
    }

    async fn create_inner(
        &self,
        to: &Jid,
        name: &str,
        options: &[String],
        selectable_count: u32,
        correct_index: Option<usize>,
    ) -> Result<CreatedPoll, PollError> {
        let mut message = build_poll_message(name, options, selectable_count, correct_index)?;

        // WA Web generates a 32-byte random secret at poll creation time
        // (SendPollCreationMsgAction.js:158). Voters need this to derive their encryption key.
        let message_secret = super::creation::generate_message_secret();

        message.message_context_info = waproto::protobuf::MessageField::some({
            let mut proto = wa::MessageContextInfo::default();
            proto.message_secret = Some(message_secret.as_bytes().to_vec());
            proto
        });

        let (result, creator) = self.client.send_creation_message(to, message).await?;
        Ok(CreatedPoll::new(result, creator, message_secret))
    }

    /// Vote using one reference carrying the creation's addressing and secret.
    pub async fn vote(
        &self,
        target: &PollRef<'_>,
        option_names: &[String],
    ) -> Result<SendResult, PollError> {
        let chat_jid = target.message().chat();
        let poll_msg_id = target.message().id().as_str();
        let poll_creator_jid = target.creator();
        let message_secret = target.secret().as_bytes();
        let my_jid = self.client.pn().ok_or(PollError::NotLoggedIn)?;
        let my_base = my_jid.to_non_ad();

        let voter_jid = self
            .resolve_voter_jid(poll_creator_jid, &my_base, poll_msg_id)
            .await;
        let voter_jid_str = voter_jid.to_string();
        let creator_jid_str = poll_creator_jid.to_non_ad_string();

        let selected_hashes: Vec<Vec<u8>> = option_names
            .iter()
            .map(|name| poll::compute_option_hash(name).as_bytes().to_vec())
            .collect();

        let (enc_payload, iv) = poll::encrypt_poll_vote_with_secret(
            &selected_hashes,
            message_secret,
            poll_msg_id,
            &creator_jid_str,
            &voter_jid_str,
        )
        .map_err(PollError::Crypto)?;

        let from_me = target.message().from_me();

        let poll_update = {
            let mut proto = wa::message::PollUpdateMessage::default();
            proto.poll_creation_message_key = waproto::protobuf::MessageField::some({
                let mut proto = wa::MessageKey::default();
                proto.remote_jid = Some(chat_jid.to_string());
                proto.from_me = Some(from_me);
                proto.id = Some(poll_msg_id.to_string());
                proto.participant = if chat_jid.is_group() {
                    // Addressing belongs to the message reference; the exact
                    // captured creator above remains the crypto namespace.
                    Some(
                        target
                            .message()
                            .sender()
                            .unwrap_or(poll_creator_jid)
                            .to_string(),
                    )
                } else {
                    None
                };
                proto
            });
            proto.vote = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::PollEncValue::default();
                proto.enc_payload = Some(enc_payload);
                proto.enc_iv = Some(iv.to_vec());
                proto
            }); // WA Web's GeneratePollVoteMessageProto never sets metadata; a Some(empty)
            // submessage emits a stray `1A 00` (tag 3) on the wire. Omit it.

            proto.metadata = waproto::protobuf::MessageField::none();
            proto.sender_timestamp_ms = Some(self.client.runtime.wall_time_millis());
            proto
        };

        let message = {
            let mut proto = wa::Message::default();
            proto.poll_update_message = waproto::protobuf::MessageField::some(poll_update);
            proto
        };

        Ok(self.client.send_message(chat_jid, message).await?)
    }

    /// Explicit raw addressing interop. Validates the secret and message ID
    /// before encryption. Prefer `vote` for metadata from received/created polls.
    pub async fn vote_raw(
        &self,
        chat_jid: impl Into<Jid>,
        poll_msg_id: &str,
        poll_creator_jid: &Jid,
        message_secret: &crate::MessageSecret,
        option_names: &[String],
    ) -> Result<SendResult, PollError> {
        let chat = chat_jid.into();
        let secret = *message_secret;
        let own = self.client.pn().ok_or(PollError::NotLoggedIn)?.to_non_ad();
        let message = crate::MessageRef::new(
            &chat,
            crate::MessageId::new(poll_msg_id)?,
            Some(poll_creator_jid),
            own.is_same_user_as(poll_creator_jid)
                || self
                    .client
                    .lid()
                    .is_some_and(|lid| lid.is_same_user_as(poll_creator_jid)),
        )?;
        self.vote(
            &PollRef::new(message, poll_creator_jid, &secret)?,
            option_names,
        )
        .await
    }

    /// Decrypt with the same creation reference used by [`Self::vote`].
    /// Creator/voter PN/LID aliases use the same resolution as [`Self::decrypt_vote_raw`].
    ///
    /// ```no_run
    /// # use whatsapp_rust::{Client, Jid, PollRef, PollVoteCiphertext, PollError};
    /// # async fn decrypt(client: &Client, target: &PollRef<'_>, voter: &Jid,
    /// #     ciphertext: PollVoteCiphertext<'_>) -> Result<(), PollError> {
    /// let option_hashes = client.polls().decrypt_vote(ciphertext, target, voter).await?;
    /// # Ok(()) }
    /// ```
    pub async fn decrypt_vote(
        &self,
        ciphertext: PollVoteCiphertext<'_>,
        target: &PollRef<'_>,
        voter_jid: &Jid,
    ) -> Result<Vec<Vec<u8>>, PollError> {
        self.decrypt_vote_raw(
            ciphertext,
            target.secret().as_bytes(),
            target.message().id().as_str(),
            target.creator(),
            voter_jid,
        )
        .await
    }

    /// The voter (self) JID keys the vote's HKDF/AAD, so it must use the poll
    /// creator's namespace, else the host derives a different key. Own LID for
    /// LID-addressed polls, own PN otherwise, falling back to PN when our LID
    /// isn't known yet. Matches WA Web `WAWebAddonEncryption`.
    async fn resolve_voter_jid(
        &self,
        poll_creator_jid: &Jid,
        own_pn: &Jid,
        poll_msg_id: &str,
    ) -> Jid {
        if !poll_creator_jid.is_lid() {
            return own_pn.clone();
        }
        match self.client.lid() {
            Some(lid) => lid.to_non_ad(),
            None => {
                log::warn!(
                    "Poll {poll_msg_id} is LID-addressed but own LID is unknown; \
                     falling back to PN voter (host may fail to decrypt)"
                );
                own_pn.clone()
            }
        }
    }

    /// Explicit byte/ID interoperability for selected option hashes (32 bytes each).
    /// Prefer [`Self::decrypt_vote`] when a [`PollRef`] is available.
    /// Tries known creator and voter
    /// aliases independently, so votes authored across the LID migration open
    /// even when the two supplied identities use different namespaces.
    pub async fn decrypt_vote_raw(
        &self,
        ciphertext: PollVoteCiphertext<'_>,
        message_secret: &crate::MessageSecret,
        poll_msg_id: &str,
        poll_creator_jid: &Jid,
        voter_jid: &Jid,
    ) -> Result<Vec<Vec<u8>>, PollError> {
        let creator = poll_creator_jid.to_non_ad();
        let voter = voter_jid.to_non_ad();
        let creator_str = creator.to_string();
        let voter_str = voter.to_string();

        let creator_alt = self.swapped_user(&creator).await;
        let voter_alt = self.swapped_user(&voter).await;
        Self::decrypt_with_known_aliases(
            ciphertext,
            message_secret,
            poll_msg_id,
            poll::PollVoteAddressing {
                poll_creator_jid: &creator_str,
                voter_jid: &voter_str,
            },
            creator_alt.as_deref(),
            voter_alt.as_deref(),
        )
        .map_err(PollError::Crypto)
    }

    /// Non-AD LID/PN counterpart of a user JID, or `None` when unmapped.
    async fn swapped_user(&self, jid: &Jid) -> Option<String> {
        self.client
            .swap_pn_lid_namespace(jid)
            .await
            .map(|j| j.to_non_ad_string())
    }

    /// Creator and voter aliases must be varied independently. Swapping both
    /// halves of a mixed PN/LID input misses both homogeneous pairs tried by
    /// WA Web's decryptAddOn. Keep the original pair first for compatibility,
    /// then try each distinct combination of aliases already known locally.
    fn decrypt_with_known_aliases(
        ciphertext: PollVoteCiphertext<'_>,
        message_secret: &crate::MessageSecret,
        poll_msg_id: &str,
        primary: poll::PollVoteAddressing<'_>,
        creator_alt: Option<&str>,
        voter_alt: Option<&str>,
    ) -> Result<Vec<Vec<u8>>, poll::PollVoteError> {
        let creators = [
            Some(primary.poll_creator_jid),
            creator_alt.filter(|jid| *jid != primary.poll_creator_jid),
        ];
        let voters = [
            Some(primary.voter_jid),
            voter_alt.filter(|jid| *jid != primary.voter_jid),
        ];
        let mut last_error = match poll::decrypt_poll_vote_with_secret(
            ciphertext,
            message_secret,
            poll_msg_id,
            primary.poll_creator_jid,
            primary.voter_jid,
        ) {
            Ok(hashes) => return Ok(hashes),
            Err(error) => error,
        };
        for creator in creators.into_iter().flatten() {
            for voter in voters.into_iter().flatten() {
                if creator == primary.poll_creator_jid && voter == primary.voter_jid {
                    continue;
                }
                match poll::decrypt_poll_vote_with_secret(
                    ciphertext,
                    message_secret,
                    poll_msg_id,
                    creator,
                    voter,
                ) {
                    Ok(hashes) => return Ok(hashes),
                    Err(error) => last_error = error,
                }
            }
        }
        Err(last_error)
    }

    /// Decrypts each vote and tallies per-option results.
    /// Later votes from the same voter replace earlier ones (last-vote-wins).
    /// `votes` should be ordered oldest-first.
    ///
    /// Dedupes voters by their canonical (LID-preferred) identity so a voter who
    /// re-votes under the other namespace after migrating replaces, rather than
    /// duplicates, their earlier vote.
    pub async fn aggregate_votes(
        &self,
        poll_options: &[String],
        votes: &[(&Jid, PollVoteCiphertext<'_>)],
        message_secret: &crate::MessageSecret,
        poll_msg_id: &str,
        poll_creator_jid: &Jid,
    ) -> Result<Vec<PollOptionResult>, PollError> {
        let option_hashes: Vec<(wacore::types::byte_roles::PollOptionHash, &str)> = poll_options
            .iter()
            .map(|name| (poll::compute_option_hash(name), name.as_str()))
            .collect();

        // Creator addressing is constant across voters; resolve its counterpart once.
        let creator = poll_creator_jid.to_non_ad();
        let creator_str = creator.to_string();
        let creator_alt = self.swapped_user(&creator).await;

        // Keyed by canonical (LID-preferred) identity. The optional display JID
        // is only stored when it differs from the key. Last-vote-wins.
        let mut latest_votes: HashMap<String, (Option<String>, Vec<usize>)> =
            HashMap::with_capacity(votes.len());
        // Reusable per-option generation marker so a ballot repeating the same
        // option hash cannot inflate vote counts or allocate past `poll_options.len()`.
        let mut seen_option_gen = vec![0usize; option_hashes.len()];
        for (vote_idx, (voter_jid, ciphertext)) in votes.iter().enumerate() {
            let voter = voter_jid.to_non_ad();
            let voter_str = voter.to_string();
            let voter_alt = self.swapped_user(&voter).await;
            let canonical_voter = if voter.is_lid() {
                voter_str.clone()
            } else {
                voter_alt.clone().unwrap_or_else(|| voter_str.clone())
            };
            match Self::decrypt_with_known_aliases(
                *ciphertext,
                message_secret,
                poll_msg_id,
                poll::PollVoteAddressing {
                    poll_creator_jid: &creator_str,
                    voter_jid: &voter_str,
                },
                creator_alt.as_deref(),
                voter_alt.as_deref(),
            ) {
                Ok(hashes) => {
                    let display_jid = if voter.is_lid() {
                        None
                    } else if voter_alt.is_some() {
                        Some(voter_str)
                    } else {
                        None
                    };
                    let vote_gen = vote_idx + 1;
                    let mut selected_indices = Vec::new();
                    for hash in &hashes {
                        if let Ok(arr) = <[u8; 32]>::try_from(hash.as_slice())
                            && let Some(idx) = option_hashes
                                .iter()
                                .position(|(oh, _)| oh.as_bytes() == &arr)
                            && seen_option_gen[idx] != vote_gen
                        {
                            seen_option_gen[idx] = vote_gen;
                            selected_indices.push(idx);
                        }
                    }
                    if selected_indices.is_empty() {
                        latest_votes.remove(canonical_voter.as_str());
                    } else {
                        latest_votes.insert(canonical_voter, (display_jid, selected_indices));
                    }
                }
                Err(e) => {
                    log::warn!("Failed to decrypt vote from {voter_jid}: {e}");
                }
            }
        }

        let mut results: Vec<PollOptionResult> = poll_options
            .iter()
            .map(|name| PollOptionResult {
                name: name.clone(),
                voters: Vec::new(),
            })
            .collect();

        for (canonical_jid, (display_jid, selected_indices)) in latest_votes {
            let display_jid = display_jid.unwrap_or(canonical_jid);
            if let Some((last_idx, prefix_indices)) = selected_indices.split_last() {
                for idx in prefix_indices {
                    results[*idx].voters.push(display_jid.clone());
                }
                results[*last_idx].voters.push(display_jid);
            }
        }

        Ok(results)
    }
}

impl Client {
    pub fn polls(&self) -> Polls<'_> {
        Polls::new(self)
    }
}

/// Build the content shared by E2E creation and plaintext channel publication.
/// The caller owns the transport-specific message secret.
fn build_poll_message(
    name: &str,
    options: &[String],
    selectable_count: u32,
    correct_index: Option<usize>,
) -> Result<wa::Message, PollError> {
    let poll = build_poll_creation_message(name, options, selectable_count, correct_index)?;
    Ok(wrap_poll_message(poll))
}

pub(crate) fn build_newsletter_poll_message(
    name: &str,
    options: &[String],
    selectable_count: u32,
) -> Result<wa::Message, PollError> {
    if selectable_count > 1 {
        return Err(PollError::InvalidPoll(
            "channel polls require selectable_count 0 (multiple answers) or 1 (single answer)"
                .into(),
        ));
    }
    if name.trim().is_empty() || options.iter().any(|option| option.trim().is_empty()) {
        return Err(PollError::InvalidPoll(
            "channel poll questions and options cannot be blank".into(),
        ));
    }
    // Reuse the E2E builder's definition checks without changing its count contract.
    let mut poll = build_poll_creation_message(name, options, 1, None)?;
    poll.selectable_options_count = Some(selectable_count);
    Ok(wrap_poll_message(poll))
}

fn wrap_poll_message(poll: wa::message::PollCreationMessage) -> wa::Message {
    // WA Web uses v3 for single-select text polls and v1 for multi-select.
    let mut message = wa::Message::default();
    if poll.selectable_options_count == Some(1) {
        message.poll_creation_message_v3 = waproto::protobuf::MessageField::some(poll);
    } else {
        message.poll_creation_message = waproto::protobuf::MessageField::some(poll);
    }
    message
}

/// Validate inputs and build a `PollCreationMessage`. A `Some(correct_index)`
/// produces a QUIZ; `None` produces a regular poll. Mirrors WA Web's
/// `GeneratePollCreationMessageProto` + `validatePollCreationMessage`, which require
/// `correctAnswer` iff `pollType == QUIZ`, with the chosen option carrying BOTH its
/// name and hash (even for text polls).
fn build_poll_creation_message(
    name: &str,
    options: &[String],
    selectable_count: u32,
    correct_index: Option<usize>,
) -> Result<wa::message::PollCreationMessage, PollError> {
    if options.len() < 2 {
        return Err(PollError::InvalidPoll(
            "poll must have at least 2 options".into(),
        ));
    }
    if options.len() > 12 {
        return Err(PollError::InvalidPoll(
            "polls can have a maximum of 12 options".into(),
        ));
    }
    if selectable_count < 1 || selectable_count > options.len() as u32 {
        return Err(PollError::InvalidPoll(format!(
            "selectable_count must be between 1 and {} (got {selectable_count})",
            options.len()
        )));
    }

    // Duplicate names would produce identical SHA-256 hashes, making votes indistinguishable
    let mut seen = std::collections::HashSet::new();
    for opt in options {
        if !seen.insert(opt) {
            return Err(PollError::InvalidPoll(format!(
                "duplicate option name: {opt}"
            )));
        }
    }

    let (poll_type, correct_answer) = match correct_index {
        Some(idx) => {
            let correct = options.get(idx).ok_or_else(|| {
                PollError::InvalidPoll(format!(
                    "correct_index {idx} out of range (poll has {} options)",
                    options.len()
                ))
            })?;
            let answer = {
                let mut proto_ = wa::message::poll_creation_message::Option::default();
                proto_.option_name = Some(correct.clone()); // optionHash is the lowercase hex of SHA-256(name), matching WA Web's
                // createOptionHashHexFromString (the proto field is a string, not bytes).

                proto_.option_hash = Some(hex::encode(poll::compute_option_hash(correct)));
                proto_
            };
            (
                Some(wa::message::PollType::QUIZ),
                waproto::protobuf::MessageField::some(answer),
            )
        }
        None => (None, waproto::protobuf::MessageField::none()),
    };

    let poll_options: Vec<wa::message::poll_creation_message::Option> = options
        .iter()
        .map(|name| {
            let mut proto = wa::message::poll_creation_message::Option::default();
            proto.option_name = Some(name.clone());
            proto.option_hash = None;
            proto
        })
        .collect();

    Ok({
        let mut proto = wa::message::PollCreationMessage::default();
        proto.enc_key = None;
        proto.name = Some(name.to_string());
        proto.options = poll_options;
        proto.selectable_options_count = Some(selectable_count);
        proto.context_info = waproto::protobuf::MessageField::none(); // WA Web's GeneratePollCreationMessageProto always sets pollContentType
        // (TEXT=1 for a normal poll); omitting it drops a field the real client
        // always emits.

        proto.poll_content_type = Some(wa::message::PollContentType::TEXT);
        proto.poll_type = poll_type;
        proto.correct_answer = correct_answer;
        proto
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lid_pn_cache::LearningSource;
    use crate::store::commands::DeviceCommand;
    use crate::test_utils::create_test_client;
    use std::sync::Arc;

    // poll/quiz message construction (build_poll_creation_message)

    #[test]
    fn regular_poll_has_no_quiz_fields() {
        let options = vec!["A".to_string(), "B".to_string(), "C".to_string()];
        let msg = build_poll_creation_message("Q?", &options, 2, None).unwrap();
        assert_eq!(msg.poll_type, None);
        assert!(msg.correct_answer.is_unset());
        assert_eq!(msg.selectable_options_count, Some(2));
        assert_eq!(
            msg.poll_content_type,
            Some(wa::message::PollContentType::TEXT)
        );
        assert_eq!(msg.options.len(), 3);
        assert!(msg.options.iter().all(|o| o.option_hash.is_none()));
    }

    #[test]
    fn quiz_sets_poll_type_and_correct_answer() {
        let options = vec!["A".to_string(), "B".to_string(), "C".to_string()];
        let msg = build_poll_creation_message("Q?", &options, 1, Some(1)).unwrap();
        assert_eq!(msg.poll_type, Some(wa::message::PollType::QUIZ));
        let answer = msg
            .correct_answer
            .as_option()
            .expect("quiz must carry a correct answer");
        // WA Web sets BOTH name and hash on the chosen option, even for text polls;
        // the hash is the lowercase hex of SHA-256(name).
        assert_eq!(answer.option_name.as_deref(), Some("B"));
        let expected_hash = hex::encode(poll::compute_option_hash("B"));
        assert_eq!(answer.option_hash.as_deref(), Some(expected_hash.as_str()));
    }

    #[test]
    fn quiz_rejects_out_of_range_correct_index() {
        let options = vec!["A".to_string(), "B".to_string()];
        assert!(build_poll_creation_message("Q?", &options, 1, Some(5)).is_err());
    }

    // encrypt-side voter selection (resolve_voter_jid)

    #[tokio::test]
    async fn voter_is_pn_when_poll_creator_is_pn() {
        let client: Arc<Client> = create_test_client().await;
        let own_pn = Jid::pn("5511999999999");
        let creator = Jid::pn("5511777777777");

        let voter = client
            .polls()
            .resolve_voter_jid(&creator, &own_pn, "POLLID")
            .await;
        assert_eq!(voter, own_pn);
    }

    #[tokio::test]
    async fn voter_is_own_lid_when_poll_creator_is_lid() {
        let client: Arc<Client> = create_test_client().await;
        let own_lid: Jid = "888000888000888:3@lid".parse().unwrap();
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(own_lid.clone())))
            .await;

        let own_pn = Jid::pn("5511999999999");
        let creator = Jid::lid("111000111000111");

        let voter = client
            .polls()
            .resolve_voter_jid(&creator, &own_pn, "POLLID")
            .await;
        assert!(voter.is_lid(), "voter must be LID-addressed in a LID poll");
        assert_eq!(voter.user, own_lid.user);
        assert_eq!(voter, own_lid.to_non_ad());
    }

    #[tokio::test]
    async fn voter_falls_back_to_pn_when_own_lid_unknown() {
        let client: Arc<Client> = create_test_client().await;
        // No SetLid, so lid() is None.
        let own_pn = Jid::pn("5511999999999");
        let creator = Jid::lid("111000111000111");

        let voter = client
            .polls()
            .resolve_voter_jid(&creator, &own_pn, "POLLID")
            .await;
        assert_eq!(voter, own_pn);
    }

    // decrypt-side LID/PN fallback

    /// A vote encrypted under the PN pair must still decrypt when the consumer
    /// only knows the LID JIDs, via the namespace-swap fallback.
    #[tokio::test]
    async fn decrypt_vote_recovers_when_fed_lid_but_encrypted_under_pn() {
        let client: Arc<Client> = create_test_client().await;
        let secret = crate::MessageSecret::from_bytes([0x21u8; 32]);
        let stanza_id = "3EB0POLLVOTE";

        let creator_pn = "5511777777777";
        let creator_lid = "111000111000111";
        let voter_pn = "5511888888888";
        let voter_lid = "222000222000222";

        client
            .add_lid_pn_mapping(creator_lid, creator_pn, LearningSource::Usync)
            .await
            .unwrap();
        client
            .add_lid_pn_mapping(voter_lid, voter_pn, LearningSource::Usync)
            .await
            .unwrap();

        let hashes = vec![poll::compute_option_hash("Yes").as_bytes().to_vec()];
        let (enc, iv) = poll::encrypt_poll_vote_with_secret(
            &hashes,
            &secret,
            stanza_id,
            &Jid::pn(creator_pn).to_string(),
            &Jid::pn(voter_pn).to_string(),
        )
        .unwrap();

        // Consumer feeds LID JIDs; primary (LID) fails, fallback swaps to PN.
        let out = client
            .polls()
            .decrypt_vote_raw(
                PollVoteCiphertext {
                    enc_payload: &enc,
                    enc_iv: &iv,
                },
                &secret,
                stanza_id,
                &Jid::lid(creator_lid),
                &Jid::lid(voter_lid),
            )
            .await
            .expect("fallback should rescue the PN-encrypted vote");
        assert_eq!(out, hashes);
    }

    /// Without a known mapping there is no fallback pair, so a LID-fed decrypt
    /// of a PN-encrypted vote must fail rather than silently mis-decrypt.
    #[tokio::test]
    async fn decrypt_vote_fails_without_mapping() {
        let client: Arc<Client> = create_test_client().await;
        let secret = crate::MessageSecret::from_bytes([0x21u8; 32]);
        let stanza_id = "3EB0POLLVOTE";

        let (enc, iv) = poll::encrypt_poll_vote_with_secret(
            &[poll::compute_option_hash("Yes").as_bytes().to_vec()],
            &secret,
            stanza_id,
            &Jid::pn("5511777777777").to_string(),
            &Jid::pn("5511888888888").to_string(),
        )
        .unwrap();

        let res = client
            .polls()
            .decrypt_vote_raw(
                PollVoteCiphertext {
                    enc_payload: &enc,
                    enc_iv: &iv,
                },
                &secret,
                stanza_id,
                &Jid::lid("111000111000111"),
                &Jid::lid("222000222000222"),
            )
            .await;
        assert!(res.is_err(), "no mapping → no fallback → must not decrypt");
    }

    #[tokio::test]
    async fn known_identity_pairs_decrypt_and_tally_across_namespaces() {
        let client = create_test_client().await;
        client
            .add_lid_pn_mapping("10001", "1001", LearningSource::Usync)
            .await
            .unwrap();
        client
            .add_lid_pn_mapping("20002", "2002", LearningSource::Usync)
            .await
            .unwrap();
        let creators = [Jid::pn("1001"), Jid::lid("10001")];
        let voters = [Jid::pn("2002"), Jid::lid("20002")];
        let secret = crate::MessageSecret::from_bytes([0x62; 32]);
        let options = vec!["Yes".to_owned(), "No".to_owned()];
        let hashes = vec![poll::compute_option_hash("Yes").as_bytes().to_vec()];

        // The two identities migrate independently. Include mixed historical
        // ciphertexts as well as WA Web's preferred homogeneous pairs.
        for encrypted_creator in &creators {
            for encrypted_voter in &voters {
                let (enc, iv) = poll::encrypt_poll_vote_with_secret(
                    &hashes,
                    &secret,
                    "P1-MATRIX",
                    &encrypted_creator.to_string(),
                    &encrypted_voter.to_string(),
                )
                .unwrap();
                let ciphertext = PollVoteCiphertext {
                    enc_payload: &enc,
                    enc_iv: &iv,
                };
                for supplied_creator in &creators {
                    for supplied_voter in &voters {
                        let actual = client
                            .polls()
                            .decrypt_vote_raw(
                                ciphertext,
                                &secret,
                                "P1-MATRIX",
                                supplied_creator,
                                supplied_voter,
                            )
                            .await;
                        assert_eq!(
                            actual.unwrap_or_else(|err| panic!(
                                "encrypted {encrypted_creator}/{encrypted_voter}, supplied \
                             {supplied_creator}/{supplied_voter}: {err}"
                            )),
                            hashes
                        );
                        let tally = client
                            .polls()
                            .aggregate_votes(
                                &options,
                                &[(supplied_voter, ciphertext)],
                                &secret,
                                "P1-MATRIX",
                                supplied_creator,
                            )
                            .await
                            .unwrap();
                        assert_eq!(tally[0].voters, vec![supplied_voter.to_string()]);
                        assert!(tally[1].voters.is_empty());
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn vote_recovers_with_only_the_needed_identity_mapping() {
        for map_creator in [true, false] {
            let client = create_test_client().await;
            let (lid, pn) = if map_creator {
                ("10001", "1001")
            } else {
                ("20002", "2002")
            };
            client
                .add_lid_pn_mapping(lid, pn, LearningSource::Usync)
                .await
                .unwrap();
            let secret = crate::MessageSecret::from_bytes([0x63; 32]);
            let hashes = vec![poll::compute_option_hash("Yes").as_bytes().to_vec()];
            let (enc, iv) = poll::encrypt_poll_vote_with_secret(
                &hashes,
                &secret,
                "P1-ONE-MAPPING",
                "10001@lid",
                "20002@lid",
            )
            .unwrap();
            let creator = if map_creator {
                Jid::pn("1001")
            } else {
                Jid::lid("10001")
            };
            let voter = if map_creator {
                Jid::lid("20002")
            } else {
                Jid::pn("2002")
            };
            let ciphertext = PollVoteCiphertext {
                enc_payload: &enc,
                enc_iv: &iv,
            };
            let actual = client
                .polls()
                .decrypt_vote_raw(ciphertext, &secret, "P1-ONE-MAPPING", &creator, &voter)
                .await
                .expect("only the identity that needs converting must be mapped");
            assert_eq!(actual, hashes);
            assert!(
                client
                    .polls()
                    .decrypt_vote_raw(
                        ciphertext,
                        &crate::MessageSecret::from_bytes([0xFF; 32]),
                        "P1-ONE-MAPPING",
                        &creator,
                        &voter,
                    )
                    .await
                    .is_err(),
                "known aliases must not bypass authentication"
            );
        }
    }

    #[tokio::test]
    async fn aggregate_votes_recovers_across_addressing() {
        let client: Arc<Client> = create_test_client().await;
        let secret = crate::MessageSecret::from_bytes([0x31u8; 32]);
        let stanza_id = "3EB0AGG";
        let options = vec!["Yes".to_string(), "No".to_string()];

        let creator_pn = "5511777777777";
        let creator_lid = "111000111000111";
        let voter_pn = "5511888888888";
        let voter_lid = "222000222000222";

        client
            .add_lid_pn_mapping(creator_lid, creator_pn, LearningSource::Usync)
            .await
            .unwrap();
        client
            .add_lid_pn_mapping(voter_lid, voter_pn, LearningSource::Usync)
            .await
            .unwrap();

        let (enc, iv) = poll::encrypt_poll_vote_with_secret(
            &[poll::compute_option_hash("Yes").as_bytes().to_vec()],
            &secret,
            stanza_id,
            &Jid::pn(creator_pn).to_string(),
            &Jid::pn(voter_pn).to_string(),
        )
        .unwrap();

        let voter_lid_jid = Jid::lid(voter_lid);
        let votes: Vec<(&Jid, PollVoteCiphertext)> = vec![(
            &voter_lid_jid,
            PollVoteCiphertext {
                enc_payload: &enc,
                enc_iv: &iv,
            },
        )];

        let results = client
            .polls()
            .aggregate_votes(&options, &votes, &secret, stanza_id, &Jid::lid(creator_lid))
            .await
            .unwrap();

        let yes = results.iter().find(|r| r.name == "Yes").unwrap();
        assert_eq!(yes.voters.len(), 1, "the LID voter's 'Yes' must be tallied");
        let no = results.iter().find(|r| r.name == "No").unwrap();
        assert!(no.voters.is_empty());
    }

    /// Same voter votes as PN then re-votes as LID after migrating. The
    /// canonical key must collapse them so last-vote-wins replaces, not
    /// duplicates, the earlier namespace's entry.
    #[tokio::test]
    async fn aggregate_dedupes_revote_across_namespace() {
        let client: Arc<Client> = create_test_client().await;
        let secret = crate::MessageSecret::from_bytes([0x41u8; 32]);
        let stanza_id = "3EB0REVOTE";
        let options = vec!["Yes".to_string(), "No".to_string()];

        let creator_pn = "5511777777777";
        let creator_lid = "111000111000111";
        let voter_pn = "5511888888888";
        let voter_lid = "222000222000222";
        client
            .add_lid_pn_mapping(creator_lid, creator_pn, LearningSource::Usync)
            .await
            .unwrap();
        client
            .add_lid_pn_mapping(voter_lid, voter_pn, LearningSource::Usync)
            .await
            .unwrap();

        // Oldest-first: PN "Yes", then LID "No".
        let (enc_pn, iv_pn) = poll::encrypt_poll_vote_with_secret(
            &[poll::compute_option_hash("Yes").as_bytes().to_vec()],
            &secret,
            stanza_id,
            &Jid::pn(creator_pn).to_string(),
            &Jid::pn(voter_pn).to_string(),
        )
        .unwrap();
        let (enc_lid, iv_lid) = poll::encrypt_poll_vote_with_secret(
            &[poll::compute_option_hash("No").as_bytes().to_vec()],
            &secret,
            stanza_id,
            &Jid::lid(creator_lid).to_string(),
            &Jid::lid(voter_lid).to_string(),
        )
        .unwrap();

        let voter_pn_jid = Jid::pn(voter_pn);
        let voter_lid_jid = Jid::lid(voter_lid);
        let votes: Vec<(&Jid, PollVoteCiphertext)> = vec![
            (
                &voter_pn_jid,
                PollVoteCiphertext {
                    enc_payload: &enc_pn,
                    enc_iv: &iv_pn,
                },
            ),
            (
                &voter_lid_jid,
                PollVoteCiphertext {
                    enc_payload: &enc_lid,
                    enc_iv: &iv_lid,
                },
            ),
        ];

        let first = client
            .polls()
            .aggregate_votes(
                &options,
                &votes[..1],
                &secret,
                stanza_id,
                &Jid::lid(creator_lid),
            )
            .await
            .unwrap();
        assert_eq!(
            first[0].voters,
            vec![voter_pn_jid.to_string()],
            "first ballot must count before replacement"
        );
        assert!(first[1].voters.is_empty());

        let results = client
            .polls()
            .aggregate_votes(&options, &votes, &secret, stanza_id, &Jid::lid(creator_lid))
            .await
            .unwrap();

        let yes = results.iter().find(|r| r.name == "Yes").unwrap();
        let no = results.iter().find(|r| r.name == "No").unwrap();
        assert!(yes.voters.is_empty(), "the PN 'Yes' must be replaced");
        assert_eq!(no.voters.len(), 1, "only the re-vote should count, once");
    }

    /// A clear-vote received under the other namespace must remove the prior
    /// vote, not leave a stale entry keyed by the original namespace.
    #[tokio::test]
    async fn aggregate_clears_vote_across_namespace() {
        let client: Arc<Client> = create_test_client().await;
        let secret = crate::MessageSecret::from_bytes([0x51u8; 32]);
        let stanza_id = "3EB0CLEAR";
        let options = vec!["Yes".to_string(), "No".to_string()];

        let creator_pn = "5511777777777";
        let creator_lid = "111000111000111";
        let voter_pn = "5511888888888";
        let voter_lid = "222000222000222";
        client
            .add_lid_pn_mapping(creator_lid, creator_pn, LearningSource::Usync)
            .await
            .unwrap();
        client
            .add_lid_pn_mapping(voter_lid, voter_pn, LearningSource::Usync)
            .await
            .unwrap();

        let (enc_pn, iv_pn) = poll::encrypt_poll_vote_with_secret(
            &[poll::compute_option_hash("Yes").as_bytes().to_vec()],
            &secret,
            stanza_id,
            &Jid::pn(creator_pn).to_string(),
            &Jid::pn(voter_pn).to_string(),
        )
        .unwrap();
        // Empty selection = clear, authored under the LID pair after migrating.
        let (enc_clear, iv_clear) = poll::encrypt_poll_vote_with_secret(
            &[],
            &secret,
            stanza_id,
            &Jid::lid(creator_lid).to_string(),
            &Jid::lid(voter_lid).to_string(),
        )
        .unwrap();

        let voter_pn_jid = Jid::pn(voter_pn);
        let voter_lid_jid = Jid::lid(voter_lid);
        let votes: Vec<(&Jid, PollVoteCiphertext)> = vec![
            (
                &voter_pn_jid,
                PollVoteCiphertext {
                    enc_payload: &enc_pn,
                    enc_iv: &iv_pn,
                },
            ),
            (
                &voter_lid_jid,
                PollVoteCiphertext {
                    enc_payload: &enc_clear,
                    enc_iv: &iv_clear,
                },
            ),
        ];

        let first = client
            .polls()
            .aggregate_votes(
                &options,
                &votes[..1],
                &secret,
                stanza_id,
                &Jid::lid(creator_lid),
            )
            .await
            .unwrap();
        assert_eq!(
            first[0].voters,
            vec![voter_pn_jid.to_string()],
            "first ballot must count before removal"
        );
        assert!(first[1].voters.is_empty());

        let results = client
            .polls()
            .aggregate_votes(&options, &votes, &secret, stanza_id, &Jid::lid(creator_lid))
            .await
            .unwrap();

        assert!(
            results.iter().all(|r| r.voters.is_empty()),
            "the LID clear-vote must remove the earlier PN 'Yes'"
        );
    }

    #[tokio::test]
    async fn aggregate_deduplicates_repeated_option_hashes_in_single_ballot() {
        let client: Arc<Client> = create_test_client().await;
        let secret = crate::MessageSecret::from_bytes([0x61u8; 32]);
        let stanza_id = "3EB0DUPHASH";
        let options = vec!["Yes".to_string(), "No".to_string(), "Maybe".to_string()];

        let creator = Jid::pn("5511777777777");
        let voter1 = Jid::pn("5511888888888");
        let voter2 = Jid::pn("5511999999999");

        let yes_hash = poll::compute_option_hash("Yes").as_bytes().to_vec();
        let no_hash = poll::compute_option_hash("No").as_bytes().to_vec();

        // Ballot repeats "Yes" three times and "No" twice.
        let (enc1, iv1) = poll::encrypt_poll_vote_with_secret(
            &[
                yes_hash.clone(),
                yes_hash.clone(),
                no_hash.clone(),
                yes_hash.clone(),
                no_hash,
            ],
            &secret,
            stanza_id,
            &creator.to_string(),
            &voter1.to_string(),
        )
        .unwrap();

        // Second distinct voter legitimately votes "Yes".
        let (enc2, iv2) = poll::encrypt_poll_vote_with_secret(
            &[yes_hash],
            &secret,
            stanza_id,
            &creator.to_string(),
            &voter2.to_string(),
        )
        .unwrap();

        let votes: Vec<(&Jid, PollVoteCiphertext)> = vec![
            (
                &voter1,
                PollVoteCiphertext {
                    enc_payload: &enc1,
                    enc_iv: &iv1,
                },
            ),
            (
                &voter2,
                PollVoteCiphertext {
                    enc_payload: &enc2,
                    enc_iv: &iv2,
                },
            ),
        ];

        let results = client
            .polls()
            .aggregate_votes(&options, &votes, &secret, stanza_id, &creator)
            .await
            .unwrap();

        let yes = results.iter().find(|r| r.name == "Yes").unwrap();
        let no = results.iter().find(|r| r.name == "No").unwrap();
        let maybe = results.iter().find(|r| r.name == "Maybe").unwrap();

        assert_eq!(
            yes.voters.len(),
            2,
            "each distinct voter must be counted once for 'Yes'"
        );
        assert!(yes.voters.contains(&voter1.to_string()));
        assert!(yes.voters.contains(&voter2.to_string()));
        assert_eq!(
            no.voters,
            vec![voter1.to_string()],
            "duplicate 'No' hashes in one ballot must only count once"
        );
        assert!(maybe.voters.is_empty());
    }

    #[tokio::test]
    async fn aggregate_unknown_only_ballot_clears_previous_vote() {
        let client: Arc<Client> = create_test_client().await;
        let secret = crate::MessageSecret::from_bytes([0x62u8; 32]);
        let stanza_id = "3EB0UNKNOWN";
        let options = vec!["Yes".to_string(), "No".to_string()];

        let creator = Jid::pn("5511777777777");
        let voter = Jid::pn("5511888888888");

        let (enc1, iv1) = poll::encrypt_poll_vote_with_secret(
            &[poll::compute_option_hash("Yes").as_bytes().to_vec()],
            &secret,
            stanza_id,
            &creator.to_string(),
            &voter.to_string(),
        )
        .unwrap();
        let (enc2, iv2) = poll::encrypt_poll_vote_with_secret(
            &[vec![0xAA; 32], vec![0xBB; 12]],
            &secret,
            stanza_id,
            &creator.to_string(),
            &voter.to_string(),
        )
        .unwrap();

        let votes: Vec<(&Jid, PollVoteCiphertext)> = vec![
            (
                &voter,
                PollVoteCiphertext {
                    enc_payload: &enc1,
                    enc_iv: &iv1,
                },
            ),
            (
                &voter,
                PollVoteCiphertext {
                    enc_payload: &enc2,
                    enc_iv: &iv2,
                },
            ),
        ];

        let results = client
            .polls()
            .aggregate_votes(&options, &votes, &secret, stanza_id, &creator)
            .await
            .unwrap();

        assert!(results.iter().all(|r| r.voters.is_empty()));
    }
}
