use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use thiserror::Error;
use wacore::{
    iq::groups::{MemberShareHistoryMode, ParticipantType},
    iq::{abprops, props::GroupPropsResponse},
    store::ab_props::AbPropsSnapshot,
};

/// Why history sharing was skipped. The member add itself still stands;
/// only the history share is withheld.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum GroupHistorySkipReason {
    /// No explicitly opted-in receiver among the successful adds.
    NoOptedInSuccessfulRecipients,
    /// The caller is not a group member or lacks history-sharing permission.
    SenderNotAuthorized,
    /// CAPI-backed or parent/community groups cannot receive history.
    UnsupportedGroup,
    /// Account AB properties have not been applied in this connection.
    AccountPropsUnavailable,
    /// Post-add group metadata could not be verified.
    GroupMetadataUnavailable,
    /// Group-scoped AB properties are not a complete, versioned response.
    GroupPropsUnavailable,
    /// A history AB property carries an invalid or unsupported limit.
    InvalidProperties,
    /// History sharing is disabled by account and group AB properties.
    SharingDisabled,
    /// Selection yielded no eligible messages.
    NoEligibleMessages,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum GroupHistoryShareKind {
    #[default]
    DirectAdd,
    PostJoin {
        newest_timestamp: std::num::NonZeroU64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GroupHistoryLimits {
    pub max_messages: usize,
    pub time_window_seconds: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GroupHistoryPostJoinLimits {
    pub limits: GroupHistoryLimits,
    pub new_user_threshold_seconds: u64,
}

#[derive(Clone)]
pub(crate) enum GroupHistoryPayload {
    Upload(Arc<Vec<u8>>),
    Bundle(Arc<waproto::whatsapp::Message>),
}

/// Opaque in-memory retry state for a failed upload or incomplete share.
///
/// Before upload it retains the compressed, selected protobuf and audience so
/// upload can be retried without adding members again. Afterwards it retains
/// the exact encrypted-upload reference and message IDs so retransmission does
/// not repackage history or change its pairwise audience. Treat it as
/// sensitive; its `Debug` output deliberately omits message keys and contents.
/// Pass it to [`crate::features::Groups::retry_group_history`] rather than
/// constructing or inspecting it. It is not a persistence format.
#[derive(Clone)]
pub struct GroupHistoryRetryToken {
    pub(crate) group: wacore_binary::Jid,
    pub(crate) recipients: Vec<wacore_binary::Jid>,
    pub(crate) payload: GroupHistoryPayload,
    pub(crate) notice_message: Arc<waproto::whatsapp::Message>,
    pub(crate) bundle_message_id: String,
    pub(crate) notice_message_id: String,
    pub(crate) message_count: usize,
    pub(crate) kind: GroupHistoryShareKind,
    pub(crate) owner_pn: Option<wacore_binary::Jid>,
    pub(crate) owner_lid: Option<wacore_binary::Jid>,
    pub(crate) delivery: Arc<async_lock::Mutex<GroupHistoryDelivery>>,
}

#[derive(Default)]
pub(crate) struct GroupHistoryDelivery {
    pub stage: GroupHistoryDeliveryStage,
    pub uploaded_bundle: Option<Arc<waproto::whatsapp::Message>>,
    pub bundle_publication: Option<crate::retry::HistoryRetryPublication>,
    pub notice_publication: Option<crate::retry::HistoryRetryPublication>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum GroupHistoryDeliveryStage {
    #[default]
    Bundle,
    Notice,
    Complete,
}

impl GroupHistoryRetryToken {
    pub(crate) fn new(
        group: wacore_binary::Jid,
        recipients: Vec<wacore_binary::Jid>,
        payload: GroupHistoryPayload,
        notice_message: Arc<waproto::whatsapp::Message>,
        bundle_message_id: String,
        notice_message_id: String,
        message_count: usize,
    ) -> Self {
        Self {
            group,
            recipients,
            payload,
            notice_message,
            bundle_message_id,
            notice_message_id,
            message_count,
            kind: GroupHistoryShareKind::DirectAdd,
            owner_pn: None,
            owner_lid: None,
            delivery: Default::default(),
        }
    }

    pub(crate) fn with_context(
        mut self,
        kind: GroupHistoryShareKind,
        owner_pn: Option<wacore_binary::Jid>,
        owner_lid: Option<wacore_binary::Jid>,
    ) -> Self {
        self.kind = kind;
        self.owner_pn = owner_pn;
        self.owner_lid = owner_lid;
        self
    }

    pub(crate) fn prepared_upload(&self) -> Option<&[u8]> {
        match &self.payload {
            GroupHistoryPayload::Upload(bytes) => Some(bytes.as_slice()),
            GroupHistoryPayload::Bundle(_) => None,
        }
    }

    pub(crate) fn fits_current_limits(&self, limits: GroupHistoryLimits, now: u64) -> bool {
        match &self.payload {
            GroupHistoryPayload::Upload(_) => self
                .notice_message
                .message_history_notice
                .as_option()
                .and_then(|notice| notice.message_history_metadata.as_option())
                .is_some_and(|metadata| retained_history_fits_limits(metadata, limits, now)),
            GroupHistoryPayload::Bundle(message) => {
                group_history_bundle_fits_current_limits(message, limits, now)
            }
        }
    }

    pub(crate) fn shared_outcome(&self) -> GroupHistoryShareOutcome {
        GroupHistoryShareOutcome::Shared {
            bundle_message_id: self.bundle_message_id.clone(),
            notice_message_id: self.notice_message_id.clone(),
            message_count: self.message_count,
        }
    }

    #[inline(never)]
    pub(crate) fn retained_for_retry(&self) -> Self {
        self.clone()
    }
}

fn group_history_bundle_fits_current_limits(
    message: &waproto::whatsapp::Message,
    limits: GroupHistoryLimits,
    now: u64,
) -> bool {
    group_history_bundle_deadline(message, limits, now).is_some()
}

pub(crate) fn group_history_bundle_deadline(
    message: &waproto::whatsapp::Message,
    limits: GroupHistoryLimits,
    now: u64,
) -> Option<u64> {
    let metadata = message
        .message_history_bundle
        .as_option()?
        .message_history_metadata
        .as_option()?;
    retained_history_deadline(metadata, limits, now)
}

fn retained_history_fits_limits(
    metadata: &waproto::whatsapp::message::MessageHistoryMetadata,
    limits: GroupHistoryLimits,
    now: u64,
) -> bool {
    retained_history_deadline(metadata, limits, now).is_some()
}

fn retained_history_deadline(
    metadata: &waproto::whatsapp::message::MessageHistoryMetadata,
    limits: GroupHistoryLimits,
    now: u64,
) -> Option<u64> {
    let count = metadata
        .message_count
        .and_then(|value| usize::try_from(value).ok())?;
    let oldest = metadata
        .oldest_message_timestamp_in_bundle
        .and_then(|value| u64::try_from(value).ok())?;
    let deadline = oldest.saturating_add(limits.time_window_seconds);
    (count > 0 && count <= limits.max_messages && oldest <= now && now <= deadline)
        .then_some(deadline)
}

impl PartialEq for GroupHistoryRetryToken {
    fn eq(&self, other: &Self) -> bool {
        self.group == other.group
            && self.recipients == other.recipients
            && self.bundle_message_id == other.bundle_message_id
            && self.notice_message_id == other.notice_message_id
            && self.message_count == other.message_count
            && self.kind == other.kind
            && self.owner_pn == other.owner_pn
            && self.owner_lid == other.owner_lid
            && std::mem::discriminant(&self.payload) == std::mem::discriminant(&other.payload)
    }
}

impl Eq for GroupHistoryRetryToken {}

impl fmt::Debug for GroupHistoryRetryToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GroupHistoryRetryToken")
            .field("message_count", &self.message_count)
            .field("recipient_count", &self.recipients.len())
            .field("media_keys", &"<redacted>")
            .finish()
    }
}

/// The add operation's history-sharing result, independent of participant-add
/// success. Indeterminate and partial outcomes carry exact retry state.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum GroupHistoryShareOutcome {
    NotRequested,
    Skipped(GroupHistorySkipReason),
    PreparationFailed {
        error: String,
    },
    UploadFailed {
        error: String,
        /// Resume the prepared share without re-adding participants.
        retry: GroupHistoryRetryToken,
    },
    /// A local/typed failure occurred before the bundle stanza was sent.
    BundleNotSent {
        bundle_message_id: String,
        error: String,
        retry: GroupHistoryRetryToken,
    },
    /// The correlated server ACK explicitly rejected the bundle.
    BundleRejected {
        bundle_message_id: String,
        error: Option<String>,
        code: Option<String>,
    },
    /// The server explicitly rejected a retryable request; retry under the
    /// same message ID after current policy has been verified again.
    BundleRetryableRejection {
        bundle_message_id: String,
        error: Option<String>,
        code: String,
        retry: GroupHistoryRetryToken,
    },
    /// No trustworthy correlated ACK was observed; the server may have accepted it.
    BundleIndeterminate {
        bundle_message_id: String,
        retry: GroupHistoryRetryToken,
    },
    /// Server ACKed the stanza, but local encryption missed one or more devices.
    /// This does not claim recipient receipt; the retry token reuses the same ID.
    BundlePartialFanout {
        bundle_message_id: String,
        /// Devices that produced encrypted fanout nodes.
        encrypted_devices: usize,
        /// Opted-in receivers plus own companion devices; excludes this device.
        addressed_devices: usize,
        retry: GroupHistoryRetryToken,
    },
    /// The bundle was ACKed, but a local/typed failure prevented sending notice.
    NoticeNotSent {
        bundle_message_id: String,
        notice_message_id: String,
        error: String,
        retry: GroupHistoryRetryToken,
    },
    /// The bundle was ACKed, but the correlated notice ACK explicitly rejected.
    NoticeRejected {
        bundle_message_id: String,
        notice_message_id: String,
        error: Option<String>,
        code: Option<String>,
    },
    /// Retry only the notice; the bundle was already ACKed.
    NoticeRetryableRejection {
        bundle_message_id: String,
        notice_message_id: String,
        error: Option<String>,
        code: String,
        retry: GroupHistoryRetryToken,
    },
    /// The bundle was ACKed, but no trustworthy correlated notice ACK was observed.
    NoticeIndeterminate {
        bundle_message_id: String,
        notice_message_id: String,
        retry: GroupHistoryRetryToken,
    },
    /// Both messages were accepted, but a DB-only retry record was not stored.
    /// Retry with this token to persist records without resending either message.
    RetryRecordsNotStored {
        error: String,
        retry: GroupHistoryRetryToken,
    },
    /// Bundle and notice ACKs were correlated, with complete pairwise bundle
    /// fanout. The group-wide notice uses sender-key routing, so this proves
    /// server acceptance, not individual delivery or a read receipt.
    Shared {
        bundle_message_id: String,
        notice_message_id: String,
        message_count: usize,
    },
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub(crate) enum GroupHistoryPolicyError {
    #[error("account AB properties have not been applied in this connection")]
    AccountPropsUnavailable,
    #[error("group AB properties are not a complete, versioned response")]
    GroupPropsUnavailable,
    #[error("account AB property {0} has an invalid value")]
    InvalidAccountProp(&'static str),
    #[error("group AB property {0} has an invalid value")]
    InvalidGroupProp(&'static str),
    #[error("history sharing is disabled by both account and group AB properties")]
    SharingDisabled,
    #[error("history AB property {0} has an invalid or unsupported limit")]
    InvalidLimit(&'static str),
}

/// Which history-share gate applies. The direct-add and post-join flows
/// differ in both the `has_group_history` requirement and the announcement
/// subgroup rule, and the two always move together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HistoryShareGate {
    DirectAdd,
    PostJoin,
}

/// Mirror WA Web's `canCurrentUserShareHistory`: admins and superadmins can
/// always share, while ordinary members require the explicit all-member mode.
pub(crate) fn can_current_user_share_history(
    role: ParticipantType,
    mode: Option<MemberShareHistoryMode>,
) -> bool {
    role.is_admin() || mode == Some(MemberShareHistoryMode::AllMemberShare)
}

/// Mirror WA Web's `WAWebGroupHistoryPostJoinEligibility.canCurrentUserShareHistory`:
/// admins and superadmins can always share; ordinary members require `AllMemberShare`
/// and cannot share in linked announcement groups.
pub(crate) fn can_current_user_share_post_join_history(
    role: ParticipantType,
    subgroup: crate::features::groups::SubgroupKind,
    mode: Option<MemberShareHistoryMode>,
) -> bool {
    role.is_admin()
        || (subgroup != crate::features::groups::SubgroupKind::Announcement
            && mode == Some(MemberShareHistoryMode::AllMemberShare))
}

// Keep runtime checks borrowed; waproto's generated_api test checks these lists
// against the current generated fields hidden by `..`.
macro_rules! history_field_whitelist {
    ($predicate:ident, $ty:ident, [$($allowed:ident),*], [$($field:ident => $empty:ident),* $(,)?]) => {
        fn $predicate(value: &waproto::whatsapp::$ty) -> bool {
            let waproto::whatsapp::$ty { $($allowed: _,)* $($field,)* .. } = value;
            $($field.$empty())&&*
        }
    };
}

history_field_whitelist!(
    history_message_fields_are_empty, Message, [conversation, message_context_info], [
                sender_key_distribution_message => is_unset,
                image_message => is_unset,
                contact_message => is_unset,
                location_message => is_unset,
                extended_text_message => is_unset,
                document_message => is_unset,
                audio_message => is_unset,
                video_message => is_unset,
                call => is_unset,
                chat => is_unset,
                protocol_message => is_unset,
                contacts_array_message => is_unset,
                highly_structured_message => is_unset,
                fast_ratchet_key_sender_key_distribution_message => is_unset,
                send_payment_message => is_unset,
                live_location_message => is_unset,
                request_payment_message => is_unset,
                decline_payment_request_message => is_unset,
                cancel_payment_request_message => is_unset,
                template_message => is_unset,
                sticker_message => is_unset,
                group_invite_message => is_unset,
                template_button_reply_message => is_unset,
                product_message => is_unset,
                device_sent_message => is_unset,
                list_message => is_unset,
                view_once_message => is_unset,
                order_message => is_unset,
                list_response_message => is_unset,
                ephemeral_message => is_unset,
                invoice_message => is_unset,
                buttons_message => is_unset,
                buttons_response_message => is_unset,
                payment_invite_message => is_unset,
                interactive_message => is_unset,
                reaction_message => is_unset,
                sticker_sync_rmr_message => is_unset,
                interactive_response_message => is_unset,
                poll_creation_message => is_unset,
                poll_update_message => is_unset,
                keep_in_chat_message => is_unset,
                document_with_caption_message => is_unset,
                request_phone_number_message => is_unset,
                view_once_message_v2 => is_unset,
                enc_reaction_message => is_unset,
                edited_message => is_unset,
                view_once_message_v2_extension => is_unset,
                poll_creation_message_v2 => is_unset,
                scheduled_call_creation_message => is_unset,
                group_mentioned_message => is_unset,
                pin_in_chat_message => is_unset,
                poll_creation_message_v3 => is_unset,
                scheduled_call_edit_message => is_unset,
                ptv_message => is_unset,
                bot_invoke_message => is_unset,
                call_log_messsage => is_unset,
                message_history_bundle => is_unset,
                enc_comment_message => is_unset,
                bcall_message => is_unset,
                lottie_sticker_message => is_unset,
                event_message => is_unset,
                enc_event_response_message => is_unset,
                comment_message => is_unset,
                newsletter_admin_invite_message => is_unset,
                placeholder_message => is_unset,
                secret_encrypted_message => is_unset,
                album_message => is_unset,
                event_cover_image => is_unset,
                sticker_pack_message => is_unset,
                status_mention_message => is_unset,
                poll_result_snapshot_message => is_unset,
                poll_creation_option_image_message => is_unset,
                associated_child_message => is_unset,
                group_status_mention_message => is_unset,
                poll_creation_message_v4 => is_unset,
                status_add_yours => is_unset,
                group_status_message => is_unset,
                rich_response_message => is_unset,
                status_notification_message => is_unset,
                limit_sharing_message => is_unset,
                bot_task_message => is_unset,
                question_message => is_unset,
                message_history_notice => is_unset,
                group_status_message_v2 => is_unset,
                bot_forwarded_message => is_unset,
                status_question_answer_message => is_unset,
                question_reply_message => is_unset,
                question_response_message => is_unset,
                status_quoted_message => is_unset,
                status_sticker_interaction_message => is_unset,
                poll_creation_message_v5 => is_unset,
                newsletter_follower_invite_message_v2 => is_unset,
                poll_result_snapshot_message_v3 => is_unset,
                newsletter_admin_profile_message => is_unset,
                newsletter_admin_profile_message_v2 => is_unset,
                spoiler_message => is_unset,
                poll_creation_message_v6 => is_unset,
                conditional_reveal_message => is_unset,
                poll_add_option_message => is_unset,
                event_invite_message => is_unset,
                group_root_key_share => is_unset,
                payment_reminder_message => is_unset,
                split_payment_message => is_unset,
                newsletter_admin_profile_status_message => is_unset,
                root_secret_distribute_message => is_unset,
                split_payment_update_message => is_unset,
                music_message => is_unset,
                status_link_preview_metadata => is_unset,
                bot_platform_registration_success_message => is_unset,
                newsletter_scheduled_message => is_unset,
                acp2_setting_message => is_unset,
                audio_sticker_message => is_unset,
                instant_image_message => is_unset,
                request_location_message => is_unset,
                bot_group_participant_message => is_unset,
                request_location_update_message => is_unset,
                vpc_request_message => is_unset,
                instant_video_message => is_unset,
                payment_details_message => is_unset,
            ]
);

history_field_whitelist!(
    history_context_fields_are_empty, MessageContextInfo, [message_secret, reporting_token_version], [
                        device_list_metadata => is_unset,
                        device_list_metadata_version => is_none,
                        padding_bytes => is_none,
                        message_add_on_duration_in_secs => is_none,
                        bot_message_secret => is_none,
                        bot_metadata => is_unset,
                        message_add_on_expiry_type => is_none,
                        message_association => is_unset,
                        capi_created_group => is_none,
                        support_payload => is_none,
                        limit_sharing => is_unset,
                        limit_sharing_v2 => is_unset,
                        thread_id => is_empty,
                        weblink_render_config => is_none,
                        tee_bot_metadata => is_none,
                        account_encryption_attestation => is_unset,
                        associated_primary_identity_key => is_none,
                        tee_context_anchor_message_id => is_none,
                        acp2_setting => is_unset,
                        light_e2_ee => is_none,
                    ]
);

fn is_shareable_history_text(content: &waproto::whatsapp::Message) -> bool {
    content
        .conversation
        .as_deref()
        .is_some_and(|text| !text.is_empty())
        && history_message_fields_are_empty(content)
        && content
            .message_context_info
            .as_option()
            .is_none_or(history_context_fields_are_empty)
}

pub(crate) struct SelectedGroupHistory {
    pub messages: Vec<waproto::whatsapp::WebMessageInfo>,
    pub oldest_timestamp: u64,
    pub newest_timestamp: std::num::NonZeroU64,
}

/// Keep only well-formed messages from this exact group which fit both
/// effective AB-prop bounds. The consumer's storage remains authoritative; no
/// message is loaded or persisted by this selection step.
pub(crate) fn select_group_history_messages(
    group: &wacore_binary::Jid,
    messages: &[waproto::whatsapp::WebMessageInfo],
    now: u64,
    limits: GroupHistoryLimits,
) -> Option<SelectedGroupHistory> {
    select_group_history_messages_before(group, messages, now, now, limits)
}

pub(crate) fn select_group_history_messages_before(
    group: &wacore_binary::Jid,
    messages: &[waproto::whatsapp::WebMessageInfo],
    now: u64,
    upper_bound: u64,
    limits: GroupHistoryLimits,
) -> Option<SelectedGroupHistory> {
    let window_start = now.saturating_sub(limits.time_window_seconds);
    let group = group.to_string();
    if limits.max_messages == 0 {
        return None;
    }
    // Only retain references to the newest permitted records; projecting every
    // eligible protobuf from an unbounded consumer archive wastes memory.
    // The dedup set tracks exactly the IDs currently in the heap, so both
    // stay bounded by `max_messages`: evicting an entry releases its ID, and
    // a later duplicate of an evicted ID is admitted as if new. Same ID
    // means the same logical message, so the relaxation is unobservable in
    // practice while memory stays proportional to the policy limit instead
    // of the archive.
    let mut newest = std::collections::BinaryHeap::new();
    let mut heap_ids = std::collections::HashSet::new();
    for (index, message) in messages.iter().enumerate() {
        let Some(key) = message.key.as_option() else {
            continue;
        };
        let Some(id) = key.id.as_deref().filter(|id| !id.is_empty()) else {
            continue;
        };
        if key.remote_jid.as_deref() != Some(group.as_str()) || !message.message.is_set() {
            continue;
        }
        if !matches!(
            message.status,
            Some(
                waproto::whatsapp::web_message_info::Status::SERVER_ACK
                    | waproto::whatsapp::web_message_info::Status::DELIVERY_ACK
                    | waproto::whatsapp::web_message_info::Status::READ
                    | waproto::whatsapp::web_message_info::Status::PLAYED
            )
        ) {
            continue;
        }
        let Some(timestamp) = message.message_timestamp else {
            continue;
        };
        // Retry tokens retain an immutable compressed upload, so an ephemeral
        // record could expire after upload without a way to remove it. Until
        // expiry metadata is retained for every retransmission boundary,
        // deliberately exclude even not-yet-expired ephemeral records.
        if message.ephemeral_expiration_timestamp.is_some()
            || message.ephemeral_duration.is_some()
            || message.ephemeral_start_timestamp.is_some()
            || timestamp < window_start
            || timestamp > upper_bound.min(now)
        {
            continue;
        }
        let Some(content) = message.message.as_option() else {
            continue;
        };
        if !is_shareable_history_text(content) || !heap_ids.insert(id) {
            continue;
        }
        let entry = std::cmp::Reverse((timestamp, index));
        if newest.len() < limits.max_messages {
            newest.push(entry);
        } else if newest.peek().is_some_and(|oldest| entry < *oldest) {
            if let Some(evicted) = newest.pop()
                && let Some(evicted_id) = messages[evicted.0.1]
                    .key
                    .as_option()
                    .and_then(|key| key.id.as_deref())
            {
                heap_ids.remove(evicted_id);
            }
            newest.push(entry);
        } else {
            heap_ids.remove(id);
        }
    }
    let mut selected = newest.into_vec();
    // Web retrieves newest first and reverses the parsed bundle before chat
    // insertion. Keep that wire order while retaining the oldest timestamp
    // for metadata and retry-window checks.
    selected.sort_unstable();
    let oldest_timestamp = selected.last()?.0.0;
    let newest_timestamp = std::num::NonZeroU64::new(selected.first()?.0.0)?;
    let messages = selected
        .into_iter()
        .map(|std::cmp::Reverse((timestamp, index))| {
            let source = &messages[index];
            let content = source.message.as_option()?;
            let context = content
                .message_context_info
                .as_option()
                .and_then(|context| {
                    context.message_secret.clone().map(|message_secret| {
                        waproto::protobuf::MessageField::some({
                            let mut proto_ = waproto::whatsapp::MessageContextInfo::default();
                            proto_.message_secret = Some(message_secret);
                            proto_
                        })
                    })
                })
                .unwrap_or_default();
            Some({
                let mut proto_ = waproto::whatsapp::WebMessageInfo::default();
                proto_.key = source.key.clone();
                proto_.message = waproto::protobuf::MessageField::some({
                    let mut proto_ = waproto::whatsapp::Message::default();
                    proto_.conversation = content.conversation.clone();
                    proto_.message_context_info = context;
                    proto_
                });
                proto_.message_timestamp = Some(timestamp);
                proto_.status = source.status;
                proto_.participant = source.participant.clone();
                proto_
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(SelectedGroupHistory {
        messages,
        oldest_timestamp,
        newest_timestamp,
    })
}

fn validate_group_props<'a>(
    account: &AbPropsSnapshot,
    group: &'a GroupPropsResponse,
) -> Result<HashMap<u32, &'a str>, GroupHistoryPolicyError> {
    if !account.applied_in_generation() {
        return Err(GroupHistoryPolicyError::AccountPropsUnavailable);
    }
    if group.hash.as_deref().is_none_or(str::is_empty) {
        return Err(GroupHistoryPolicyError::GroupPropsUnavailable);
    }

    let mut group_values = HashMap::new();
    for (code, value) in &group.experiment_props {
        if *code == 0
            || group_values
                .insert(*code, value.as_str())
                .is_some_and(|previous| previous != value.as_str())
        {
            return Err(GroupHistoryPolicyError::GroupPropsUnavailable);
        }
    }
    Ok(group_values)
}

fn resolve_common_history_limits(
    account: &AbPropsSnapshot,
) -> Result<GroupHistoryLimits, GroupHistoryPolicyError> {
    let account_window = account
        .get_int(abprops::web::GROUP_HISTORY_MESSAGES_TIME_LIMIT_SECS)
        .ok_or(GroupHistoryPolicyError::InvalidLimit(
            "group_history_messages_time_limit_secs",
        ))?;
    // The current Web retrieval path reads the account window directly, even
    // when it equals the registry default (WAWebRetrieveMessagesForBundle).
    let time_window_seconds = u64::try_from(account_window)
        .ok()
        .filter(|v| *v > 0)
        .ok_or(GroupHistoryPolicyError::InvalidLimit(
            "group_history_messages_time_limit_secs",
        ))?;

    let max_messages = account
        .get_int(abprops::web::GROUP_HISTORY_MESSAGE_COUNT_LIMIT)
        .and_then(|count| usize::try_from(count).ok())
        .ok_or(GroupHistoryPolicyError::InvalidLimit(
            "group_history_message_count_limit",
        ))?;

    Ok(GroupHistoryLimits {
        max_messages,
        time_window_seconds,
    })
}

/// Resolve the effective WA Web sender gate and history bounds from the exact
/// AB-prop inputs WA Web uses. A missing group entry uses its registry default
/// only after a successful, versioned group-props response; an absent response
/// is unknown and must never authorize a send.
pub(crate) fn resolve_group_history_limits(
    account: &AbPropsSnapshot,
    group: &GroupPropsResponse,
) -> Result<GroupHistoryLimits, GroupHistoryPolicyError> {
    let group_values = validate_group_props(account, group)?;

    let account_enabled = account.get_bool(abprops::web::GROUP_HISTORY_SEND).ok_or(
        GroupHistoryPolicyError::InvalidAccountProp("group_history_send"),
    )?;
    let group_enabled = group_bool(
        &group_values,
        abprops::group::GROUP_HISTORY_SEND_GROUP_LEVEL,
    )?;
    if !account_enabled && !group_enabled {
        return Err(GroupHistoryPolicyError::SharingDisabled);
    }

    resolve_common_history_limits(account)
}

/// Resolve the effective WA Web post-join sender gate, new-user threshold, and
/// history bounds from account and group AB-prop inputs.
pub(crate) fn resolve_group_history_post_join_limits(
    account: &AbPropsSnapshot,
    group: &GroupPropsResponse,
) -> Result<GroupHistoryPostJoinLimits, GroupHistoryPolicyError> {
    let group_values = validate_group_props(account, group)?;

    let account_enabled = account
        .get_bool(abprops::web::GROUP_HISTORY_SEND_AFTER_JOIN)
        .ok_or(GroupHistoryPolicyError::InvalidAccountProp(
            "group_history_send_after_join",
        ))?;
    let group_enabled = group_bool(
        &group_values,
        abprops::group::GROUP_HISTORY_SEND_AFTER_JOIN_GROUP_LEVEL,
    )?;
    if !account_enabled && !group_enabled {
        return Err(GroupHistoryPolicyError::SharingDisabled);
    }

    let new_user_threshold_seconds = account
        .get_int(abprops::web::GROUP_HISTORY_NEW_USER_THRESHOLD_SECS)
        .and_then(|value| u64::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or(GroupHistoryPolicyError::InvalidLimit(
            "group_history_new_user_threshold_secs",
        ))?;

    let limits = resolve_common_history_limits(account)?;
    Ok(GroupHistoryPostJoinLimits {
        limits,
        new_user_threshold_seconds,
    })
}

fn group_bool(
    values: &HashMap<u32, &str>,
    prop: abprops::AbProp,
) -> Result<bool, GroupHistoryPolicyError> {
    let default = match prop.default {
        abprops::AbDefault::Bool(value) => value,
        _ => unreachable!("generated group history sender flag has boolean default"),
    };
    let Some(value) = values.get(&prop.code) else {
        return Ok(default);
    };
    match value.to_ascii_lowercase().as_str() {
        "1" | "true" | "enabled" => Ok(true),
        "0" | "false" | "disabled" => Ok(false),
        _ => Err(GroupHistoryPolicyError::InvalidGroupProp(prop.name)),
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use wacore::store::ab_props::AbPropsCache;
    use wacore_binary::CompactString;

    #[test]
    fn group_history_retry_checks_current_count_and_window() {
        let metadata = {
            let mut proto_ = waproto::whatsapp::message::MessageHistoryMetadata::default();
            proto_.message_count = Some(100);
            proto_.oldest_message_timestamp_in_bundle = Some(800);
            proto_
        };
        let limits = GroupHistoryLimits {
            max_messages: 100,
            time_window_seconds: 200,
        };
        assert!(retained_history_fits_limits(&metadata, limits, 1000));
        assert_eq!(
            retained_history_deadline(&metadata, limits, 950),
            Some(1000)
        );
        assert_eq!(
            retained_history_deadline(&metadata, limits, 1000),
            Some(1000)
        );
        assert!(!retained_history_fits_limits(
            &metadata,
            GroupHistoryLimits {
                max_messages: 0,
                ..limits
            },
            1000
        ));
        assert!(!retained_history_fits_limits(
            &metadata,
            GroupHistoryLimits {
                time_window_seconds: 199,
                ..limits
            },
            1000
        ));
        assert!(!retained_history_fits_limits(&metadata, limits, 1001));
        assert!(!retained_history_fits_limits(
            &Default::default(),
            limits,
            1000
        ));
    }

    async fn account_snapshot(props: &[(u32, &str)]) -> AbPropsSnapshot {
        let cache = AbPropsCache::new();
        cache.begin_generation(1).await;
        cache
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                props
                    .iter()
                    .map(|(code, value)| (*code, CompactString::from(*value))),
            )
            .await;
        cache.snapshot().await
    }

    fn group_props(props: &[(u32, &str)]) -> GroupPropsResponse {
        GroupPropsResponse {
            hash: Some("synthetic-group-hash".into()),
            experiment_props: props
                .iter()
                .map(|(code, value)| (*code, CompactString::from(*value)))
                .collect(),
        }
    }

    #[test]
    fn retry_token_preserves_stage_without_exposing_media_keys_in_debug() {
        use waproto::whatsapp as wa;

        let group = wacore_binary::Jid::new("120363000000000001", wacore_binary::Server::Group);
        let receiver = wacore_binary::Jid::pn("111111111111");
        let bundle_message = Arc::new({
            let mut proto = wa::Message::default();
            proto.message_history_bundle = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::MessageHistoryBundle::default();
                proto.media_key = Some(wacore::types::byte_roles::TcToken::from_vec(
                    b"SYNTHETIC-MEDIA-KEY".to_vec(),
                ));
                proto
            });
            proto
        });
        let token = GroupHistoryRetryToken::new(
            group.clone(),
            vec![receiver.clone()],
            GroupHistoryPayload::Bundle(bundle_message),
            Arc::new(wa::Message::default()),
            "SYNTHETIC-BUNDLE-ID".into(),
            "SYNTHETIC-NOTICE-ID".into(),
            1,
        );
        let clone = token.clone();
        token.delivery.try_lock().unwrap().stage = GroupHistoryDeliveryStage::Notice;
        assert_eq!(
            clone.delivery.try_lock().unwrap().stage,
            GroupHistoryDeliveryStage::Notice
        );
        assert_eq!(token, clone);
        let debug = format!("{token:?}");
        assert!(!debug.contains("SYNTHETIC-MEDIA-KEY"));
        assert!(!debug.contains("SYNTHETIC-BUNDLE-ID"));

        let upload_token = GroupHistoryRetryToken::new(
            group,
            vec![receiver.clone()],
            GroupHistoryPayload::Upload(Arc::new(b"synthetic-compressed-history".to_vec())),
            Arc::new({
                let mut proto = wa::Message::default();
                proto.message_history_notice = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::MessageHistoryNotice::default();
                    proto.message_history_metadata = waproto::protobuf::MessageField::some({
                        let mut proto = wa::message::MessageHistoryMetadata::default();
                        proto.message_count = Some(1);
                        proto.oldest_message_timestamp_in_bundle = Some(900);
                        proto
                    });
                    proto
                });
                proto
            }),
            "SYNTHETIC-BUNDLE-ID".into(),
            "SYNTHETIC-NOTICE-ID".into(),
            1,
        );
        assert_eq!(
            upload_token.prepared_upload(),
            Some(b"synthetic-compressed-history".as_slice())
        );
        assert_ne!(upload_token, token);
        assert_eq!(upload_token.recipients, vec![receiver]);
        assert!(upload_token.fits_current_limits(
            GroupHistoryLimits {
                max_messages: 1,
                time_window_seconds: 200
            },
            1000
        ));
        assert!(!upload_token.fits_current_limits(
            GroupHistoryLimits {
                max_messages: 1,
                time_window_seconds: 200
            },
            1101
        ));
        assert!(!format!("{upload_token:?}").contains("synthetic-compressed-history"));
    }

    #[test]
    fn retransmitted_bundle_must_fit_current_count_and_time_window() {
        use waproto::whatsapp as wa;

        let make_bundle = |count: Option<i64>, oldest: Option<i64>| {
            let mut proto = wa::Message::default();
            proto.message_history_bundle = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::MessageHistoryBundle::default();
                proto.message_history_metadata = waproto::protobuf::MessageField::some({
                    let mut proto = wa::message::MessageHistoryMetadata::default();
                    proto.message_count = count;
                    proto.oldest_message_timestamp_in_bundle = oldest;
                    proto
                });
                proto
            });
            proto
        };
        let limits = GroupHistoryLimits {
            max_messages: 2,
            time_window_seconds: 200,
        };

        assert!(group_history_bundle_fits_current_limits(
            &make_bundle(Some(2), Some(900)),
            limits,
            1000,
        ));
        assert!(!group_history_bundle_fits_current_limits(
            &make_bundle(Some(3), Some(900)),
            limits,
            1000,
        ));
        assert!(!group_history_bundle_fits_current_limits(
            &make_bundle(Some(2), Some(799)),
            limits,
            1000,
        ));
        assert!(!group_history_bundle_fits_current_limits(
            &make_bundle(Some(2), None),
            limits,
            1000,
        ));
    }

    #[test]
    fn history_permission_matches_wa_web_role_and_member_mode_gate() {
        assert!(can_current_user_share_history(ParticipantType::Admin, None));
        assert!(can_current_user_share_history(
            ParticipantType::SuperAdmin,
            None
        ));
        assert!(can_current_user_share_history(
            ParticipantType::Member,
            Some(MemberShareHistoryMode::AllMemberShare)
        ));
        assert!(!can_current_user_share_history(
            ParticipantType::Member,
            None
        ));
        assert!(!can_current_user_share_history(
            ParticipantType::Member,
            Some(MemberShareHistoryMode::AdminShare)
        ));
    }

    #[test]
    fn message_selection_enforces_group_time_and_count_bounds() {
        use waproto::whatsapp as wa;

        let group = wacore_binary::Jid::new("120363000000000001", wacore_binary::Server::Group);
        let other_group =
            wacore_binary::Jid::new("120363000000000002", wacore_binary::Server::Group);
        let make_message = |id: &str, remote: &wacore_binary::Jid, timestamp| {
            let mut proto = wa::WebMessageInfo::default();
            proto.key = waproto::protobuf::MessageField::some({
                let mut proto = wa::MessageKey::default();
                proto.remote_jid = Some(remote.to_string());
                proto.id = Some(id.into());
                proto
            });
            proto.message = waproto::protobuf::MessageField::some({
                let mut proto = wa::Message::default();
                proto.conversation = Some("synthetic test message".into());
                proto
            });
            proto.message_timestamp = Some(timestamp);
            proto.status = Some(wa::web_message_info::Status::SERVER_ACK);
            proto
        };
        let mut private = make_message("latest", &group, 950);
        private
            .message
            .as_option_mut()
            .unwrap()
            .message_context_info = waproto::protobuf::MessageField::some({
            let mut proto = wa::MessageContextInfo::default();
            proto.message_secret = Some(wacore::types::byte_roles::TcToken::from_vec(
                b"synthetic-secret".to_vec(),
            ));
            proto.reporting_token_version = Some(1);
            proto
        });
        private.starred = Some(true);
        private.labels = vec!["private-label".into()];
        private.message_secret = Some(wacore::types::byte_roles::TcToken::from_vec(
            b"private-secret".to_vec(),
        ));
        private.message_add_ons.push(wa::MessageAddOn::default());
        let messages = vec![
            make_message("old", &group, 799),
            make_message("oldest-in-window", &group, 800),
            make_message("newer", &group, 900),
            private,
            make_message("future", &group, 1001),
            make_message("other-group", &other_group, 999),
        ];

        let post_join = select_group_history_messages_before(
            &group,
            &[
                make_message("expired", &group, 850),
                make_message("eligible", &group, 920),
            ],
            1000,
            940,
            GroupHistoryLimits {
                max_messages: 10,
                time_window_seconds: 100,
            },
        )
        .unwrap();
        assert_eq!(post_join.messages.len(), 1);

        let selected = select_group_history_messages(
            &group,
            &messages,
            1000,
            GroupHistoryLimits {
                max_messages: 2,
                time_window_seconds: 200,
            },
        )
        .unwrap();
        assert_eq!(selected.oldest_timestamp, 900);
        assert_eq!(selected.messages.len(), 2);
        assert_eq!(
            selected.messages[0]
                .key
                .as_option()
                .and_then(|key| key.id.as_deref()),
            Some("latest")
        );
        assert_eq!(
            selected.messages[1]
                .key
                .as_option()
                .and_then(|key| key.id.as_deref()),
            Some("newer")
        );
        assert_eq!(selected.messages[0].starred, None);
        assert!(selected.messages[0].labels.is_empty());
        assert_eq!(selected.messages[0].message_secret, None);
        assert!(selected.messages[0].message_add_ons.is_empty());
        assert_eq!(
            selected.messages[0]
                .message
                .as_option()
                .and_then(|message| message.message_context_info.as_option())
                .and_then(|context| context.message_secret.as_deref()),
            Some(b"synthetic-secret".as_slice())
        );
        assert!(
            select_group_history_messages(
                &group,
                &messages,
                1000,
                GroupHistoryLimits {
                    max_messages: 0,
                    time_window_seconds: 200,
                },
            )
            .is_none()
        );
    }

    #[test]
    fn selection_dedup_state_stays_within_the_policy_limit() {
        use waproto::whatsapp as wa;

        let group = wacore_binary::Jid::new("120363000000000001", wacore_binary::Server::Group);
        let make_message = |id: &str, timestamp| {
            let mut proto = wa::WebMessageInfo::default();
            proto.key = waproto::protobuf::MessageField::some({
                let mut proto = wa::MessageKey::default();
                proto.remote_jid = Some(group.to_string());
                proto.id = Some(id.into());
                proto
            });
            proto.message = waproto::protobuf::MessageField::some({
                let mut proto = wa::Message::default();
                proto.conversation = Some("synthetic text".into());
                proto
            });
            proto.message_timestamp = Some(timestamp);
            proto.status = Some(wa::web_message_info::Status::SERVER_ACK);
            proto
        };
        // More unique eligible IDs than the limit: only the newest two
        // survive, and a duplicate of an evicted ID is admitted as new
        // (same ID means the same logical message).
        let messages = vec![
            make_message("evicted", 800),
            make_message("kept-1", 900),
            make_message("kept-2", 950),
            make_message("evicted", 960),
        ];
        let selected = select_group_history_messages(
            &group,
            &messages,
            1000,
            GroupHistoryLimits {
                max_messages: 2,
                time_window_seconds: 200,
            },
        )
        .unwrap();
        let ids: Vec<_> = selected
            .messages
            .iter()
            .map(|message| {
                message
                    .key
                    .as_option()
                    .and_then(|key| key.id.clone())
                    .unwrap_or_default()
            })
            .collect();
        assert_eq!(ids, vec!["evicted", "kept-2"]);
        assert_eq!(selected.oldest_timestamp, 950);
    }

    #[test]
    fn history_text_admission_checks_borrowed_payload_and_context() {
        use waproto::whatsapp as wa;

        let mut content = {
            let mut proto = wa::Message::default();
            proto.conversation = Some("synthetic text".into());
            proto
        };
        assert!(is_shareable_history_text(&content));
        for context in [wa::MessageContextInfo::default(), {
            let mut proto = wa::MessageContextInfo::default();
            proto.message_secret = Some(vec![7; 32]);
            proto.reporting_token_version = Some(1);
            proto
        }] {
            content.message_context_info = waproto::protobuf::MessageField::some(context);
            assert!(is_shareable_history_text(&content));
        }
        for context in [
            {
                let mut proto = wa::MessageContextInfo::default();
                proto.padding_bytes = Some(Vec::new());
                proto
            },
            {
                let mut proto = wa::MessageContextInfo::default();
                proto.support_payload = Some("private".into());
                proto
            },
            {
                let mut proto = wa::MessageContextInfo::default();
                proto.limit_sharing = waproto::protobuf::MessageField::some(Default::default());
                proto
            },
            {
                let mut proto = wa::MessageContextInfo::default();
                proto.tee_context_anchor_message_id = Some(String::new());
                proto
            },
            {
                let mut proto = wa::MessageContextInfo::default();
                proto.acp2_setting = waproto::protobuf::MessageField::some(Default::default());
                proto
            },
        ] {
            content.message_context_info = waproto::protobuf::MessageField::some(context);
            assert!(!is_shareable_history_text(&content));
        }
        content.message_context_info = waproto::protobuf::MessageField::none();
        content.ephemeral_message = waproto::protobuf::MessageField::some(Default::default());
        assert!(!is_shareable_history_text(&content));
        content.ephemeral_message = waproto::protobuf::MessageField::some({
            let mut proto = wa::message::FutureProofMessage::default();
            proto.message = waproto::protobuf::MessageField::some({
                let mut proto = wa::Message::default();
                proto.conversation = Some("private nested text".repeat(4096));
                proto
            });
            proto
        });
        assert!(!is_shareable_history_text(&content));
        content.ephemeral_message = waproto::protobuf::MessageField::none();
        content.conversation = Some(String::new());
        assert!(!is_shareable_history_text(&content));
    }

    #[test]
    fn new_capture_message_fields_are_not_forwarded_as_plain_history_text() {
        // conversation="x" plus an empty field 132 through 141. Presence of
        // the new payload is enough to reject it from the text-only path.
        for tag in [0xa2, 0xaa, 0xb2, 0xba, 0xc2, 0xca, 0xd2, 0xda, 0xe2, 0xea] {
            let content = waproto::codec::message_decode(&[0x0a, 1, b'x', tag, 8, 0]).unwrap();
            assert!(!is_shareable_history_text(&content));
        }
        // Field 22 in context info is significant even when explicitly false.
        for flag in [0, 1] {
            let content =
                waproto::codec::message_decode(&[0x0a, 1, b'x', 0x9a, 2, 3, 0xb0, 1, flag])
                    .unwrap();
            assert!(!is_shareable_history_text(&content));
        }
    }

    #[test]
    fn selection_preserves_first_eligible_duplicate_and_newest_ties() {
        use waproto::whatsapp as wa;

        let group = wacore_binary::Jid::new("120363000000000001", wacore_binary::Server::Group);
        let make_message = |id: &str, timestamp| {
            let mut proto = wa::WebMessageInfo::default();
            proto.key = waproto::protobuf::MessageField::some({
                let mut proto = wa::MessageKey::default();
                proto.remote_jid = Some(group.to_string());
                proto.id = Some(id.into());
                proto
            });
            proto.message = waproto::protobuf::MessageField::some({
                let mut proto = wa::Message::default();
                proto.conversation = Some(id.into());
                proto
            });
            proto.message_timestamp = Some(timestamp);
            proto.status = Some(wa::web_message_info::Status::SERVER_ACK);
            proto
        };
        let archive = [
            make_message("duplicate", 799),
            make_message("duplicate", 950),
            make_message("duplicate", 999),
            make_message("earlier-tie", 950),
            make_message("later-tie", 950),
        ];
        let selected = select_group_history_messages(
            &group,
            &archive,
            1000,
            GroupHistoryLimits {
                max_messages: 3,
                time_window_seconds: 200,
            },
        )
        .unwrap();
        assert_eq!(selected.oldest_timestamp, 950);
        assert_eq!(selected.messages.len(), 3);
        assert_eq!(selected.messages[0].message_timestamp, Some(950));
        assert_eq!(selected.messages[0].key, archive[4].key);
        assert_eq!(selected.messages[1].key, archive[3].key);
        assert_eq!(selected.messages[2].key, archive[1].key);
        let selected = select_group_history_messages(
            &group,
            &archive,
            1000,
            GroupHistoryLimits {
                max_messages: 1,
                time_window_seconds: 200,
            },
        )
        .unwrap();
        assert_eq!(selected.messages[0].key, archive[4].key);
    }

    #[test]
    fn selection_refuses_nested_bundles_unsent_messages_and_expired_content() {
        use waproto::whatsapp as wa;
        let group = wacore_binary::Jid::new("120363000000000001", wacore_binary::Server::Group);
        let make_message = |id: &str| {
            let mut proto = wa::WebMessageInfo::default();
            proto.key = waproto::protobuf::MessageField::some({
                let mut proto = wa::MessageKey::default();
                proto.remote_jid = Some(group.to_string());
                proto.id = Some(id.into());
                proto.from_me = Some(true);
                proto
            });
            proto.message = waproto::protobuf::MessageField::some({
                let mut proto = wa::Message::default();
                proto.conversation = Some("synthetic text".into());
                proto
            });
            proto.message_timestamp = Some(950);
            proto.status = Some(wa::web_message_info::Status::SERVER_ACK);
            proto
        };
        let mut nested = make_message("nested");
        nested.message = waproto::protobuf::MessageField::some({
            let mut proto = wa::Message::default();
            proto.conversation = Some("synthetic text".into());
            proto.message_history_bundle = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::MessageHistoryBundle::default();
                proto.media_key = Some(wacore::types::byte_roles::TcToken::from_vec(
                    b"SYNTHETIC-OTHER-KEY".to_vec(),
                ));
                proto
            });
            proto
        });
        let mut pending = make_message("pending");
        pending.status = Some(wa::web_message_info::Status::PENDING);
        let mut failed = make_message("failed");
        failed.status = Some(wa::web_message_info::Status::ERROR);
        let mut expired = make_message("expired");
        expired.ephemeral_expiration_timestamp = Some(999);
        let mut expiring = make_message("expiring");
        expiring.ephemeral_expiration_timestamp = Some(1010);
        let mut timed = make_message("timed");
        timed.ephemeral_start_timestamp = Some(1000);
        timed.ephemeral_duration = Some(10);
        let mut incomplete = make_message("incomplete");
        incomplete.ephemeral_start_timestamp = Some(1000);
        let mut unknown = make_message("unknown-status");
        unknown.status = None;
        let selected = select_group_history_messages(
            &group,
            &[
                nested,
                pending,
                failed,
                expired,
                expiring,
                timed,
                incomplete,
                unknown,
                make_message("safe"),
            ],
            1000,
            GroupHistoryLimits {
                max_messages: 100,
                time_window_seconds: 200,
            },
        )
        .unwrap();
        assert_eq!(selected.messages.len(), 1);
        assert_eq!(
            selected.messages[0].key.as_option().unwrap().id.as_deref(),
            Some("safe")
        );
    }

    #[tokio::test]
    async fn group_history_policy_rejects_conflicting_duplicate_properties() {
        let account = account_snapshot(&[]).await;
        let code = abprops::group::GROUP_HISTORY_SEND_GROUP_LEVEL.code;
        let conflicting = group_props(&[(code, "0"), (code, "1")]);
        assert!(resolve_group_history_limits(&account, &conflicting).is_err());
        let identical = group_props(&[(code, "1"), (code, "1")]);
        assert!(resolve_group_history_limits(&account, &identical).is_ok());
    }

    #[tokio::test]
    async fn account_sender_gate_and_nondefault_account_window_override_group_values() {
        let account = account_snapshot(&[
            (abprops::web::GROUP_HISTORY_SEND.code, "1"),
            (
                abprops::web::GROUP_HISTORY_MESSAGES_TIME_LIMIT_SECS.code,
                "3600",
            ),
            (abprops::web::GROUP_HISTORY_MESSAGE_COUNT_LIMIT.code, "37"),
        ])
        .await;
        let group = group_props(&[
            (abprops::group::GROUP_HISTORY_SEND_GROUP_LEVEL.code, "0"),
            (
                abprops::group::GROUP_HISTORY_MESSAGES_TIME_LIMIT_SECS_GROUP_LEVEL.code,
                "7200",
            ),
        ]);

        assert_eq!(
            resolve_group_history_limits(&account, &group),
            Ok(GroupHistoryLimits {
                max_messages: 37,
                time_window_seconds: 3600,
            })
        );
    }

    #[tokio::test]
    async fn group_sender_override_preserves_account_window_default() {
        let account = account_snapshot(&[]).await;
        let group = group_props(&[
            (abprops::group::GROUP_HISTORY_SEND_GROUP_LEVEL.code, "true"),
            (
                abprops::group::GROUP_HISTORY_MESSAGES_TIME_LIMIT_SECS_GROUP_LEVEL.code,
                "86400",
            ),
        ]);

        assert_eq!(
            resolve_group_history_limits(&account, &group),
            Ok(GroupHistoryLimits {
                max_messages: 100,
                time_window_seconds: u64::try_from(
                    account
                        .get_int(abprops::web::GROUP_HISTORY_MESSAGES_TIME_LIMIT_SECS)
                        .unwrap(),
                )
                .unwrap(),
            })
        );
    }

    // WhatsApp 2.3000.1052559453: WAWebGroupHistoryGating and both identical
    // WAWebRetrieveMessagesForBundle definitions read the account window directly.
    // The group window remains catalogued but is not consulted on this path.
    #[tokio::test]
    async fn account_history_windows_do_not_fall_back_to_group_window() {
        let group = group_props(&[
            (abprops::group::GROUP_HISTORY_SEND_GROUP_LEVEL.code, "1"),
            (
                abprops::group::GROUP_HISTORY_MESSAGES_TIME_LIMIT_SECS_GROUP_LEVEL.code,
                "7200",
            ),
        ]);
        for window in ["1209600", "2592000"] {
            let account = account_snapshot(&[(
                abprops::web::GROUP_HISTORY_MESSAGES_TIME_LIMIT_SECS.code,
                window,
            )])
            .await;
            let limits = resolve_group_history_limits(&account, &group).unwrap();
            assert_eq!(limits.time_window_seconds, window.parse::<u64>().unwrap());
        }
    }

    #[tokio::test]
    async fn disabled_unknown_and_malformed_authorization_fail_closed() {
        let account = account_snapshot(&[]).await;
        let group = group_props(&[]);
        assert_eq!(
            resolve_group_history_limits(&account, &group),
            Err(GroupHistoryPolicyError::SharingDisabled)
        );
        assert_eq!(
            resolve_group_history_limits(
                &account,
                &GroupPropsResponse {
                    hash: None,
                    experiment_props: Vec::new(),
                }
            ),
            Err(GroupHistoryPolicyError::GroupPropsUnavailable)
        );
        assert_eq!(
            resolve_group_history_limits(
                &account,
                &group_props(&[(abprops::group::GROUP_HISTORY_SEND_GROUP_LEVEL.code, "maybe")])
            ),
            Err(GroupHistoryPolicyError::InvalidGroupProp(
                "group_history_send_group_level"
            ))
        );

        let malformed_account =
            account_snapshot(&[(abprops::web::GROUP_HISTORY_SEND.code, "maybe")]).await;
        assert_eq!(
            resolve_group_history_limits(
                &malformed_account,
                &group_props(&[(abprops::group::GROUP_HISTORY_SEND_GROUP_LEVEL.code, "1")])
            ),
            Err(GroupHistoryPolicyError::InvalidAccountProp(
                "group_history_send"
            ))
        );
    }

    #[tokio::test]
    async fn account_props_not_applied_in_current_generation_fail_closed() {
        let cache = AbPropsCache::new();
        let account = cache.snapshot().await;
        let group = group_props(&[(abprops::group::GROUP_HISTORY_SEND_GROUP_LEVEL.code, "1")]);
        assert_eq!(
            resolve_group_history_limits(&account, &group),
            Err(GroupHistoryPolicyError::AccountPropsUnavailable)
        );
        assert_eq!(
            resolve_group_history_post_join_limits(&account, &group),
            Err(GroupHistoryPolicyError::AccountPropsUnavailable)
        );
    }

    #[tokio::test]
    async fn post_join_limits_require_after_join_gate_and_new_user_threshold() {
        let disabled = account_snapshot(&[]).await;
        assert_eq!(
            resolve_group_history_post_join_limits(&disabled, &group_props(&[])),
            Err(GroupHistoryPolicyError::SharingDisabled)
        );

        let account_enabled =
            account_snapshot(&[(abprops::web::GROUP_HISTORY_SEND_AFTER_JOIN.code, "1")]).await;
        let resolved = resolve_group_history_post_join_limits(&account_enabled, &group_props(&[]))
            .expect("account post-join flag should enable sharing");
        assert!(resolved.new_user_threshold_seconds > 0);
        assert!(resolved.limits.max_messages > 0);

        let group_enabled = group_props(&[(
            abprops::group::GROUP_HISTORY_SEND_AFTER_JOIN_GROUP_LEVEL.code,
            "1",
        )]);
        assert!(resolve_group_history_post_join_limits(&disabled, &group_enabled).is_ok());

        let zero_threshold = account_snapshot(&[
            (abprops::web::GROUP_HISTORY_SEND_AFTER_JOIN.code, "1"),
            (
                abprops::web::GROUP_HISTORY_NEW_USER_THRESHOLD_SECS.code,
                "0",
            ),
        ])
        .await;
        assert_eq!(
            resolve_group_history_post_join_limits(&zero_threshold, &group_props(&[])),
            Err(GroupHistoryPolicyError::InvalidLimit(
                "group_history_new_user_threshold_secs"
            ))
        );
    }

    #[test]
    fn can_current_user_share_post_join_history_enforces_announcement_subgroup_rule() {
        use crate::features::groups::SubgroupKind;
        assert!(can_current_user_share_post_join_history(
            ParticipantType::Admin,
            SubgroupKind::Announcement,
            None
        ));
        assert!(can_current_user_share_post_join_history(
            ParticipantType::SuperAdmin,
            SubgroupKind::Announcement,
            None
        ));
        assert!(can_current_user_share_post_join_history(
            ParticipantType::Member,
            SubgroupKind::Regular,
            Some(MemberShareHistoryMode::AllMemberShare)
        ));
        assert!(!can_current_user_share_post_join_history(
            ParticipantType::Member,
            SubgroupKind::Announcement,
            Some(MemberShareHistoryMode::AllMemberShare)
        ));
        assert!(!can_current_user_share_post_join_history(
            ParticipantType::Member,
            SubgroupKind::Regular,
            Some(MemberShareHistoryMode::AdminShare)
        ));
    }
}
