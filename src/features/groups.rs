use crate::client::Client;
use crate::features::group_history::{
    GroupHistoryDelivery, GroupHistoryDeliveryStage, GroupHistoryLimits, GroupHistoryPayload,
    GroupHistoryPolicyError, GroupHistoryPostJoinLimits, GroupHistoryRetryToken,
    GroupHistoryShareKind, GroupHistoryShareOutcome, GroupHistorySkipReason,
    can_current_user_share_history, can_current_user_share_post_join_history,
    resolve_group_history_limits, resolve_group_history_post_join_limits,
    select_group_history_messages, select_group_history_messages_before,
};
use crate::features::mex::{MexError, mex_request};
use crate::request::{IqError, RejectionStanza};
use crate::retry::RetryPrepareError;
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;
use thiserror::Error;
use wacore::client::context::GroupRoutingInfo;
use wacore::download::MediaType;
#[cfg(test)]
use wacore::download::{FileEncSha256, FileSha256, MediaKey};
pub use wacore::iq::contacts::SetProfilePictureResponse;
use wacore::iq::contacts::SetProfilePictureSpec;
use wacore::iq::groups::{
    AcceptGroupInviteIq, AcceptGroupInviteV4Iq, AcknowledgeGroupIq, AddParticipantsIq,
    BatchGetGroupInfoIq, BatchGetGroupOverviewIq, CancelMembershipRequestsIq, DemoteParticipantsIq,
    GetGroupInviteInfoIq, GetGroupInviteLinkIq, GetGroupProfilePicturesIq, GetMembershipRequestsIq,
    GetReportedGroupMessagesIq, GroupCreateIq, GroupMetadataOutcome, GroupMetadataResponse,
    GroupParticipantResponse, GroupParticipatingOverviewIq, GroupParticipatingRefreshIq,
    GroupQueryIq, LeaveGroupIq, MembershipRequestActionIq, PromoteParticipantsIq,
    RemoveParticipantsIncludingLinkedGroupsIq, RemoveParticipantsIq, ReportGroupMessagesIq,
    RevokeRequestCodeIq, SetAllowAdminReportsIq, SetGroupAnnouncementIq, SetGroupDescriptionIq,
    SetGroupEphemeralIq, SetGroupHistoryIq, SetGroupLockedIq, SetGroupMembershipApprovalIq,
    SetGroupSubjectIq, SetMemberAddModeIq, SetNoFrequentlyForwardedIq, normalize_participants,
};
use wacore::iq::mex_operations::update_group_property;
use wacore::iq::props::GroupPropsSpec;
use wacore::stanza::groups::GroupParticipantInfo;
use wacore::types::byte_roles::GroupRetirementToken;
use wacore::types::message::AddressingMode;
use wacore_binary::{Jid, JidExt as _};
use waproto::whatsapp as wa;

use flate2::Compression;
use flate2::write::ZlibEncoder;

use wacore::iq::groups::BatchGroupMetadataResult as RawBatchResult;
use wacore::iq::groups::BatchGroupOverviewResult as RawOverviewBatchResult;
pub use wacore::iq::groups::{
    CommunityCreateSettings, GroupAppealStatus, GroupCreateOptions, GroupCreationKind,
    GroupDescription, GroupEphemeralSettings, GroupJoinError, GroupMessageReporter,
    GroupParticipantDetails, GroupParticipantOptions, GroupPictureEntry, GroupProfilePicture,
    GroupProfilePictureOutcome, GroupSubject, GrowthLockInfo, InviteInfoError, JoinGroupResult,
    MemberAddMode, MemberLinkMode, MemberShareHistoryMode, MembershipApprovalMode,
    MembershipRequest, ParticipantChangeResponse, ParticipantType, PictureType,
    ReportedGroupMessage, ReportedGroupMessages,
};

/// Error returned by group operations (metadata queries, participant and
/// settings mutations, invites, profile pictures).
#[derive(Error)]
#[non_exhaustive]
pub enum GroupError {
    /// A `w:g2` IQ to the server failed (transport, timeout, server rejection).
    #[error("{0}")]
    Iq(#[from] IqError),
    /// A MEX (GraphQL) group-property mutation failed.
    #[error("{0}")]
    Mex(#[from] MexError),
    /// Picture data was empty; use the dedicated removal operation instead.
    #[error("picture data cannot be empty; use remove_profile_picture instead")]
    EmptyPicture,
    /// The request was malformed (e.g. empty invite code, batch over the limit,
    /// expired V4 invite, non-group JID where one is required).
    #[error("invalid group request: {0}")]
    InvalidRequest(String),
    /// The server refused a description update because the `prev` token no
    /// longer matches the group's current description: another device changed
    /// it first. Distinct from a permission refusal, so a caller can re-read
    /// the description and retry instead of giving up.
    #[error("the group description changed since it was read")]
    DescriptionConflict,
    /// Catch-all for internal failures (LID/PN resolution, the protocol-message
    /// send path behind `update_member_label`, cache plumbing).
    #[error("{0}")]
    Internal(#[source] Box<dyn std::error::Error + Send + Sync>),
}

#[derive(thiserror::Error)]
#[error("group query failed on a shared attempt: {0}")]
struct SharedGroupQueryFailed(String);

impl std::fmt::Debug for SharedGroupQueryFailed {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

/// Why a participating-groups refresh did not complete. Every variant means
/// the caller must leave the groups dirty bit set: cleaning it would tell the
/// server this client holds rosters it does not hold.
#[derive(Debug, thiserror::Error)]
pub(crate) enum GroupRefreshError {
    #[error("{0}")]
    Iq(#[from] IqError),
    #[error("{0}")]
    Store(#[from] GroupMetadataStoreError),
    #[error("group refresh incomplete: {0}")]
    Incomplete(&'static str),
    #[error("group refresh aborted: connection scope no longer current")]
    StaleScope,
}

fn bulk_result_id(result: &RawBatchResult) -> &Jid {
    match result {
        RawBatchResult::Full(info) => &info.id,
        RawBatchResult::Truncated { id, .. } => id,
        RawBatchResult::Forbidden(id) | RawBatchResult::NotFound(id) => id,
    }
}

#[derive(Debug)]
enum BulkRowError {
    Conflict(&'static str),
    Phones(Vec<(Jid, Box<recovery_state::PendingAliases>)>),
}

/// Collapse identical duplicate rows to their first occurrence and reject
/// conflicting rows for one group, before anything publishes. One copy of
/// the check serves both bulk answers.
#[inline(never)]
fn checked_bulk_rows(
    rows: Vec<RawBatchResult>,
    conflict: &'static str,
) -> Result<Vec<RawBatchResult>, BulkRowError> {
    // A conflicting duplicate elsewhere in the batch must not discard
    // evidence that a later reply could omit.
    let mut first_index: HashMap<Jid, usize> = HashMap::with_capacity(rows.len());
    let mut phones: Vec<(Jid, Box<recovery_state::PendingAliases>)> = Vec::new();
    for row in &rows {
        let RawBatchResult::Full(info) = row else {
            continue;
        };
        let Err(pending) = Groups::validate_retry_phones(info) else {
            continue;
        };
        let first = *first_index.entry(info.id.clone()).or_insert(phones.len());
        if let Some((_, existing)) = phones.get_mut(first) {
            existing.lids.extend(pending.lids);
            existing.phones.extend(pending.phones);
        } else {
            phones.push((info.id.clone(), pending));
        }
    }
    if !phones.is_empty() {
        return Err(BulkRowError::Phones(phones));
    }
    let mut deduped: Vec<RawBatchResult> = Vec::with_capacity(rows.len());
    for row in rows {
        let first = *first_index
            .entry(bulk_result_id(&row).clone())
            .or_insert(deduped.len());
        if first == deduped.len() {
            deduped.push(row);
        } else if !same_bulk_outcome(&deduped[first], &row) {
            return Err(BulkRowError::Conflict(conflict));
        }
    }
    Ok(deduped)
}

/// Whether two rows for one group agree on everything publication uses:
/// variant, roster with wire phone numbers, addressing mode, and the
/// announcement/parent-group flags. Participant order is not part of the
/// outcome: duplicate containers owe no ordering stability, so the roster
/// compares as a multiset and only a true contradiction fails the refresh.
#[inline(never)]
fn same_bulk_outcome(left: &RawBatchResult, right: &RawBatchResult) -> bool {
    match (left, right) {
        (RawBatchResult::Full(left), RawBatchResult::Full(right)) => {
            if left.addressing_mode != right.addressing_mode
                || left.is_default_sub_group != right.is_default_sub_group
                || left.is_parent_group != right.is_parent_group
                || left.participants.len() != right.participants.len()
            {
                return false;
            }
            let mut unmatched: HashMap<(&Jid, &Option<Jid>), usize> =
                HashMap::with_capacity(left.participants.len());
            for participant in &left.participants {
                *unmatched
                    .entry((&participant.jid, &participant.phone_number))
                    .or_default() += 1;
            }
            right.participants.iter().all(|participant| {
                match unmatched.get_mut(&(&participant.jid, &participant.phone_number)) {
                    Some(count) if *count > 0 => {
                        *count -= 1;
                        true
                    }
                    _ => false,
                }
            })
        }
        (
            RawBatchResult::Truncated {
                size: left_size,
                is_parent_group: left_parent,
                ..
            },
            RawBatchResult::Truncated {
                size: right_size,
                is_parent_group: right_parent,
                ..
            },
        ) => left_size == right_size && left_parent == right_parent,
        (RawBatchResult::Forbidden(left), RawBatchResult::Forbidden(right))
        | (RawBatchResult::NotFound(left), RawBatchResult::NotFound(right)) => left == right,
        _ => false,
    }
}

/// Cumulative participant-count budget for one truncated-refetch batch,
/// matching WA Web `WAWebQueryAndUpdateGroupMetadataJob` (5e4).
const TRUNCATED_REFETCH_PARTICIPANT_BUDGET: u32 = 50_000;

/// One truncated row awaiting refetch, with the parent-group bit its
/// container carried: the refetch answers as a regular group, so the bit
/// travels with the entry and is re-applied before publishing.
struct TruncatedRefetch {
    id: Jid,
    size: u32,
    is_parent_group: bool,
}

/// Split truncated entries into sequential refetch batches bounded by both
/// cumulative participant count and [`BATCH_GROUP_INFO_LIMIT`] groups.
#[inline(never)]
fn truncated_refetch_batches(truncated: Vec<TruncatedRefetch>) -> Vec<Vec<TruncatedRefetch>> {
    let mut batches = Vec::new();
    let mut batch: Vec<TruncatedRefetch> = Vec::new();
    let mut participants_in_batch: u32 = 0;
    for entry in truncated {
        if !batch.is_empty()
            && (participants_in_batch.saturating_add(entry.size)
                > TRUNCATED_REFETCH_PARTICIPANT_BUDGET
                || batch.len() >= wacore::iq::groups::BATCH_GROUP_INFO_LIMIT)
        {
            batches.push(std::mem::take(&mut batch));
            participants_in_batch = 0;
        }
        participants_in_batch = participants_in_batch.saturating_add(entry.size);
        batch.push(entry);
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

#[derive(thiserror::Error)]
pub(crate) enum GroupMetadataStoreError {
    #[error("notification scope is no longer current")]
    StaleScope,
    #[error("group metadata does not match the peer's confirmed roster")]
    StalePatchBase,
    #[error("group metadata read timed out")]
    ReadTimeout,
    #[error("corrupt group metadata for {jid}: {source}")]
    Corrupt {
        jid: Jid,
        #[source]
        source: serde_json::Error,
    },
    #[error("Failed to serialize group metadata for {jid}: {source}")]
    Serialize {
        jid: Jid,
        #[source]
        source: serde_json::Error,
    },
    #[error("Failed to persist group metadata for {jid}: {source}")]
    Persist {
        jid: Jid,
        #[source]
        source: wacore::store::error::StoreError,
    },
    #[error("{0}")]
    Store(#[from] wacore::store::error::StoreError),
}

impl std::fmt::Debug for GroupMetadataStoreError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl std::fmt::Debug for GroupError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

/// Typed category for a store failure, safe to log. Backend message text
/// never reaches the log through this. I/O errors keep their kind and OS
/// code through [`wacore::diagnostics::ErrorSummary`].
#[inline(never)]
pub(crate) fn store_failure_reason(error: &wacore::store::error::StoreError) -> String {
    use wacore::store::error::StoreError;

    match error {
        StoreError::Io(io) => format!("io {}", wacore::diagnostics::ErrorSummary(io)),
        StoreError::Serialization(_) => "serialization".into(),
        StoreError::Validation(_) | StoreError::InvalidMessageSecret(_) => "validation".into(),
        StoreError::Connection(_)
        | StoreError::Database(_)
        | StoreError::RetriesExhausted { .. } => "database".into(),
        StoreError::Migration(_) => "migration".into(),
        StoreError::InvalidConfig(_) => "configuration".into(),
        StoreError::DeviceNotFound(_) => "not found".into(),
        _ => "storage".into(),
    }
}

/// Typed category for a group metadata publish failure, safe to log
/// alongside an observed JID. The raw error can carry the snapshot JID,
/// whose legacy form embeds a creator phone number, and arbitrary backend
/// validation text, so neither is ever formatted here.
#[inline(never)]
pub(crate) fn publish_failure_reason(error: &GroupMetadataStoreError) -> String {
    match error {
        GroupMetadataStoreError::StaleScope => "stale scope".into(),
        GroupMetadataStoreError::StalePatchBase => "stale group metadata".into(),
        GroupMetadataStoreError::ReadTimeout => "read timeout".into(),
        GroupMetadataStoreError::Corrupt { .. } => "corrupt".into(),
        GroupMetadataStoreError::Serialize { .. } => "serialization".into(),
        GroupMetadataStoreError::Persist { source, .. } => store_failure_reason(source),
        GroupMetadataStoreError::Store(source) => store_failure_reason(source),
    }
}

/// Typed category for a sender-key retirement failure, safe to log
/// alongside an observed JID. Raw backend text never reaches the log.
#[inline(never)]
pub(crate) fn sender_key_failure_reason(error: &crate::client::SenderKeyResetError) -> String {
    use crate::client::SenderKeyResetError;

    match error {
        SenderKeyResetError::Store(source) => store_failure_reason(source),
        SenderKeyResetError::FallbackRead { .. } => "fallback read".into(),
        SenderKeyResetError::FallbackWrite { .. } => "fallback write".into(),
    }
}

/// Typed category for a group-cache eviction failure, safe to log beside
/// an observed JID. The summary walks typed sources only.
pub(crate) fn cache_failure_reason(error: &wacore::store::cache::CacheError) -> String {
    format!("cache {}", wacore::diagnostics::ErrorSummary(error))
}

fn intent_unsupported(error: &wacore::store::error::StoreError) -> bool {
    matches!(error, wacore::store::error::StoreError::Io(io) if io.kind() == std::io::ErrorKind::Unsupported)
}

/// Outcome of adding group members and optionally sharing consumer-provided
/// group history with the successful, explicitly opted-in receivers.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct GroupHistoryAddResult {
    /// Per-participant outcomes from the normal add operation.
    pub participants: Vec<ParticipantChangeResponse>,
    /// Truthful status for history sharing, independent from add success.
    pub history_share: GroupHistoryShareOutcome,
}

pub(crate) struct GroupHistorySendContext {
    pub(crate) metadata: GroupMetadata,
    pub(crate) limits: GroupHistoryLimits,
    pub(crate) post_join_window: Option<(u64, std::num::NonZeroU64)>,
}

/// A history share prepared up to (and including) upload, independent of
/// the future that drove it. Hold this value across cancellation: unlike
/// the combined [`Groups::add_participants_with_history`] future, dropping
/// a future never destroys a `PreparedGroupHistoryShare`, so the caller
/// can always resume with [`Groups::deliver_prepared_history_share`]
/// (borrowed, so the prepared share survives the delivery future too)
/// or [`Groups::retry_group_history`] without adding members again.
/// Treat it as opaque: construct it only through
/// [`Groups::prepare_group_history_share`]. Its `Debug` output redacts
/// the upload's media key, like [`GroupHistoryRetryToken`]: logging a
/// prepared share must never expose the key that decrypts the bundle.
#[derive(Clone)]
#[non_exhaustive]
pub struct PreparedGroupHistoryShare {
    /// Per-participant outcomes from the add step, as in
    /// [`GroupHistoryAddResult::participants`].
    pub participants: Vec<ParticipantChangeResponse>,
    pub(crate) group: Jid,
    pub(crate) recipients: Vec<Jid>,
    pub(crate) upload: crate::upload::UploadResponse,
    pub(crate) notice_message: Arc<wa::Message>,
    pub(crate) bundle_message_id: String,
    pub(crate) notice_message_id: String,
    pub(crate) message_count: usize,
    pub(crate) kind: GroupHistoryShareKind,
    pub(crate) owner_pn: Option<Jid>,
    pub(crate) owner_lid: Option<Jid>,
    delivery: Arc<async_lock::Mutex<GroupHistoryDelivery>>,
}

impl std::fmt::Debug for PreparedGroupHistoryShare {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedGroupHistoryShare")
            .field("recipient_count", &self.recipients.len())
            .field("message_count", &self.message_count)
            .field("media_keys", &"<redacted>")
            .finish()
    }
}

/// Outcome of [`Groups::prepare_group_history_share`]: either ready to
/// deliver, or already settled (terminal skips, preparation failures,
/// and upload failures, which carry a retry token usable with
/// [`Groups::retry_group_history`]).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum HistorySharePreparation {
    Ready(PreparedGroupHistoryShare),
    Settled(GroupHistoryAddResult),
}

#[inline(never)]
pub(crate) fn same_exact_jid(left: &Jid, right: &Jid) -> bool {
    left == right
}

#[inline(never)]
pub(crate) fn same_participant_jid(left: &Jid, right: &Jid) -> bool {
    left.server == right.server && left.user == right.user
}

pub(crate) fn group_participant_matches_jid(participant: &GroupParticipant, jid: &Jid) -> bool {
    same_participant_jid(&participant.jid, jid)
        || participant
            .phone_number
            .as_ref()
            .is_some_and(|phone| same_participant_jid(phone, jid))
        || participant
            .lid
            .as_ref()
            .is_some_and(|lid| same_participant_jid(lid, jid))
}

pub(crate) fn group_history_audience_is_current(
    participants: &[GroupParticipant],
    recipients: &[Jid],
) -> bool {
    !recipients.is_empty()
        && recipients.iter().all(|recipient| {
            participants
                .iter()
                .any(|member| group_participant_matches_jid(member, recipient))
        })
}

pub(crate) fn account_matches_owner(
    device: &wacore::store::Device,
    owner_pn: Option<&Jid>,
    owner_lid: Option<&Jid>,
) -> bool {
    if owner_pn.is_none() && owner_lid.is_none() {
        return false;
    }
    if let (Some(expected), Some(actual)) = (owner_pn, device.pn.as_ref())
        && !same_participant_jid(expected, actual)
    {
        return false;
    }
    if let (Some(expected), Some(actual)) = (owner_lid, device.lid.as_ref())
        && !same_participant_jid(expected, actual)
    {
        return false;
    }
    owner_pn.is_some_and(|expected| {
        device
            .pn
            .as_ref()
            .is_some_and(|actual| same_participant_jid(expected, actual))
    }) || owner_lid.is_some_and(|expected| {
        device
            .lid
            .as_ref()
            .is_some_and(|actual| same_participant_jid(expected, actual))
    })
}

fn is_restricted_history_participant(
    member: &GroupParticipant,
    own_pn: Option<&Jid>,
    own_lid: Option<&Jid>,
) -> bool {
    member.jid.is_bot()
        || member.lid.as_ref().is_some_and(Jid::is_bot)
        || member.phone_number.as_ref().is_some_and(Jid::is_bot)
        || own_pn.is_some_and(|pn| group_participant_matches_jid(member, pn))
        || own_lid.is_some_and(|lid| group_participant_matches_jid(member, lid))
}

fn post_join_recipient_join_time(
    member: &GroupParticipant,
    own_pn: Option<&Jid>,
    own_lid: Option<&Jid>,
    now: u64,
    new_user_threshold_seconds: u64,
) -> Option<u64> {
    if is_restricted_history_participant(member, own_pn, own_lid) {
        return None;
    }
    let join_time = member.details.as_deref()?.join_time?;
    (join_time > 0 && join_time <= now && now - join_time <= new_user_threshold_seconds)
        .then_some(join_time)
}

fn is_post_join_recipient_eligible(
    member: &GroupParticipant,
    own_pn: Option<&Jid>,
    own_lid: Option<&Jid>,
    now: u64,
    new_user_threshold_seconds: u64,
) -> bool {
    member
        .details
        .as_deref()
        .is_some_and(|details| details.group_history_sent != Some(true))
        && post_join_recipient_join_time(member, own_pn, own_lid, now, new_user_threshold_seconds)
            .is_some()
}

// A receipt retry recovers an already authorized bundle, including after its notice.
pub(crate) fn post_join_history_join_deadline(
    member: &GroupParticipant,
    own_pn: Option<&Jid>,
    own_lid: Option<&Jid>,
    now: u64,
    new_user_threshold_seconds: u64,
    newest_timestamp: std::num::NonZeroU64,
) -> Option<u64> {
    post_join_recipient_join_time(member, own_pn, own_lid, now, new_user_threshold_seconds)
        .filter(|joined| newest_timestamp.get() <= *joined)
        .map(|joined| joined.saturating_add(new_user_threshold_seconds))
}

pub(crate) fn group_history_post_join_audience_is_current(
    participants: &[GroupParticipant],
    recipients: &[Jid],
    own_pn: Option<&Jid>,
    own_lid: Option<&Jid>,
    now: u64,
    threshold: u64,
    newest: std::num::NonZeroU64,
) -> bool {
    group_history_post_join_deadline(
        participants,
        recipients,
        own_pn,
        own_lid,
        now,
        threshold,
        newest,
    )
    .is_some()
}

pub(crate) fn group_history_post_join_deadline(
    participants: &[GroupParticipant],
    recipients: &[Jid],
    own_pn: Option<&Jid>,
    own_lid: Option<&Jid>,
    now: u64,
    threshold: u64,
    newest: std::num::NonZeroU64,
) -> Option<u64> {
    if recipients.is_empty() {
        return None;
    }
    recipients.iter().try_fold(u64::MAX, |deadline, recipient| {
        let member_deadline = participants.iter().find_map(|member| {
            if !group_participant_matches_jid(member, recipient)
                || !member
                    .details
                    .as_deref()
                    .is_some_and(|details| details.group_history_sent != Some(true))
            {
                return None;
            }
            post_join_history_join_deadline(member, own_pn, own_lid, now, threshold, newest)
        })?;
        Some(deadline.min(member_deadline))
    })
}

fn select_post_join_history_recipients<'a>(
    participants: &'a [GroupParticipant],
    requested_receivers: &[Jid],
    own_pn: Option<&Jid>,
    own_lid: Option<&Jid>,
    now: u64,
    new_user_threshold_seconds: u64,
) -> Option<(Vec<&'a GroupParticipant>, u64)> {
    let eligible: Vec<&GroupParticipant> = participants
        .iter()
        .filter(|member| {
            requested_receivers
                .iter()
                .any(|receiver| group_participant_matches_jid(member, receiver))
                && is_post_join_recipient_eligible(
                    member,
                    own_pn,
                    own_lid,
                    now,
                    new_user_threshold_seconds,
                )
        })
        .collect();
    let min_join_time = eligible
        .iter()
        .filter_map(|member| member.details.as_deref().and_then(|d| d.join_time))
        .min()?;
    Some((eligible, min_join_time))
}

// Web sends the notice after the bundle ACK, when a receiver may already be marked served.
pub(crate) fn notice_receivers_are_current(
    message: &wa::Message,
    participants: &[GroupParticipant],
) -> bool {
    let Some(metadata) = message
        .message_history_notice
        .as_option()
        .and_then(|notice| notice.message_history_metadata.as_option())
    else {
        return false;
    };
    let recipients = metadata
        .history_receivers
        .iter()
        .map(|receiver| receiver.parse::<Jid>())
        .collect::<Result<Vec<_>, _>>();
    recipients.is_ok_and(|recipients| group_history_audience_is_current(participants, &recipients))
}

fn notice_receivers_match(notice_message: &wa::Message, recipients: &[Jid]) -> bool {
    let Some(metadata) = notice_message
        .message_history_notice
        .as_option()
        .and_then(|notice| notice.message_history_metadata.as_option())
    else {
        return false;
    };
    if metadata.history_receivers.len() != recipients.len() {
        return false;
    }
    recipients.iter().all(|recipient| {
        let expected = recipient.to_non_ad().to_string();
        metadata
            .history_receivers
            .iter()
            .any(|actual| actual == &expected)
    })
}

fn group_participant_matches_change(
    participant: &GroupParticipant,
    change: &ParticipantChangeResponse,
) -> bool {
    group_participant_matches_jid(participant, &change.jid)
        || change
            .phone_number
            .as_ref()
            .is_some_and(|phone| group_participant_matches_jid(participant, phone))
}

fn select_group_history_recipients<'a>(
    participants: &'a [GroupParticipant],
    add_results: &[ParticipantChangeResponse],
    opted_in_receivers: &[Jid],
) -> (Vec<&'a GroupParticipant>, Vec<&'a GroupParticipant>) {
    let added_members: Vec<_> = participants
        .iter()
        .filter(|member| {
            add_results
                .iter()
                .filter(|result| result.is_ok())
                .any(|result| group_participant_matches_change(member, result))
        })
        .collect();
    let history_members = added_members
        .iter()
        .filter(|member| {
            member
                .details
                .as_ref()
                .is_none_or(|details| details.group_history_sent != Some(true))
                && opted_in_receivers
                    .iter()
                    .any(|receiver| group_participant_matches_jid(member, receiver))
        })
        .copied()
        .collect();
    (added_members, history_members)
}

fn group_history_bundle_message(
    upload: &crate::upload::UploadResponse,
    metadata: &wa::message::MessageHistoryMetadata,
) -> wa::Message {
    {
        let mut proto_ = wa::Message::default();
        proto_.message_history_bundle = waproto::protobuf::MessageField::some({
            let mut proto_ = wa::message::MessageHistoryBundle::default();
            proto_.mimetype = Some("application/protobuf".into());
            proto_.file_sha256 = Some(upload.file_sha256.as_bytes().to_vec());
            proto_.media_key = Some(upload.media_key.as_bytes().to_vec());
            proto_.file_enc_sha256 = Some(upload.file_enc_sha256.as_bytes().to_vec());
            proto_.direct_path = Some(upload.direct_path.clone());
            proto_.media_key_timestamp = Some(upload.media_key_timestamp);
            proto_.message_history_metadata =
                waproto::protobuf::MessageField::some(metadata.clone());
            proto_
        });
        proto_
    }
}

fn compress_group_history(messages: Vec<wa::WebMessageInfo>) -> Result<Vec<u8>, std::io::Error> {
    let history = {
        let mut proto = wa::GroupHistory::default();
        proto.messages = messages;
        proto
    };
    let encoded = waproto::codec::group_history_to_vec(&history);
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&encoded)?;
    encoder.finish()
}

fn retryable_history_rejection(code: &str) -> bool {
    code == "429"
        || code
            .parse::<u16>()
            .is_ok_and(|code| (500..=599).contains(&code))
}

fn group_history_policy_skip_reason(error: GroupHistoryPolicyError) -> GroupHistorySkipReason {
    match error {
        GroupHistoryPolicyError::AccountPropsUnavailable => {
            GroupHistorySkipReason::AccountPropsUnavailable
        }
        GroupHistoryPolicyError::GroupPropsUnavailable => {
            GroupHistorySkipReason::GroupPropsUnavailable
        }
        GroupHistoryPolicyError::SharingDisabled => GroupHistorySkipReason::SharingDisabled,
        GroupHistoryPolicyError::InvalidAccountProp(_)
        | GroupHistoryPolicyError::InvalidGroupProp(_)
        | GroupHistoryPolicyError::InvalidLimit(_) => GroupHistorySkipReason::InvalidProperties,
    }
}

fn send_error_may_have_reached_server(error: &crate::send::SendError) -> bool {
    matches!(error, crate::send::SendError::Client(_))
}

/// Classify a group-direct send failure once, for every stage of history
/// delivery: an ACK race means the server may already hold the stanza.
fn classify_group_direct_error(error: crate::send::GroupDirectSendError) -> (bool, String) {
    match error {
        crate::send::GroupDirectSendError::AckAlreadyPending => (
            true,
            "another send with this message ID already has an ACK waiter".to_owned(),
        ),
        crate::send::GroupDirectSendError::Send(error) => (
            send_error_may_have_reached_server(&error),
            error.to_string(),
        ),
    }
}

/// The description a [`Groups::set_description`] call expects to replace.
///
/// The server takes the `prev` attribute as an optimistic-concurrency token: it
/// applies the update only when the token matches the group's current
/// description id, and answers `409 conflict` otherwise. A group with no
/// description expects no token at all.
///
/// The default is [`PreviousDescription::Resolve`] because it is the only
/// variant that is correct without knowing anything about the group. Note that
/// it is also the only one that costs a round trip.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PreviousDescription<'a> {
    /// Read the group's current description id from the server before sending.
    /// The right choice when the caller holds no fresh metadata.
    #[default]
    Resolve,
    /// The group carries no description yet (a freshly created group), so no
    /// token is sent.
    Absent,
    /// A description id the caller already holds, typically
    /// [`GroupMetadata::description_id`] from a recent [`Groups::fetch_metadata`].
    Id(&'a str),
}

/// Turns a held [`GroupMetadata::description_id`] into a token.
///
/// `None` means "that metadata says the group has no description", so it maps
/// to [`PreviousDescription::Absent`] and not to a fresh read. Metadata stale
/// enough to have missed a description added since is therefore answered with
/// [`GroupError::DescriptionConflict`]; pass [`PreviousDescription::Resolve`]
/// when the age of the metadata is unknown.
impl<'a> From<Option<&'a str>> for PreviousDescription<'a> {
    fn from(description_id: Option<&'a str>) -> Self {
        match description_id {
            Some(id) => Self::Id(id),
            None => Self::Absent,
        }
    }
}

/// `<error code="409" text="conflict"/>` on a `w:g2` set: the request lost an
/// optimistic-concurrency check.
const CONFLICT_STATUS_CODE: u16 = 409;

/// Typed `update` payload for the `update_group_property` mex mutation. The
/// generated mirror types this op's `update` as a `String`, but it is a one-of
/// object; this enum's `#[serde(rename_all = "snake_case")]` emits the exact
/// wire keys with no `serde_json::Value`. Leaf values use the mex (uppercase)
/// vocabulary, which differs from the lower-case `WireEnum` IQ values.
#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum GroupPropertyUpdate {
    MemberLinkMode(&'static str),
    MemberShareGroupHistoryMode(&'static str),
    LimitSharing(LimitSharingUpdate),
}

#[derive(serde::Serialize)]
struct LimitSharingUpdate {
    limit_sharing_enabled: bool,
    limit_sharing_trigger: &'static str,
}

#[derive(serde::Serialize)]
struct UpdateGroupPropertyVars {
    group_id: String,
    update: GroupPropertyUpdate,
}

/// Per-group outcome of a batch lookup, independent of its projection.
///
/// [`Groups::fetch_metadata_batch`] and [`Groups::fetch_overviews`] share
/// these states, but keep their complete and slim payloads respectively.
/// Operational failures remain in the outer `Result<_, GroupError>`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum GroupLookupResult<T> {
    /// The requested projection is available. An overview is not full metadata.
    Found(T),
    /// Only identity and the server-reported count are available, not a payload.
    Truncated { id: Jid, participant_count: u32 },
    /// The server refused access to this group.
    Forbidden(Jid),
    /// The server reported this group as not found.
    NotFound(Jid),
}

impl<T> GroupLookupResult<T> {
    /// Transform a found payload without changing partial or refusal outcomes.
    ///
    /// For example, reuse overview display logic for an already-fetched
    /// metadata batch without another query:
    ///
    /// ```
    /// use whatsapp_rust::{GroupMetadataResult, GroupOverview, GroupOverviewResult};
    ///
    /// fn overview(result: GroupMetadataResult) -> GroupOverviewResult {
    ///     result.map(|metadata| GroupOverview::from(metadata.as_ref()))
    /// }
    /// ```
    pub fn map<U>(self, found: impl FnOnce(T) -> U) -> GroupLookupResult<U> {
        match self {
            Self::Found(value) => GroupLookupResult::Found(found(value)),
            Self::Truncated {
                id,
                participant_count,
            } => GroupLookupResult::Truncated {
                id,
                participant_count,
            },
            Self::Forbidden(id) => GroupLookupResult::Forbidden(id),
            Self::NotFound(id) => GroupLookupResult::NotFound(id),
        }
    }
}

/// Result for one group in a [`Groups::fetch_metadata_batch`] query.
///
/// The complete payload stays boxed; [`GroupLookupResult::Truncated`] never
/// fabricates metadata or an empty participant list.
pub type GroupMetadataResult = GroupLookupResult<Box<GroupMetadata>>;

/// Where a group sits in the community hierarchy, derived from the
/// community flags the wire already carries (`<parent>`, `<linked_parent>`,
/// `<default_sub_group>`, `<general_chat>`).
///
/// Replaces the bool-soup (`is_parent_group` / `is_default_sub_group` /
/// `is_general_chat` read in combination) for high-level callers.
/// [`GroupMetadata`] keeps the raw flags for callers that need them.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum GroupHierarchy {
    /// An ordinary group: not a community, not a subgroup.
    Standalone,
    /// A community parent group (`<parent>`).
    Community,
    /// A subgroup of a community (`<linked_parent jid=...>`).
    Subgroup { parent: Jid, kind: SubgroupKind },
}

/// Which subgroup role a community subgroup plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SubgroupKind {
    /// An ordinary subgroup.
    Regular,
    /// The community's default announcement subgroup (`<default_sub_group>`).
    Announcement,
    /// The community's general chat (`<general_chat>`).
    General,
}

/// Slim, display-oriented view of one group: identity, subject, hierarchy,
/// and membership size — no participants, no settings.
///
/// Use this projection when participants and settings are not needed. Fetch
/// it with [`Groups::list_participating`] (every group the account is in) or
/// [`Groups::fetch_overviews`] (a chosen subset); both always hit the
/// network and never backfill LID/PN mappings.
/// `subject` is optional because the protocol can explicitly omit it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct GroupOverview {
    pub id: Jid,
    pub subject: Option<String>,
    pub hierarchy: GroupHierarchy,
    /// Total participant count (`size` attribute), when the server sent one.
    pub participant_count: Option<u32>,
}

/// Wire-level overview flags shared by every overview source (`participating`
/// and batch responses). One normalizer so full metadata and overview
/// hierarchies cannot drift: precedence is an API decision (an
/// explicit `<linked_parent>` names a subgroup, so it wins over a bare
/// `<parent>` marker), not a protocol rule — the server sends the flags
/// independently with no XOR between them.
#[derive(Debug, Clone)]
struct OverviewFlags {
    is_parent_group: bool,
    parent_group_jid: Option<Jid>,
    is_default_sub_group: bool,
    is_general_chat: bool,
}

impl GroupOverview {
    /// Test-only bridge over an already-parsed full response. Production
    /// overview paths go through [`GroupOverview::from_overview_data`], which
    /// never materializes participants.
    #[cfg(test)]
    pub(crate) fn from_response_for_tests(group: &GroupMetadataResponse) -> Self {
        Self::from_parts(
            group.id.clone(),
            group
                .subject
                .as_ref()
                .map(|subject| subject.as_str().to_string()),
            group.size,
            OverviewFlags {
                is_parent_group: group.is_parent_group,
                parent_group_jid: group.parent_group_jid.clone(),
                is_default_sub_group: group.is_default_sub_group,
                is_general_chat: group.is_general_chat,
            },
        )
    }

    /// Build an overview from the slim wire projection, without ever
    /// collecting participants.
    ///
    /// Crate-internal: `GroupOverviewData` is a wire representation the
    /// public API deliberately hides. Callers spell their intent as
    /// `list_participating` / `fetch_overviews` instead.
    pub(crate) fn from_overview_data(group: &wacore::iq::groups::GroupOverviewData) -> Self {
        Self::from_parts(
            group.id.clone(),
            group.subject.clone(),
            group.size,
            OverviewFlags {
                is_parent_group: group.is_parent_group,
                parent_group_jid: group.parent_group_jid.clone(),
                is_default_sub_group: group.is_default_sub_group,
                is_general_chat: group.is_general_chat,
            },
        )
    }

    fn from_parts(
        id: Jid,
        subject: Option<String>,
        size: Option<u32>,
        flags: OverviewFlags,
    ) -> Self {
        Self {
            id,
            subject,
            hierarchy: GroupHierarchy::from_flags(&flags),
            participant_count: size,
        }
    }

    /// Whether this group is a community parent group.
    pub fn is_parent_group(&self) -> bool {
        matches!(self.hierarchy, GroupHierarchy::Community)
    }

    /// JID of the parent community, for subgroups.
    pub fn parent_group_jid(&self) -> Option<&Jid> {
        match &self.hierarchy {
            GroupHierarchy::Subgroup { parent, .. } => Some(parent),
            _ => None,
        }
    }

    /// Whether this is the default announcement subgroup of a community.
    pub fn is_default_sub_group(&self) -> bool {
        matches!(
            self.hierarchy,
            GroupHierarchy::Subgroup {
                kind: SubgroupKind::Announcement,
                ..
            }
        )
    }

    /// Whether this is the general chat subgroup of a community.
    pub fn is_general_chat(&self) -> bool {
        matches!(
            self.hierarchy,
            GroupHierarchy::Subgroup {
                kind: SubgroupKind::General,
                ..
            }
        )
    }
}

impl From<&GroupMetadata> for GroupOverview {
    /// Project already-fetched metadata without fetching or resolving anything.
    fn from(metadata: &GroupMetadata) -> Self {
        Self {
            id: metadata.id.clone(),
            subject: metadata.subject.clone(),
            hierarchy: metadata.hierarchy(),
            participant_count: metadata.participant_count,
        }
    }
}

impl GroupHierarchy {
    /// Canonical hierarchy normalizer: every group projection funnels through
    /// here, so there is exactly one place where flag combinations become a
    /// hierarchy value.
    fn from_flags(flags: &OverviewFlags) -> Self {
        // An explicit linked parent names a subgroup, so it wins over a bare
        // `<parent>` marker when both arrive together.
        match flags.parent_group_jid.clone() {
            Some(parent) => {
                let kind = if flags.is_default_sub_group {
                    SubgroupKind::Announcement
                } else if flags.is_general_chat {
                    SubgroupKind::General
                } else {
                    SubgroupKind::Regular
                };
                Self::Subgroup { parent, kind }
            }
            None => {
                if flags.is_parent_group {
                    Self::Community
                } else {
                    Self::Standalone
                }
            }
        }
    }

    /// Canonical hierarchy of a full metadata object, using the same
    /// normalizer as every overview source.
    pub fn from_metadata(meta: &GroupMetadata) -> Self {
        Self::from_flags(&OverviewFlags {
            is_parent_group: meta.is_parent_group,
            parent_group_jid: meta.parent_group_jid.clone(),
            is_default_sub_group: meta.is_default_sub_group,
            is_general_chat: meta.is_general_chat,
        })
    }
}

/// Result for one group in a [`Groups::fetch_overviews`] query.
pub type GroupOverviewResult = GroupLookupResult<GroupOverview>;

/// Full group projection, including the participants and settings returned by
/// the server. Use [`Self::hierarchy`] for the normalized community role; raw
/// wire flags remain available for advanced callers.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct GroupMetadata {
    pub id: Jid,
    pub subject: Option<String>,
    pub notify: Option<String>,
    pub participants: Vec<GroupParticipant>,
    pub addressing_mode: AddressingMode,
    /// Group creator JID.
    pub creator: Option<Jid>,
    pub creator_pn: Option<Jid>,
    pub creator_username: Option<String>,
    pub creator_country_code: Option<String>,
    /// Group creation timestamp (Unix seconds).
    pub creation_time: Option<u64>,
    pub participant_version_id: Option<String>,
    pub admin_version_id: Option<String>,
    pub open_thread_id: Option<String>,
    pub has_missing_participant_identification: bool,
    /// Subject modification timestamp (Unix seconds).
    pub subject_time: Option<u64>,
    /// Subject owner JID.
    pub subject_owner: Option<Jid>,
    pub subject_owner_pn: Option<Jid>,
    pub subject_owner_username: Option<String>,
    /// Group description body text.
    pub description: Option<String>,
    /// Description ID (for conflict detection when updating).
    pub description_id: Option<String>,
    /// JID of the participant who set the description.
    pub description_owner: Option<Jid>,
    pub description_owner_pn: Option<Jid>,
    pub description_owner_username: Option<String>,
    /// Timestamp when the description was set.
    pub description_time: Option<u64>,
    /// Whether the group is locked (only admins can edit group info).
    pub is_locked: bool,
    /// Whether announcement mode is enabled (only admins can send messages).
    pub is_announcement: bool,
    /// Disappearing-message settings when the server includes an `<ephemeral>` node.
    pub ephemeral: Option<GroupEphemeralSettings>,
    /// Whether membership approval is required to join.
    pub membership_approval: bool,
    /// Who can add members to the group.
    pub member_add_mode: Option<MemberAddMode>,
    /// Who can use invite links.
    pub member_link_mode: Option<MemberLinkMode>,
    /// Server-reported total participant count, when present. This need not
    /// equal `participants.len()` and does not promise a complete member list.
    pub participant_count: Option<u32>,
    /// Whether this group is a community parent group.
    pub is_parent_group: bool,
    pub parent_membership_approval_required: bool,
    /// JID of the parent community (for subgroups).
    pub parent_group_jid: Option<Jid>,
    /// Whether this is the default announcement subgroup of a community.
    pub is_default_sub_group: bool,
    /// Whether this is the general chat subgroup of a community.
    pub is_general_chat: bool,
    /// Whether non-admin community members can create subgroups.
    pub allow_non_admin_sub_group_creation: bool,
    /// Whether frequently-forwarded messages are restricted.
    pub no_frequently_forwarded: bool,
    /// Who can share message history with new members.
    pub member_share_history_mode: Option<MemberShareHistoryMode>,
    /// Growth lock status (invite links temporarily disabled).
    pub growth_locked: Option<GrowthLockInfo>,
    /// Whether the group is suspended.
    pub is_suspended: bool,
    pub suspension_can_auto_file: bool,
    pub appeal_status: Option<GroupAppealStatus>,
    pub appeal_update_time: Option<u64>,
    pub is_support_group: bool,
    /// Whether admin reports are allowed.
    pub allow_admin_reports: bool,
    /// Whether the group is hidden.
    pub is_hidden_group: bool,
    /// Whether incognito mode is enabled.
    pub is_incognito: bool,
    /// Whether group history is enabled.
    pub has_group_history: bool,
    pub is_auto_add_disabled: bool,
    pub has_capi: bool,
    pub evolution_version: Option<u32>,
    pub has_group_safety_check: bool,
    pub participant_label_enabled: bool,
    /// Whether limit sharing is enabled.
    pub is_limit_sharing_enabled: bool,
    /// Restricted chat prevents linked devices from using this group.
    pub is_limit_companion_sharing_enabled: bool,
    pub limit_sharing_trigger: Option<u32>,
}

impl GroupMetadata {
    pub(crate) fn matches_pn_members<'a>(
        &self,
        other: impl ExactSizeIterator<Item = &'a Jid>,
    ) -> bool {
        if self.participants.len() != other.len() || other.len() == 0 {
            return false;
        }
        // PN membership is per account. Removing each match also rejects duplicates.
        let mut members = std::collections::HashSet::with_capacity(other.len());
        self.participants
            .iter()
            .all(|p| p.jid.is_pn() && !p.jid.user.is_empty() && members.insert(p.jid.user.as_str()))
            && other
                .into_iter()
                .all(|jid| jid.is_pn() && members.remove(jid.user.as_str()))
    }

    /// Construct a minimal projection for a known group, useful for mocks.
    ///
    /// Optional server observations start absent; participants start empty and
    /// wire flags start false. This does not fetch metadata or assert that the
    /// participant list is complete. Populate the public fields as needed.
    pub fn new(id: Jid) -> Self {
        Self {
            id,
            subject: None,
            notify: None,
            participants: Vec::new(),
            addressing_mode: AddressingMode::default(),
            creator: None,
            creator_pn: None,
            creator_username: None,
            creator_country_code: None,
            creation_time: None,
            participant_version_id: None,
            admin_version_id: None,
            open_thread_id: None,
            has_missing_participant_identification: false,
            subject_time: None,
            subject_owner: None,
            subject_owner_pn: None,
            subject_owner_username: None,
            description: None,
            description_id: None,
            description_owner: None,
            description_owner_pn: None,
            description_owner_username: None,
            description_time: None,
            is_locked: false,
            is_announcement: false,
            ephemeral: None,
            membership_approval: false,
            member_add_mode: None,
            member_link_mode: None,
            participant_count: None,
            is_parent_group: false,
            parent_membership_approval_required: false,
            parent_group_jid: None,
            is_default_sub_group: false,
            is_general_chat: false,
            allow_non_admin_sub_group_creation: false,
            no_frequently_forwarded: false,
            member_share_history_mode: None,
            growth_locked: None,
            is_suspended: false,
            suspension_can_auto_file: false,
            appeal_status: None,
            appeal_update_time: None,
            is_support_group: false,
            allow_admin_reports: false,
            is_hidden_group: false,
            is_incognito: false,
            has_group_history: false,
            is_auto_add_disabled: false,
            has_capi: false,
            evolution_version: None,
            has_group_safety_check: false,
            participant_label_enabled: false,
            is_limit_sharing_enabled: false,
            is_limit_companion_sharing_enabled: false,
            limit_sharing_trigger: None,
        }
    }

    /// Community hierarchy, using the same normalization as [`GroupOverview`].
    ///
    /// Computed from the retained wire flags rather than cached separately,
    /// so it remains consistent if a caller edits those public fields.
    /// Only the parent JID is cloned; participants and settings are not copied.
    ///
    /// Replaces `group_type` / `GroupType`: `Default` maps to
    /// [`GroupHierarchy::Standalone`], `Community` to [`GroupHierarchy::Community`],
    /// and the linked roles to [`GroupHierarchy::Subgroup`] with
    /// [`SubgroupKind::Regular`], [`SubgroupKind::Announcement`], or
    /// [`SubgroupKind::General`], retaining the parent JID.
    ///
    /// ```
    /// use whatsapp_rust::{GroupHierarchy, GroupMetadata, SubgroupKind};
    /// let metadata = GroupMetadata::new("120363000000000001@g.us".parse()?);
    /// match metadata.hierarchy() {
    ///     GroupHierarchy::Standalone => {},
    ///     GroupHierarchy::Community => {},
    ///     GroupHierarchy::Subgroup { parent, kind: SubgroupKind::General } => {
    ///         println!("General chat in {parent}");
    ///     },
    ///     GroupHierarchy::Subgroup { parent, kind } => {
    ///         println!("Other subgroup in {parent}: {kind:?}");
    ///     },
    ///     _ => {}, // The hierarchy is extensible.
    /// }
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn hierarchy(&self) -> GroupHierarchy {
        GroupHierarchy::from_metadata(self)
    }
}

/// Participant projection with public fields for reading and mock customization.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct GroupParticipant {
    pub jid: Jid,
    pub phone_number: Option<Jid>,
    pub lid: Option<Jid>,
    pub username: Option<wacore_binary::CompactString>,
    pub participant_type: ParticipantType,
    pub details: Option<Box<GroupParticipantDetails>>,
}

impl GroupParticipant {
    /// Construct a member projection for a known JID, without auxiliary identity
    /// or server details. This does not add the participant to a group.
    pub fn new(jid: Jid) -> Self {
        Self {
            jid,
            phone_number: None,
            lid: None,
            username: None,
            participant_type: ParticipantType::Member,
            details: None,
        }
    }

    pub fn is_admin(&self) -> bool {
        self.participant_type.is_admin()
    }

    pub fn is_super_admin(&self) -> bool {
        self.participant_type.is_super_admin()
    }
}

impl From<GroupParticipantResponse> for GroupParticipant {
    fn from(p: GroupParticipantResponse) -> Self {
        Self {
            jid: p.jid,
            phone_number: p.phone_number,
            lid: p.lid,
            username: p.username,
            participant_type: p.participant_type,
            details: p.details,
        }
    }
}

impl From<GroupMetadataResponse> for GroupMetadata {
    fn from(group: GroupMetadataResponse) -> Self {
        Self {
            id: group.id,
            subject: group.subject.map(GroupSubject::into_string),
            notify: group.notify,
            participants: group.participants.into_iter().map(Into::into).collect(),
            addressing_mode: group.addressing_mode,
            creator: group.creator,
            creator_pn: group.creator_pn,
            creator_username: group.creator_username,
            creator_country_code: group.creator_country_code,
            creation_time: group.creation_time,
            participant_version_id: group.participant_version_id,
            admin_version_id: group.admin_version_id,
            open_thread_id: group.open_thread_id,
            has_missing_participant_identification: group.has_missing_participant_identification,
            subject_time: group.subject_time,
            subject_owner: group.subject_owner,
            subject_owner_pn: group.subject_owner_pn,
            subject_owner_username: group.subject_owner_username,
            description: group.description,
            description_id: group.description_id,
            description_owner: group.description_owner,
            description_owner_pn: group.description_owner_pn,
            description_owner_username: group.description_owner_username,
            description_time: group.description_time,
            is_locked: group.is_locked,
            is_announcement: group.is_announcement,
            ephemeral: group.ephemeral,
            membership_approval: group.membership_approval,
            member_add_mode: group.member_add_mode,
            member_link_mode: group.member_link_mode,
            participant_count: group.size,
            is_parent_group: group.is_parent_group,
            parent_membership_approval_required: group.parent_membership_approval_required,
            parent_group_jid: group.parent_group_jid,
            is_default_sub_group: group.is_default_sub_group,
            is_general_chat: group.is_general_chat,
            allow_non_admin_sub_group_creation: group.allow_non_admin_sub_group_creation,
            no_frequently_forwarded: group.no_frequently_forwarded,
            member_share_history_mode: group.member_share_history_mode,
            growth_locked: group.growth_locked,
            is_suspended: group.is_suspended,
            suspension_can_auto_file: group.suspension_can_auto_file,
            appeal_status: group.appeal_status,
            appeal_update_time: group.appeal_update_time,
            is_support_group: group.is_support_group,
            allow_admin_reports: group.allow_admin_reports,
            is_hidden_group: group.is_hidden_group,
            is_incognito: group.is_incognito,
            has_group_history: group.has_group_history,
            is_auto_add_disabled: group.is_auto_add_disabled,
            has_capi: group.has_capi,
            evolution_version: group.evolution_version,
            has_group_safety_check: group.has_group_safety_check,
            participant_label_enabled: group.participant_label_enabled,
            is_limit_sharing_enabled: group.is_limit_sharing_enabled,
            is_limit_companion_sharing_enabled: group.is_limit_companion_sharing_enabled,
            limit_sharing_trigger: group.limit_sharing_trigger,
        }
    }
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CreateGroupResult {
    pub metadata: GroupMetadata,
}

pub struct Groups<'a> {
    client: &'a Client,
}

/// Metadata queries in flight, so a burst of callers for one group shares a
/// single round trip instead of sending one query each.
///
/// Only [`Groups::fetch_metadata`] needs this: every other read goes through the
/// group cache, whose cold path is already serialized by the per-group lock.
#[derive(Default)]
pub(crate) struct GroupMetadataRegistry {
    /// Flights and bulk state behind one mutex, allocated on first use of
    /// either and freed when neither remains. An idle registry is one
    /// nullable pointer, matching the pre-bulk registry's footprint class
    /// rather than growing it.
    inner: std::sync::Mutex<Option<Box<RegistryInner>>>,
}

#[derive(Default)]
struct RegistryInner {
    flights: HashMap<Jid, Arc<MetadataFlight>>,
    bulk: Option<Box<BulkState>>,
    groups_dirty: Option<Box<GroupsDirtyTracker>>,
}

/// Serialized bulk refresh state. One refresh runs at a time behind
/// `gate`; queued refreshes each run their own query afterwards, so a
/// newer marker never cleans off an older answer. The journal records the
/// revision of each group's last guard-mediated change; a refresh compares
/// against the revision checkpointed when its IQ went out.
struct BulkState {
    gate: Arc<async_lock::Mutex<()>>,
    tenants: usize,
    revision: u64,
    changed_at: HashMap<Jid, u64>,
}

impl BulkState {
    fn new() -> Self {
        Self {
            gate: Arc::new(async_lock::Mutex::new(())),
            tenants: 0,
            revision: 0,
            changed_at: HashMap::new(),
        }
    }
}

/// One refresh's tenancy. The tenant count is incremented and retired
/// inside the registry mutex, so the state cannot be freed under a caller
/// that has already counted itself in.
struct BulkRefreshGuard {
    registry: Arc<GroupMetadataRegistry>,
    gate: Arc<async_lock::Mutex<()>>,
}

impl Drop for BulkRefreshGuard {
    fn drop(&mut self) {
        let mut inner = self.registry.lock_inner();
        if let Some(inner) = inner.as_mut()
            && let Some(state) = inner.bulk.as_mut()
        {
            state.tenants = state.tenants.saturating_sub(1);
            if state.tenants == 0 {
                inner.bulk = None;
            }
        }
        GroupMetadataRegistry::reclaim_idle(&mut inner);
    }
}

/// Outstanding `groups_dirty` notices and the full refreshes that answered
/// them. A proof pairs the capture sequence of one publish with a weak
/// pointer to the exact snapshot Arc that publish cached and the
/// publication identity that snapshot carries. The identity is what a
/// custom cache reread still matches after the published Arc itself is
/// gone. A counter alone would not be enough, because another process
/// sharing the cache mints the same small counters.
#[derive(Default)]
struct GroupsDirtyTracker {
    outstanding: std::collections::BTreeSet<u64>,
    refreshed: HashMap<Jid, GroupServerRefreshProof>,
}

struct GroupServerRefreshProof {
    capture_seq: u64,
    snapshot: std::sync::Weak<GroupRoutingInfo>,
    publication_identity: (u64, u64),
}

/// Notice sequence, process-wide so it never resets when a client's
/// tracker drops between notices. `portable_atomic` follows the repository
/// precedent for targets without a native atomic u64.
static GROUPS_DIRTY_SEQ: portable_atomic::AtomicU64 = portable_atomic::AtomicU64::new(0);

/// Most groups one client can hold proofs for while notices are
/// outstanding. A stalled drain must not let unrelated refreshes grow this
/// map without bound. Past the limit a new group simply records no proof
/// and its drain invalidates conservatively. Replacing a tracked group
/// always works.
const MAX_GROUP_SERVER_REFRESH_PROOFS: usize = 64;

impl GroupMetadataRegistry {
    /// Record a notice at receipt and return its sequence. One entry,
    /// whatever the notice named.
    pub(crate) fn note_groups_dirty(&self) -> u64 {
        // Registration lock held across the sequence bump and the
        // insert: a capture observing the new sequence blocks in
        // proof recording until the tracker entry exists.
        let mut inner = self.lock_inner();
        let seq = loop {
            let seq = GROUPS_DIRTY_SEQ
                .fetch_add(1, portable_atomic::Ordering::AcqRel)
                .wrapping_add(1);
            if seq != 0 {
                break seq;
            }
        };
        inner
            .get_or_insert_default()
            .groups_dirty
            .get_or_insert_with(Box::default)
            .outstanding
            .insert(seq);
        seq
    }

    /// Whether this client has a notice whose drain could still use a
    /// proof. Gates the durable readback so finished notices add no
    /// reads to ordinary publishes.
    pub(crate) fn has_outstanding_groups_dirty(&self) -> bool {
        let inner = self.lock_inner();
        inner
            .as_ref()
            .and_then(|inner| inner.groups_dirty.as_ref())
            .is_some_and(|tracker| !tracker.outstanding.is_empty())
    }

    /// Drop any proof for `jid`: a later publish replaced the snapshot
    /// it named, identical content or not. The proven publish itself
    /// records after publishing, so it re-adds its own proof.
    pub(crate) fn drop_group_server_refresh(&self, jid: &Jid) {
        let mut inner = self.lock_inner();
        if let Some(tracker) = inner.as_mut().and_then(|inner| inner.groups_dirty.as_mut()) {
            tracker.refreshed.remove(jid);
        }
    }

    pub(crate) fn groups_dirty_seq(&self) -> u64 {
        GROUPS_DIRTY_SEQ.load(portable_atomic::Ordering::Acquire)
    }

    /// Record a successfully stored full publish. The capture, the weak
    /// pointer and the publication identity come from the same publish.
    /// Nothing is recorded unless a drain at or below the capture is
    /// outstanding.
    pub(crate) fn record_group_server_refresh(
        &self,
        jid: &Jid,
        capture_seq: u64,
        snapshot: std::sync::Weak<GroupRoutingInfo>,
    ) {
        if capture_seq == 0 {
            return;
        }
        // The identity read needs no lock and no I/O. It is taken before
        // the lock so the critical section stays a map update. A dead
        // weak pointer records no identity and can never confirm.
        let Some(publication_identity) = snapshot.upgrade().map(|live| live.publication_identity())
        else {
            return;
        };
        let mut inner = self.lock_inner();
        let Some(tracker) = inner.as_mut().and_then(|inner| inner.groups_dirty.as_mut()) else {
            return;
        };
        if tracker
            .outstanding
            .first()
            .is_some_and(|oldest| *oldest <= capture_seq)
        {
            let proof = GroupServerRefreshProof {
                capture_seq,
                snapshot,
                publication_identity,
            };
            let tracked = tracker.refreshed.len();
            match tracker.refreshed.entry(jid.clone()) {
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    entry.insert(proof);
                }
                std::collections::hash_map::Entry::Vacant(entry)
                    if tracked < MAX_GROUP_SERVER_REFRESH_PROOFS =>
                {
                    entry.insert(proof);
                }
                std::collections::hash_map::Entry::Vacant(_) => {}
            }
        }
    }

    /// The proof snapshot for a drain turn, when one covers this notice.
    /// A proof older than the notice is dropped here. A covering proof is
    /// left in place for duplicate turns and for other outstanding notices
    /// until [`Self::finish_groups_dirty`] releases it.
    pub(crate) fn peek_group_server_refresh(
        &self,
        jid: &Jid,
        notice_seq: u64,
    ) -> Option<std::sync::Weak<GroupRoutingInfo>> {
        let mut inner = self.lock_inner();
        let tracker = inner
            .as_mut()
            .and_then(|inner| inner.groups_dirty.as_mut())?;
        let proof = tracker.refreshed.get(jid)?;
        if proof.capture_seq < notice_seq {
            tracker.refreshed.remove(jid);
            return None;
        }
        Some(proof.snapshot.clone())
    }

    /// Whether `current` is still the publication the peeked proof
    /// names. A mismatch drops the proof, since a later publish
    /// replaced it.
    pub(crate) fn confirm_group_server_refresh(
        &self,
        jid: &Jid,
        snapshot: &std::sync::Weak<GroupRoutingInfo>,
        current: &Arc<GroupRoutingInfo>,
    ) -> bool {
        let recorded_identity = {
            let inner = self.lock_inner();
            let matched = inner
                .as_ref()
                .and_then(|inner| inner.groups_dirty.as_ref())
                .and_then(|tracker| tracker.refreshed.get(jid))
                .filter(|proof| std::ptr::eq(proof.snapshot.as_ptr(), snapshot.as_ptr()))
                .map(|proof| proof.publication_identity);
            let Some(identity) = matched else {
                return false;
            };
            identity
        };
        // Pointer and roster checks run outside the registry lock. A
        // custom cache deserializes a fresh value per read, so the
        // published Arc rarely comes back by pointer there. The
        // publication identity is what survives that reread, including
        // after the published Arc itself is gone. A distinct
        // publication with identical roster content carries a different
        // identity and does not confirm. Without a live snapshot there
        // is no roster to compare against, so only a namespaced identity
        // confirms there. A legacy counter repeats in every process, so
        // the same counter from another cache writer would pass a
        // counter-only check. With the snapshot alive the roster check
        // covers the legacy case. A replacement publish drops the proof
        // under the lock, so recheck it still stands before answering.
        let live = snapshot.upgrade();
        let same_allocation = live.as_ref().is_some_and(|live| Arc::ptr_eq(live, current));
        // The roster scan walks both snapshots, so it stays behind the
        // pointer and identity checks that can decide without it. A dead
        // snapshot has no roster to scan, so there a namespaced identity
        // alone confirms.
        let same = same_allocation
            || (recorded_identity != (0, 0)
                && recorded_identity == current.publication_identity()
                && match live.as_ref() {
                    Some(live) => live.same_roster(current),
                    None => recorded_identity.0 != 0,
                });
        let mut inner = self.lock_inner();
        let Some(tracker) = inner.as_mut().and_then(|inner| inner.groups_dirty.as_mut()) else {
            return false;
        };
        let still_recorded = matches!(
            tracker.refreshed.get(jid),
            Some(proof) if std::ptr::eq(proof.snapshot.as_ptr(), snapshot.as_ptr())
        );
        if !same || !still_recorded {
            if still_recorded {
                tracker.refreshed.remove(jid);
            }
            return false;
        }
        true
    }

    /// Finish one notice. The tracker box drops when its last notice
    /// finishes, and the inner state is reclaimed only once flights and
    /// bulk refreshes have also retired.
    pub(crate) fn finish_groups_dirty(&self, notice_seq: u64) {
        let mut inner = self.lock_inner();
        if let Some(inner) = inner.as_mut()
            && let Some(tracker) = inner.groups_dirty.as_mut()
            && tracker.outstanding.remove(&notice_seq)
            && tracker.outstanding.is_empty()
        {
            inner.groups_dirty = None;
        }
        Self::reclaim_idle(&mut inner);
    }
}

impl Client {
    pub(crate) fn begin_restriction_update(
        &self,
        jid: &Jid,
    ) -> (u64, impl Drop + Send + 'static + use<>) {
        let update = publication::RestrictionUpdate::begin(self, jid, || self.note_groups_dirty());
        self.suppress_group_metadata(jid);
        update
    }

    fn suppress_group_metadata(&self, jid: &Jid) {
        recovery_state::blob_remember(self, jid);
        recovery_state::warm_rejected_remember(self, jid);
    }

    /// Record a `groups_dirty` notice at receipt and return its sequence.
    /// The handler calls this before spawning the detached drain, so the
    /// sequence exists even while the drain is still queued behind other
    /// groups or behind this group's lane.
    pub(crate) fn note_groups_dirty(&self) -> u64 {
        self.group_metadata_inflight.note_groups_dirty()
    }

    /// The most recent `groups_dirty` notice sequence recorded in this
    /// process, or zero before the first one.
    pub(crate) fn groups_dirty_notice_seq(&self) -> u64 {
        self.group_metadata_inflight.groups_dirty_seq()
    }
}

/// The server refusal behind a group error, if that is what it was.
///
/// Matched on the variant rather than read through `server_rejection`, because
/// a waiter has to rebuild the error, not just inspect it.
fn server_refusal(error: &GroupError) -> Option<ServerRefusal> {
    let GroupError::Iq(IqError::ServerError {
        code,
        text,
        error_type,
        backoff,
        response,
    }) = error
    else {
        return None;
    };
    Some(ServerRefusal {
        code: *code,
        text: text.clone(),
        error_type: error_type.clone(),
        backoff: *backoff,
        response: response.clone(),
    })
}

/// What one flight produced, for the callers that joined it.
///
/// Shared by refcount: a waiter clones the pointer while holding the flight's
/// lock and the payload after releasing it. Cloning a group's participants
/// under a `std::sync::Mutex` would serialize the waiters and block runtime
/// threads while it happened.
enum FlightOutcome {
    Answered(Box<GroupMetadata>),
    /// The server refused. Re-asking during a rate limit is what the refusal is
    /// telling us not to do, so waiters report it instead of querying again.
    Refused(ServerRefusal),
    /// The query ran and failed for a local reason — a timeout, a dropped
    /// socket. Still an answer: the leader asked and got nowhere, so a waiter
    /// taking its own turn would only wait out the same failure again. Twenty
    /// callers behind one IQ black hole would otherwise serialize into twenty
    /// timeouts.
    Failed {
        kind: FailureKind,
        message: String,
    },
}

/// What a waiter needs to know about a failure it did not run.
///
/// The classification rather than the error: `GroupError` is not `Clone`, and
/// what a caller acts on is whether the request timed out or the transport is
/// gone — the two questions `ErrorChainExt` asks of it. Rebuilding the
/// canonical variant of each class keeps `is_timeout` and
/// `is_transport_unavailable` answering the same for a waiter as for the
/// leader, and with them the `GroupError` to `SendError` mapping.
#[derive(Clone, Copy)]
enum FailureKind {
    TimedOut,
    TransportUnavailable,
    Other,
}

impl FailureKind {
    fn of(error: &GroupError) -> Self {
        use crate::error::ErrorChainExt;
        if error.is_timeout() {
            Self::TimedOut
        } else if error.is_transport_unavailable() {
            Self::TransportUnavailable
        } else {
            Self::Other
        }
    }

    fn into_error(self, message: &str) -> GroupError {
        match self {
            Self::TimedOut => GroupError::Iq(IqError::Timeout),
            Self::TransportUnavailable => GroupError::Iq(IqError::NotConnected),
            Self::Other => {
                GroupError::Internal(Box::new(SharedGroupQueryFailed(message.to_owned())))
            }
        }
    }
}

/// A server refusal, kept whole enough for a waiter to rebuild the error.
///
/// Everything the leader's error carried, so `ErrorChainExt::server_rejection`
/// answers the same for a waiter — including the `backoff` a caller needs to
/// honour the delay the server asked for.
#[derive(Clone)]
struct ServerRefusal {
    code: u16,
    text: String,
    error_type: Option<String>,
    backoff: Option<u32>,
    response: RejectionStanza,
}

impl ServerRefusal {
    fn into_error(self) -> GroupError {
        GroupError::Iq(IqError::ServerError {
            code: self.code,
            text: self.text,
            error_type: self.error_type,
            backoff: self.backoff,
            response: self.response,
        })
    }
}

/// The shared side of one in-flight query.
struct MetadataFlight {
    /// Callers admitted to this flight, counted under the registry lock.
    ///
    /// Admissions only: a waiter that is cancelled before the leader finishes
    /// stays counted, so the leader can publish an answer nobody reads. That
    /// costs one clone in a case where the alternative — a drop guard on the
    /// waiter side — adds another ordering-sensitive path to a structure whose
    /// bugs have all been ordering bugs.
    waiters: std::sync::atomic::AtomicUsize,
    /// Set by the leader before it releases. Absent means the leader produced
    /// nothing a waiter can act on, so a waiter asks for itself.
    result: std::sync::Mutex<Option<Arc<FlightOutcome>>>,
    /// Closes when the leader's lease drops — on success, on failure, and on a
    /// cancelled or panicking leader alike.
    released: async_channel::Receiver<std::convert::Infallible>,
}

impl MetadataFlight {
    /// Wait for the leader to release, and read what it produced.
    ///
    /// Returns the outcome behind its refcount: the caller derives its own copy
    /// after this returns, with no lock held.
    async fn wait(&self) -> Option<Arc<FlightOutcome>> {
        let _ = self.released.recv().await;
        self.result().clone()
    }

    fn result(&self) -> std::sync::MutexGuard<'_, Option<Arc<FlightOutcome>>> {
        self.result
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

/// What a caller got from [`GroupMetadataRegistry::claim`].
enum MetadataClaim {
    /// This caller runs the query.
    Leader(MetadataLease),
    /// Someone else is running it; wait on their flight.
    Joined(Arc<MetadataFlight>),
}

/// The leader's side. Dropping it releases every waiter.
pub(crate) struct MetadataLease {
    registry: Arc<GroupMetadataRegistry>,
    jid: Jid,
    flight: Arc<MetadataFlight>,
    _release: async_channel::Sender<std::convert::Infallible>,
}

impl MetadataLease {
    /// Close this flight to new joiners and report whether anyone is waiting.
    ///
    /// Closing and deciding are atomic: a caller admitted after the leader
    /// decided nobody was waiting would find the flight closed and empty, and
    /// query again on the strength of a round trip that had just succeeded.
    fn close(&self) -> bool {
        let mut inner = self.registry.lock_inner();
        // Retired first, so nobody else can join; the count read after it,
        // still under the lock, therefore covers everyone who could.
        let publish = match inner.as_mut() {
            Some(inner) => {
                Self::retire(&mut inner.flights, &self.jid, &self.flight);
                self.flight
                    .waiters
                    .load(std::sync::atomic::Ordering::Acquire)
                    > 0
            }
            None => false,
        };
        GroupMetadataRegistry::reclaim_idle(&mut inner);
        publish
    }

    fn publish(&self, outcome: FlightOutcome) {
        // Waiters cannot read the result until the lease drops.
        *self.flight.result() = Some(Arc::new(outcome));
    }

    /// Remove this flight, but only where the registered one is still ours: the
    /// entry may already belong to a later caller.
    fn retire(
        inflight: &mut HashMap<Jid, Arc<MetadataFlight>>,
        jid: &Jid,
        flight: &Arc<MetadataFlight>,
    ) {
        if let std::collections::hash_map::Entry::Occupied(entry) = inflight.entry(jid.clone())
            && Arc::ptr_eq(entry.get(), flight)
        {
            entry.remove();
        }
    }
}

impl Drop for MetadataLease {
    fn drop(&mut self) {
        // Idempotent: a leader that reached `finish` is already gone from the
        // map, and one that died never got there.
        let mut inner = self.registry.lock_inner();
        if let Some(inner) = inner.as_mut() {
            Self::retire(&mut inner.flights, &self.jid, &self.flight);
        }
        GroupMetadataRegistry::reclaim_idle(&mut inner);
    }
}

impl GroupMetadataRegistry {
    #[inline(never)]
    fn lock_inner(&self) -> std::sync::MutexGuard<'_, Option<Box<RegistryInner>>> {
        // Nothing in these critical sections can unwind, so honouring poison
        // would strand a group with no way to ever query it again.
        self.inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Free the inner state once no flights, bulk refreshes, or dirty
    /// notices remain.
    fn reclaim_idle(inner: &mut Option<Box<RegistryInner>>) {
        if inner.as_ref().is_some_and(|inner| {
            inner.flights.is_empty() && inner.bulk.is_none() && inner.groups_dirty.is_none()
        }) {
            *inner = None;
        }
    }

    /// Count this caller in and hand it the gate. The state is allocated
    /// on first use; the count is incremented inside the same lock that
    /// retires it, so a counted caller can never lose its state.
    fn begin_bulk_refresh(self: &Arc<Self>) -> BulkRefreshGuard {
        let gate = {
            let mut inner = self.lock_inner();
            let state = inner
                .get_or_insert_default()
                .bulk
                .get_or_insert_with(|| Box::new(BulkState::new()));
            state.tenants += 1;
            Arc::clone(&state.gate)
        };
        BulkRefreshGuard {
            registry: Arc::clone(self),
            gate,
        }
    }

    /// Start the journal over for the refresh that just took the gate.
    fn reset_bulk_journal(&self) {
        let mut inner = self.lock_inner();
        if let Some(state) = inner.as_mut().and_then(|inner| inner.bulk.as_mut()) {
            state.revision = 0;
            state.changed_at.clear();
        }
    }

    /// Record one guard-mediated snapshot change for the running refresh,
    /// if any. No-op outside a refresh, so warm hits allocate nothing.
    fn note_bulk_mutation(&self, jid: &Jid) {
        let mut inner = self.lock_inner();
        if let Some(state) = inner.as_mut().and_then(|inner| inner.bulk.as_mut()) {
            state.revision = state.revision.wrapping_add(1);
            let revision = state.revision;
            state.changed_at.insert(jid.clone(), revision);
        }
    }

    /// The journal revision a request about to go out is measured against:
    /// changes at or before it predate the request, later ones land during
    /// its flight.
    fn bulk_checkpoint(&self) -> u64 {
        self.lock_inner()
            .as_ref()
            .and_then(|inner| inner.bulk.as_ref())
            .map(|state| state.revision)
            .unwrap_or(0)
    }

    fn bulk_changed_after(&self, jid: &Jid, checkpoint: u64) -> bool {
        self.lock_inner()
            .as_ref()
            .and_then(|inner| inner.bulk.as_ref())
            .is_some_and(|state| {
                state
                    .changed_at
                    .get(jid)
                    .is_some_and(|revision| *revision > checkpoint)
            })
    }

    /// Callers admitted to this group's flight, if one is in flight.
    ///
    /// Exposed so a test can wait for a joiner to be registered instead of
    /// yielding a fixed number of times and hoping: a joiner that had not
    /// claimed yet would become a leader, and the test would be asserting the
    /// scheduler.
    #[cfg(test)]
    pub(crate) fn waiters_for(&self, jid: &Jid) -> Option<usize> {
        self.lock_inner()
            .as_ref()
            .and_then(|inner| inner.flights.get(jid))
            .map(|flight| flight.waiters.load(std::sync::atomic::Ordering::Acquire))
    }

    /// Number of groups currently being queried. Reported by `memory_report()`;
    /// normally zero. Never allocates: an absent inner state reads as zero.
    pub(crate) fn len(&self) -> usize {
        self.lock_inner()
            .as_ref()
            .map(|inner| inner.flights.len())
            .unwrap_or(0)
    }

    /// Become the caller that queries this group, or join the one that already
    /// is.
    ///
    /// Returns the flight itself rather than a bare "someone else has it", so
    /// there is no second lookup for the leader to finish and vanish between.
    /// Synchronous, so two callers cannot both come away as leader.
    fn claim(self: &Arc<Self>, jid: &Jid) -> MetadataClaim {
        let mut inner = self.lock_inner();
        let flights = &mut inner.get_or_insert_default().flights;
        if let Some(flight) = flights.get(jid) {
            // Counted under the registry lock, which is the same one the leader
            // publishes under — so a caller either lands before the leader
            // decides, and is seen, or cannot land at all.
            flight
                .waiters
                .fetch_add(1, std::sync::atomic::Ordering::Release);
            return MetadataClaim::Joined(flight.clone());
        }
        let (release, released) = async_channel::bounded(1);
        let flight = Arc::new(MetadataFlight {
            waiters: std::sync::atomic::AtomicUsize::new(0),
            result: std::sync::Mutex::new(None),
            released,
        });
        flights.insert(jid.clone(), flight.clone());
        MetadataClaim::Leader(MetadataLease {
            registry: self.clone(),
            jid: jid.clone(),
            flight,
            _release: release,
        })
    }
}

/// What replacing the stored roster owes retirement preservation,
/// decided by the read half before any write starts.
enum RetirementPreservation {
    NotNeeded,
    RecordIntent,
    Blocked,
}

// Store identities are only compared while their clients hold the backing Arcs.
// Registrations are weak so a cancelled waiter never pins a group or a store.
mod publication {
    use super::{Client, GroupMetadataRegistry, GroupRoutingInfo, Jid, same_routing_snapshot};
    use async_lock::{Mutex as Lane, MutexGuardArc};
    use std::hash::{BuildHasher, RandomState};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, LazyLock, Mutex, Weak};

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    enum Store {
        Backend(usize),
        Cache(usize),
    }

    #[derive(Clone, Copy)]
    struct Stores {
        backend: Store,
        cache: Option<Store>,
    }

    impl Stores {
        fn of(client: &Client) -> Self {
            Self {
                backend: Store::Backend(
                    std::ptr::from_ref(client.persistence_manager.backend_ref()).addr(),
                ),
                // All group wrappers use the same namespace on the configured store.
                cache: client
                    .cache_config
                    .group_cache_store
                    .as_ref()
                    .map(|store| Store::Cache(Arc::as_ptr(store).addr())),
            }
        }
    }

    #[derive(Clone, Copy)]
    pub(super) enum Change {
        Roster,
        CacheOnly,
    }

    // A bulk IQ does not know its group IDs until the reply. Register only
    // active readers so a peer can invalidate an answer still in flight.
    static BULK: Mutex<Vec<(Stores, Weak<GroupMetadataRegistry>)>> = Mutex::new(Vec::new());

    pub(super) struct BulkReader<'a>(&'a Client);

    impl<'a> BulkReader<'a> {
        pub(super) fn register(client: &'a Client) -> Self {
            let reader = (
                Stores::of(client),
                Arc::downgrade(&client.group_metadata_inflight),
            );
            BULK.lock().unwrap_or_else(|p| p.into_inner()).push(reader);
            Self(client)
        }
    }

    impl Drop for BulkReader<'_> {
        fn drop(&mut self) {
            let registry = Arc::as_ptr(&self.0.group_metadata_inflight);
            BULK.lock()
                .unwrap_or_else(|p| p.into_inner())
                .retain(|(_, reader)| reader.as_ptr() != registry);
        }
    }

    pub(super) fn note_mutation(guards: &Guards, client: &Client, jid: &Jid, change: Change) {
        if guards.stores.cache.is_some() {
            super::recovery_state::forget_replacement(client, jid);
        }
        if matches!(change, Change::Roster) {
            guards.stores.backend.begin_change();
            super::recovery_state::observe_caches(
                client,
                jid,
                super::recovery_state::Event::Change,
            );
        }
        if let Some(cache) = &guards.stores.cache {
            cache.begin_change();
        }
        let readers = BULK.lock().unwrap_or_else(|p| p.into_inner());
        if readers.is_empty() {
            return;
        }
        let stores = &guards.stores;
        for (other, reader) in readers.iter() {
            let affected = reader.as_ptr() == Arc::as_ptr(&client.group_metadata_inflight)
                || stores
                    .cache
                    .as_ref()
                    .is_some_and(|c| Some(c.key.0) == other.cache)
                || (matches!(change, Change::Roster) && stores.backend.key.0 == other.backend);
            if affected && let Some(registry) = reader.upgrade() {
                registry.note_bulk_mutation(jid);
            }
        }
    }

    type Key = (Store, Jid);
    #[inline(never)]
    fn same_key(a: &Key, b: &Key) -> bool {
        a.0 == b.0 && super::same_exact_jid(&a.1, &b.1)
    }
    type Bucket = Mutex<Vec<(Key, Weak<Registration>)>>;
    #[derive(Debug)]
    struct Registration {
        key: Key,
        revision: AtomicUsize,
        registering: AtomicUsize,
        restriction_notice: portable_atomic::AtomicU64,
        published: Mutex<Option<Arc<GroupRoutingInfo>>>,
        lock: Arc<Lane<()>>,
    }

    // Buckets hold only active publishers and waiters. Hash collisions share
    // a short registry lookup, never a lock held across I/O.
    fn bucket(key: &Key) -> &'static Bucket {
        static HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);
        static LANES: [Bucket; 64] = [const { Mutex::new(Vec::new()) }; 64];
        &LANES[HASHER.hash_one(key) as usize % LANES.len()]
    }

    // Readers can begin during a write. An odd revision cannot survive
    // release of the lane, even when the writer was cancelled.
    impl Registration {
        fn begin_change(&self) {
            self.revision.fetch_or(1, Ordering::Relaxed);
            self.set_publication(None);
        }

        fn set_publication(&self, info: Option<&Arc<GroupRoutingInfo>>) {
            *self.published.lock().unwrap_or_else(|p| p.into_inner()) = info.cloned();
        }

        fn matches(&self, before: usize, after: usize, info: &Arc<GroupRoutingInfo>) -> bool {
            let current = self.revision.load(Ordering::Relaxed);
            if current == before {
                return true;
            }
            // An odd sample includes the writer still finishing the read's
            // publication. Never accept a later mutation or a disk-only patch.
            if current != after.wrapping_add(after & 1) {
                return false;
            }
            let published = self.published.lock().unwrap_or_else(|p| p.into_inner());
            same_routing_snapshot(Some(info), published.as_ref())
        }

        fn finish_change(&self) {
            let revision = self.revision.load(Ordering::Relaxed);
            if revision & 1 != 0 {
                self.revision
                    .store(revision.wrapping_add(1), Ordering::Relaxed);
            }
        }
    }

    impl Drop for Registration {
        fn drop(&mut self) {
            let mut lanes = bucket(&self.key).lock().unwrap_or_else(|p| p.into_inner());
            if let Some(index) = lanes
                .iter()
                .position(|(key, lane)| same_key(key, &self.key) && lane.strong_count() == 0)
            {
                lanes.swap_remove(index);
            }
        }
    }

    fn lane(store: Store, jid: &Jid) -> Arc<Registration> {
        let key = (store, jid.clone());
        let mut lanes = bucket(&key).lock().unwrap_or_else(|p| p.into_inner());
        if let Some(lane) = lanes
            .iter()
            .find_map(|(k, lane)| same_key(k, &key).then(|| lane.upgrade()).flatten())
        {
            return lane;
        }
        let lane = Arc::new(Registration {
            key: key.clone(),
            revision: AtomicUsize::new(0),
            registering: AtomicUsize::new(0),
            restriction_notice: portable_atomic::AtomicU64::new(0),
            published: Mutex::new(None),
            lock: Arc::new(Lane::new(())),
        });
        lanes.push((key, Arc::downgrade(&lane)));
        lane
    }

    #[derive(Clone, Debug)]
    struct Shared {
        backend: Arc<Registration>,
        cache: Option<Arc<Registration>>,
    }

    impl Shared {
        fn registrations(&self) -> impl Iterator<Item = &Arc<Registration>> {
            std::iter::once(&self.backend).chain(&self.cache)
        }

        fn clear_restrictions_through(&self, capture: u64) {
            for store in self.registrations() {
                let seq = store.restriction_notice.load(Ordering::Acquire);
                if seq != 0 && seq <= capture {
                    let _ = store.restriction_notice.compare_exchange(
                        seq,
                        0,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                }
            }
        }

        fn new(client: &Client, jid: &Jid) -> Self {
            let stores = Stores::of(client);
            Self {
                backend: lane(stores.backend, jid),
                cache: stores.cache.map(|store| lane(store, jid)),
            }
        }

        fn revisions(&self) -> Revisions {
            (
                self.backend.revision.load(Ordering::Relaxed),
                self.cache
                    .as_ref()
                    .map_or(0, |store| store.revision.load(Ordering::Relaxed)),
            )
        }
    }

    type Revisions = (usize, usize);

    // A cold IQ holds the lane until it publishes. Its reply can clear the
    // cache marks before the queued invalidation runs. Only the latest
    // notice's drain or a full reply covering it can clear the veto.
    pub(super) struct RestrictionUpdate(Shared, u64);

    impl RestrictionUpdate {
        pub(super) fn begin(
            client: &Client,
            jid: &Jid,
            register: impl FnOnce() -> u64,
        ) -> (u64, Self) {
            let stores = Shared::new(client, jid);
            // Sequence assignment waits on the registry. Keep the veto visible
            // through that wait, even if an older notice finishes meanwhile.
            for store in stores.registrations() {
                store.registering.fetch_add(1, Ordering::AcqRel);
            }
            let seq = register();
            for store in stores.registrations() {
                store.restriction_notice.fetch_max(seq, Ordering::AcqRel);
                store.registering.fetch_sub(1, Ordering::Release);
            }
            (seq, Self(stores, seq))
        }
    }

    impl Drop for RestrictionUpdate {
        fn drop(&mut self) {
            self.0.clear_restrictions_through(self.1);
        }
    }

    // Hold registrations across IQ and session waits. Only an ordinary cache
    // read can observe the publication of a new roster during the read.
    #[derive(Debug)]
    pub(super) struct Checkpoint {
        stores: Shared,
        before: Revisions,
        after: Revisions,
    }

    impl Checkpoint {
        fn new(stores: Shared) -> Self {
            let before = stores.revisions();
            Self {
                stores,
                before,
                after: before,
            }
        }

        pub(super) fn capture(client: &Client, jid: &Jid) -> Self {
            Self::new(Shared::new(client, jid))
        }

        pub(super) fn finish_read(&mut self) {
            self.after = self.stores.revisions();
        }

        pub(super) fn unchanged(&self) -> bool {
            self.before == self.stores.revisions()
        }

        pub(super) fn stable_during(&self, check: impl FnOnce() -> bool) -> bool {
            // A slow comparison can race a notice or see the previous
            // publication between the odd revision and the writer clearing it.
            let before = self.stores.revisions();
            (before.0 | before.1) & 1 == 0
                && check()
                && self.stores.registrations().all(|store| {
                    store.registering.load(Ordering::Acquire) == 0
                        && store.restriction_notice.load(Ordering::Acquire) == 0
                })
                && self.stores.revisions() == before
        }

        pub(super) fn same_roster(&self, info: &GroupRoutingInfo) -> bool {
            self.stores
                .registrations()
                .zip([self.before.0, self.before.1])
                .all(|(store, before)| {
                    store.revision.load(Ordering::Relaxed) == before
                        || store
                            .published
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .as_ref()
                            .is_some_and(|current| current.same_roster(info))
                })
        }

        pub(super) fn matches(&self, info: &Arc<GroupRoutingInfo>) -> bool {
            self.stores
                .backend
                .matches(self.before.0, self.after.0, info)
                && self
                    .stores
                    .cache
                    .as_ref()
                    .is_none_or(|cache| cache.matches(self.before.1, self.after.1, info))
        }
    }

    pub(super) struct Guards {
        _local: MutexGuardArc<()>,
        _backend: MutexGuardArc<()>,
        _cache: Option<MutexGuardArc<()>>,
        stores: Shared,
    }

    impl Guards {
        pub(super) fn confirm_restriction(&self, capture: u64) {
            self.stores.clear_restrictions_through(capture);
        }

        fn finish_changes(&self) {
            self.stores.backend.finish_change();
            if let Some(cache) = &self.stores.cache {
                cache.finish_change();
            }
        }

        pub(super) fn checkpoint(&self) -> Checkpoint {
            self.finish_changes();
            Checkpoint::new(self.stores.clone())
        }

        pub(super) fn published(&self, change: Change, info: &Arc<GroupRoutingInfo>) {
            if matches!(change, Change::Roster) {
                self.stores.backend.set_publication(Some(info));
            }
            if let Some(cache) = &self.stores.cache {
                cache.set_publication(Some(info));
            }
        }
    }

    impl Drop for Guards {
        fn drop(&mut self) {
            self.finish_changes();
        }
    }

    #[inline(never)]
    pub(super) async fn acquire(client: &Client, jid: &Jid) -> Guards {
        // Always take distribution, backend, then custom cache. Either store
        // can be shared independently, including by a detached publisher.
        let local = client.group_distribution_lock(jid).await;
        let stores = Shared::new(client, jid);
        let backend = stores.backend.lock.lock_arc().await;
        let cache = match &stores.cache {
            Some(store) => Some(store.lock.lock_arc().await),
            None => None,
        };
        Guards {
            _local: local,
            _backend: backend,
            _cache: cache,
            stores,
        }
    }
}

#[derive(Debug)]
pub(crate) struct RetrySnapshot {
    pub(crate) info: Arc<GroupRoutingInfo>,
    checkpoint: publication::Checkpoint,
}

pub(crate) struct SendRouting {
    pub(crate) info: Arc<GroupRoutingInfo>,
    checkpoint: publication::Checkpoint,
    verified: bool,
}

impl SendRouting {
    fn new(info: Arc<GroupRoutingInfo>, checkpoint: publication::Checkpoint) -> Self {
        Self {
            info,
            checkpoint,
            verified: false,
        }
    }

    // A full reply verified this roster under the lane; a failed write
    // behind it does not make it stale for this send.
    fn verified(info: Arc<GroupRoutingInfo>, checkpoint: publication::Checkpoint) -> Self {
        Self {
            info,
            checkpoint,
            verified: true,
        }
    }

    pub(crate) fn roster_is_current(&self) -> bool {
        self.checkpoint
            .stable_during(|| self.checkpoint.same_roster(&self.info))
    }

    // A queued send must not distribute to a member removed while it
    // waited: any later publication on either store invalidates the
    // roster this routing was read from, shared cache included.
    #[inline(never)]
    pub(crate) fn can_distribute(&self, client: &Client, jid: &Jid) -> bool {
        self.checkpoint.stable_during(|| {
            self.checkpoint.matches(&self.info)
                && (self.verified || client.groups().can_distribute(jid, &self.info))
        })
    }
}

impl std::ops::Deref for RetrySnapshot {
    type Target = Arc<GroupRoutingInfo>;
    fn deref(&self) -> &Self::Target {
        &self.info
    }
}

// Run the write in the receipt task. Only an unfinished write needs a
// separate owner when the receipt times out or is cancelled.
struct RetryRetirement<'a> {
    client: &'a Client,
    pending: Option<wacore::runtime::BoxFuture<'static, ()>>,
}

impl Future for RetryRetirement<'_> {
    type Output = ();

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        // Never hand off a future whose poll unwound.
        let Some(mut write) = self.pending.take() else {
            return std::task::Poll::Ready(());
        };
        let status = write.as_mut().poll(cx);
        if status.is_pending() {
            self.pending = Some(write);
        }
        status
    }
}

impl Drop for RetryRetirement<'_> {
    fn drop(&mut self) {
        if let Some(write) = self.pending.take() {
            self.client.runtime.spawn_detached(write);
        }
    }
}

/// Serializes one group's metadata publication with participant mutations and
/// sender-key distribution, reusing the client's existing per-group lane.
/// Keeping the guard in the type prevents persistence and cache publication
/// from accidentally being split across an unlocked await.
pub(crate) struct GroupMetadataGuard<'a> {
    client: &'a Client,
    jid: &'a Jid,
    _guard: publication::Guards,
}

/// A loaded snapshot with its origin. A disk-only roster has not been
/// validated against the server in this process, so patchers must persist
/// it without promoting it to L1. Routing validation promotes it later.
pub(crate) enum LoadedGroupMetadata {
    Warm(Arc<GroupRoutingInfo>),
    DiskOnly(Arc<GroupRoutingInfo>),
    ConfirmedDiskOnly(Arc<GroupRoutingInfo>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct BlobId {
    digest: crate::GroupMetadataBlobDigest,
    mode: AddressingMode,
}

impl BlobId {
    // Legacy records have no unique token. Bind the exception to the
    // stored bytes before PN enrichment or a new cache token changes them.
    #[inline(never)]
    fn new(bytes: &[u8], mode: AddressingMode) -> Self {
        use sha2::Digest as _;
        Self {
            digest: crate::GroupMetadataBlobDigest::from_bytes(sha2::Sha256::digest(bytes).into()),
            mode,
        }
    }

    fn of(info: &GroupRoutingInfo) -> Option<Self> {
        let (namespace, token) = info.publication_identity();
        if namespace == 0 || token == 0 {
            return None;
        }
        Some(Self::new(
            &serde_json::to_vec(info).ok()?,
            info.addressing_mode,
        ))
    }
}

enum CacheSource<'a> {
    Write(Option<&'a [u8]>),
    Promotion(BlobId),
}

#[inline(never)]
fn same_routing_snapshot(
    expected: Option<&Arc<GroupRoutingInfo>>,
    current: Option<&Arc<GroupRoutingInfo>>,
) -> bool {
    let (Some(expected), Some(current)) = (expected, current) else {
        return false;
    };
    Arc::ptr_eq(expected, current)
        || (expected.publication_identity() == current.publication_identity()
            && expected.same_roster(current))
}

impl LoadedGroupMetadata {
    pub(crate) fn info(&self) -> &Arc<GroupRoutingInfo> {
        match self {
            Self::Warm(info) | Self::DiskOnly(info) | Self::ConfirmedDiskOnly(info) => info,
        }
    }

    pub(crate) fn info_mut(&mut self) -> &mut GroupRoutingInfo {
        let info = match self {
            Self::Warm(info) | Self::DiskOnly(info) | Self::ConfirmedDiskOnly(info) => info,
        };
        let info = Arc::make_mut(info);
        // Every patch through here publishes as its own publication,
        // so it must not keep the token of the snapshot it edits.
        info.refresh_publication_token();
        info
    }
}

#[derive(Clone, Copy)]
enum ParticipantModeEvidence {
    None,
    Mode(AddressingMode),
    Contradictory,
}

/// What the notification loader found under the lane.
pub(crate) enum PatchableSnapshot {
    /// A snapshot the notification may patch in place, with its load origin
    /// preserved so a disk-only patch stays cold until routing validates it.
    Patchable(LoadedGroupMetadata),
    /// No snapshot exists. Nothing was invalidated.
    Absent,
    /// A snapshot existed and its recovery delete completed. The roster that
    /// named the old identities is gone, so a Remove cannot resolve its
    /// departed rows by comparing incoming user strings.
    Invalidated,
    /// A snapshot was rejected but NOT deleted yet: L1 was evicted and the
    /// blob marked unusable, and the blob itself remains as durable
    /// evidence until the caller confirms deletion after completing any
    /// owed sender-key retirement. Carries the durable intent token when
    /// the store confirmed one, so the forced retirement clears exactly
    /// that record. Remove-only; Add and Promote delete during recovery
    /// as before.
    RecoveryRequired { token: Option<GroupRetirementToken> },
    /// The roster could not be checked or a recovery delete failed.
    /// Remove still retires the key and withholds the ACK for redelivery.
    /// Carries the durable intent token when one was recorded before the
    /// failure, so the forced retirement reuses it instead of recording a
    /// second intent.
    RecoveryFailed { token: Option<GroupRetirementToken> },
}

/// How thoroughly [`GroupMetadataGuard::try_invalidate_scoped`] must
/// confirm that a persisted blob is gone before reporting success.
#[derive(Clone, Copy, PartialEq, Eq)]
enum InvalidateMode {
    /// Trust the delete result without a readback.
    Fast,
    /// Require a readback showing the blob absent.
    Absence,
    /// Require a readback, but a surviving or unverifiable blob counts
    /// as cleaned up once it is quarantined for unconditional reload.
    AbsenceOrQuarantine,
}

impl GroupMetadataGuard<'_> {
    /// The `groups_dirty` drain turn for one group. Invalidates unless the
    /// registry holds proof that a full server answer for this group
    /// published from a query that began after the notice with sequence
    /// `notice_seq`. The probe runs under this lane, so no publish can land
    /// between it and the invalidation it decides on, and groups without a
    /// proof pay no snapshot lookup. Every snapshot without that proof,
    /// including one published after the notice by an older query or a
    /// local patch, is dropped.
    pub(crate) async fn invalidate_for_groups_dirty(&self, notice_seq: u64) {
        if let Some(snapshot) = self
            .client
            .group_metadata_inflight
            .peek_group_server_refresh(self.jid, notice_seq)
            && let Some(current) = self.current().await
            && self
                .client
                .group_metadata_inflight
                .confirm_group_server_refresh(self.jid, &snapshot, &current)
        {
            log::debug!(
                "groups_dirty: keeping metadata for {} refreshed after the notice",
                self.jid.observe()
            );
            return;
        }
        self.invalidate().await;
    }

    /// Publish on a best-effort basis, logging one redacted warning on
    /// failure. Returns the bytes written when the durable publish
    /// succeeded, so proof admission can gate on the same single attempt
    /// and warning and reuse those bytes for its readback instead of
    /// serializing the snapshot again.
    pub(crate) async fn publish_best_effort_blob(
        &self,
        info: Arc<GroupRoutingInfo>,
    ) -> Option<Vec<u8>> {
        match self.publish_scoped_with_blob(info, None).await {
            Ok(blob) => Some(blob),
            Err(error) => {
                log::warn!(
                    "Failed to publish group metadata for {}: {}",
                    self.jid.observe(),
                    publish_failure_reason(&error)
                );
                None
            }
        }
    }
}

impl GroupMetadataGuard<'_> {
    #[inline(never)]
    pub(crate) async fn current(&self) -> Option<Arc<GroupRoutingInfo>> {
        // A warm entry can outlive a failed eviction of a rejected roster.
        // The warm-rejected mark suppresses it here just as the blob mark
        // suppresses the persisted snapshot; otherwise lane readers patch
        // or serve the snapshot recovery meant to drop. A blob-only mark
        // (a failed patch write behind a newer warm roster) does not
        // suppress the warm entry.
        self.client.groups().routing_snapshot(self.jid).await
    }

    #[inline(never)]
    pub(crate) async fn matches_retry_snapshot(&self, expected: &RetrySnapshot) -> bool {
        if !same_routing_snapshot(Some(&expected.info), self.current().await.as_ref()) {
            return false;
        }
        if !expected.checkpoint.matches(&expected.info) {
            // A peer changed storage without replacing our private cache.
            recovery_state::warm_rejected_remember(self.client, self.jid);
            return false;
        }
        true
    }

    #[inline(never)]
    fn check_warm_reply(
        &self,
        cached: Option<&Arc<GroupRoutingInfo>>,
        reply: Option<&GroupRoutingInfo>,
        current: Option<Option<&Arc<GroupRoutingInfo>>>,
    ) -> Result<(), GroupError> {
        use recovery_state::{Event, observe_caches};
        // A failed removal can leave the original cache entry intact. Only a
        // query started after that failure can confirm membership again.
        if !recovery_state::needs_confirmation(self.client, self.jid)
            && observe_caches(
                self.client,
                self.jid,
                Event::Routing(cached.map(Arc::as_ref), reply),
            )
        {
            return Ok(());
        }
        // Suppress only the snapshot this query actually read. Another
        // backend sharing the cache may have published a verified roster
        // while the IQ was in flight; rejecting the shared entry would hide
        // that fresh roster from every reader, while this caller still
        // fails closed and its next query recovers cold. An unknown entry
        // (failed or stalled read) is suppressed instead: the unchanged
        // stale roster may still be there for other backends, which do not
        // see this backend's failed-removal flag, and suppression is
        // recoverable on the next full refresh.
        if current.is_none() || same_routing_snapshot(cached, current.flatten()) {
            recovery_state::warm_rejected_remember(self.client, self.jid);
        }
        Err(GroupError::InvalidRequest(
            "group changed during routing query".into(),
        ))
    }

    fn begin_retry_publication(&self) {
        // Even an unusable full reply can disprove the previous roster.
        self.note_membership_mutation(None);
        self.client
            .group_metadata_inflight
            .drop_group_server_refresh(self.jid);
        self.reject_marks();
    }

    async fn publish_retry_snapshot(
        &self,
        info: &Arc<GroupRoutingInfo>,
        preservation: RetirementPreservation,
        previous: Option<BlobId>,
        wire: &recovery_state::WirePhones,
    ) -> bool {
        if !self.apply_retirement_preservation(preservation).await {
            self.evict_current().await;
            return false;
        }
        // Refresh sets both rejection marks before handing off the lane.
        // Keep them through readback, including while the new cache entry exists.
        let blob = match self.write_snapshot_blob(info).await {
            Ok(blob) => blob,
            Err(error) => {
                log::warn!(
                    "Failed to persist retry roster for {}: {}",
                    self.jid.observe(),
                    publish_failure_reason(&error)
                );
                return false;
            }
        };
        if !self
            .install_cache(Arc::clone(info), publication::Change::Roster)
            .await
        {
            return false;
        }
        // Backends without group persistence acknowledge a put and return
        // None. A different retained blob would revive old membership on eviction.
        let verify = async {
            let Ok(stored) = self.read_group_metadata_logged("after retry refresh").await else {
                return false;
            };
            if stored.as_ref().is_some_and(|bytes| bytes != &blob) {
                return false;
            }
            match self.client.get_group_cache().get(self.jid).await {
                Some(current) => {
                    if !same_routing_snapshot(Some(info), Some(&current)) {
                        return false;
                    }
                    if let Some(previous) = previous {
                        recovery_state::record_replacement(
                            self.client,
                            self.jid,
                            previous,
                            BlobId::new(&blob, info.addressing_mode),
                            info.participants
                                .iter()
                                .map(|p| wire.contains_key(&p.user))
                                .collect(),
                        );
                    }
                    true
                }
                None => {
                    stored.is_some()
                        && matches!(
                            self.client
                                .get_group_cache()
                                .contains_key_checked(self.jid)
                                .await,
                            Ok(false)
                        )
                }
            }
        };
        let confirmed = matches!(
            wacore::runtime::timeout(
                &*self.client.runtime,
                crate::send::OWNED_MARKING_WAIT,
                verify
            )
            .await,
            Ok(true)
        );
        if confirmed {
            recovery_state::confirm_roster(self.client, self.jid, info);
            recovery_state::blob_forget(self.client, self.jid);
            recovery_state::warm_rejected_forget(self.client, self.jid);
        }
        confirmed
    }

    async fn retry_snapshot(
        &self,
        addressing_only: bool,
    ) -> Result<Option<Arc<GroupRoutingInfo>>, RetryPrepareError> {
        // A roster saved before a removal that this backend could not
        // apply is unconfirmed, however exact its blob identity is. The
        // one exception is the addressing-only fallback after a full
        // reply exactly confirmed that saved roster.
        let needs_confirmation = recovery_state::needs_confirmation(self.client, self.jid);
        // Deny before reading the cache: a stalled custom store must not
        // hold the lane when rejection is already certain. The saved
        // confirmation is shared per backend and only releases the exact
        // Persisted blob it confirmed, never a reader with no rejection.
        let expected = match recovery_state::rejection(self.client, self.jid) {
            None => None,
            Some(recovery_state::Rejection::Persisted(id)) if addressing_only => Some(id),
            Some(_) if needs_confirmation => {
                return Err(RetryPrepareError::GroupRoutingUnavailable);
            }
            Some(_) => None,
        };
        if needs_confirmation
            && !(expected.is_some()
                && recovery_state::saved_roster_confirmed(self.client, self.jid))
        {
            return Err(RetryPrepareError::GroupRoutingUnavailable);
        }
        if !needs_confirmation && let Some(info) = self.current().await {
            return Ok(Some(info));
        }
        // PN fallback requires confirmed absence. An unreadable or quarantined
        // copy might still describe a LID group. A rejection that is not
        // the exact Persisted blob also denies the fallback.
        if expected.is_none() && recovery_state::rejection(self.client, self.jid).is_some() {
            return Err(RetryPrepareError::GroupRoutingUnavailable);
        }
        if recovery_state::blob_contains(self.client, self.jid)
            || !matches!(
                self.client
                    .get_group_cache()
                    .contains_key_checked(self.jid)
                    .await,
                Ok(false)
            )
        {
            return Err(RetryPrepareError::GroupRoutingUnavailable);
        }
        let persisted = self
            .read_persisted()
            .await
            .map_err(|_| RetryPrepareError::GroupRoutingUnavailable)?;
        if let Some(expected) = expected
            && !persisted.as_ref().is_some_and(|(_, id)| *id == expected)
        {
            return Err(RetryPrepareError::GroupRoutingUnavailable);
        }
        Ok(persisted.map(|(info, _)| Arc::new(info)))
    }

    pub(crate) fn current_or_persisted(
        &self,
    ) -> impl Future<Output = Result<Option<LoadedGroupMetadata>, GroupMetadataStoreError>> {
        self.load_for_patch(false)
    }

    pub(crate) async fn warm_for_patch(
        &self,
    ) -> Result<Option<Arc<GroupRoutingInfo>>, GroupMetadataStoreError> {
        Ok(match self.load_for_patch(true).await? {
            Some(LoadedGroupMetadata::Warm(info)) => Some(info),
            _ => None,
        })
    }

    async fn load_for_patch(
        &self,
        warm_only: bool,
    ) -> Result<Option<LoadedGroupMetadata>, GroupMetadataStoreError> {
        let warm = self.current().await;
        let was_warm = warm.is_some();
        if warm_only && !was_warm {
            return Ok(None);
        }
        let base = recovery_state::patch_base(self.client, self.jid);
        if let Some(info) = warm {
            if base
                .as_ref()
                .is_none_or(|proof| proof.matches_base(&info, None))
            {
                return Ok(Some(LoadedGroupMetadata::Warm(info)));
            }
            // An absent, failed or cancelled read must not expose this copy again.
            recovery_state::warm_rejected_remember(self.client, self.jid);
        }
        // Even a cold reader with no peer proof can leave a removal unapplied.
        // An unrelated edit cannot confirm a failed or cancelled read.
        let mut pending = recovery_state::UnconfirmedChange(Some((self.client, self.jid)));
        let Some((mut info, id)) = self.read_persisted().await? else {
            if base.is_none() {
                pending.0 = None;
            }
            return Ok(None);
        };
        // A private cache can predate another client's removal. Only patch
        // the exact version committed by that client, even for an unrelated add.
        if base.is_some_and(|proof| !proof.matches_base(&info, Some(id))) {
            return Err(GroupMetadataStoreError::StalePatchBase);
        }
        if !was_warm {
            Groups::new(self.client)
                .fill_routing_pns(self.jid, &mut info, None)
                .await;
        }
        pending.0 = None;
        let info = Arc::new(info);
        if was_warm {
            return Ok(Some(LoadedGroupMetadata::Warm(info)));
        }
        // Only a patch derived from the confirmed disk copy may advance the
        // exception. The metadata guard spans this read and the patch write.
        Ok(Some(
            match recovery_state::rejection(self.client, self.jid) {
                Some(recovery_state::Rejection::Persisted(expected)) if id == expected => {
                    LoadedGroupMetadata::ConfirmedDiskOnly(info)
                }
                _ => LoadedGroupMetadata::DiskOnly(info),
            },
        ))
    }

    async fn read_persisted(
        &self,
    ) -> Result<Option<(GroupRoutingInfo, BlobId)>, GroupMetadataStoreError> {
        // Patching a blob an invalidation meant to drop and publishing the
        // result would resurrect it and clear the mark; treat it as absent.
        if recovery_state::blob_contains(self.client, self.jid) {
            return Ok(None);
        }
        let Some(blob) = self
            .client
            .groups()
            .read_group_blob_bounded(self.jid)
            .await
            .map_err(|_| GroupMetadataStoreError::ReadTimeout)??
        else {
            return Ok(None);
        };
        let info: GroupRoutingInfo =
            serde_json::from_slice(&blob).map_err(|source| GroupMetadataStoreError::Corrupt {
                jid: self.jid.clone(),
                source,
            })?;
        let id = BlobId::new(&blob, info.addressing_mode);
        Ok(Some((info, id)))
    }

    /// Record an admitted membership change in the running bulk refresh's
    /// journal, called with this lane held at admission, before any
    /// fallible snapshot read, patch, publish, or rotation work. Recording
    /// at admission, whether or not a snapshot exists to patch, is what
    /// stops a refresh whose answer predates the change from publishing
    /// over it. Outside a refresh the journal note is a no-op and allocates
    /// nothing. Returns false only when the scope has retired; callers must
    /// stop before proceeding in that case.
    #[inline(never)]
    pub(crate) fn note_membership_mutation(
        &self,
        scope: Option<crate::client::NotificationScope<'_>>,
    ) -> bool {
        if scope.is_some_and(|scope| !scope.is_current(self.client)) {
            return false;
        }
        publication::note_mutation(
            &self._guard,
            self.client,
            self.jid,
            publication::Change::Roster,
        );
        true
    }

    /// Remove only the L1 entry, leaving any durable blob untouched.
    /// Fallible so a store that cannot confirm removal is not mistaken
    /// for an eviction.
    pub(crate) async fn evict_cache(&self) -> Result<(), crate::cache_store::CacheError> {
        self.client.get_group_cache().try_invalidate(self.jid).await
    }

    async fn install_cache(
        &self,
        info: Arc<GroupRoutingInfo>,
        change: publication::Change,
    ) -> bool {
        publication::note_mutation(&self._guard, self.client, self.jid, change);
        self.client
            .group_metadata_inflight
            .drop_group_server_refresh(self.jid);
        let installed = self
            .client
            .get_group_cache()
            .try_insert(self.jid.clone(), Arc::clone(&info))
            .await
            .is_ok();
        if installed {
            self._guard.published(change, &info);
        }
        installed
    }

    async fn cache(&self, info: Arc<GroupRoutingInfo>, source: CacheSource<'_>) {
        let change = match source {
            CacheSource::Write(_) => publication::Change::Roster,
            CacheSource::Promotion(_) => publication::Change::CacheOnly,
        };
        let mode = info.addressing_mode;
        if self.install_cache(info, change).await {
            recovery_state::warm_rejected_forget(self.client, self.jid);
        } else {
            let persisted = match source {
                CacheSource::Write(Some(blob)) => Some(BlobId::new(blob, mode)),
                CacheSource::Write(None) => {
                    // A failed replacement proves no new bytes. Keep an existing
                    // exception only for the same backend and addressing mode.
                    if let Some(recovery_state::Rejection::Persisted(prior)) =
                        recovery_state::rejection(self.client, self.jid)
                        && prior.mode == mode
                    {
                        return;
                    }
                    None
                }
                CacheSource::Promotion(id) => Some(id),
            };
            recovery_state::reject_cache(self.client, self.jid, persisted);
        }
    }

    #[cfg(test)]
    pub(crate) async fn rotate_sender_key_on_participant_remove(
        &self,
        users: &[&str],
    ) -> Result<(), crate::client::SenderKeyResetError> {
        self.client
            .rotate_sender_key_on_participant_remove_locked(self.jid, users)
            .await
    }

    pub(crate) async fn force_rotate_own_sender_key(
        &self,
    ) -> Result<(), crate::client::SenderKeyResetError> {
        self.client
            .force_rotate_own_sender_key_locked(self.jid)
            .await
    }

    /// Whether the durable blob holds exactly this snapshot. A backend
    /// inheriting the trait-default put returns Ok without storing, so
    /// proof admission needs this readback, not the put's word. Test-only
    /// since proof admission reuses the written bytes through
    /// [`Self::written_blob_matches`] instead of serializing again.
    #[cfg(test)]
    pub(crate) async fn durable_matches(&self, info: &GroupRoutingInfo) -> bool {
        let Ok(expected) = Self::serialize(info, self.jid) else {
            return false;
        };
        self.written_blob_matches(&expected).await
    }

    /// Whether the durable blob holds exactly `expected`. Callers that
    /// just wrote a blob pass the bytes they wrote, so the readback
    /// compares against them instead of serializing the snapshot a
    /// second time. The readback itself stays mandatory. A backend
    /// whose put can succeed without storing would otherwise admit a
    /// proof for bytes nobody retained.
    pub(crate) async fn written_blob_matches(&self, expected: &[u8]) -> bool {
        matches!(
            self.client
                .persistence_manager
                .backend_ref()
                .get_group_metadata(&self.jid.to_string())
                .await,
            Ok(Some(bytes)) if bytes.as_slice() == expected
        )
    }

    pub(crate) async fn publish(&self, info: Arc<GroupRoutingInfo>) -> bool {
        self.publish_with_written_blob(info).await.is_some()
    }

    /// Publish after the retirement preservation check and return the
    /// written blob on durable success. `None` means no blob was written,
    /// either because preservation refused the replacement or because
    /// the best-effort write failed and was logged. A caller that needs
    /// a durability readback reuses the returned bytes for it.
    pub(crate) async fn publish_with_written_blob(
        &self,
        info: Arc<GroupRoutingInfo>,
    ) -> Option<Vec<u8>> {
        if !self
            .preserve_retirement_on_replacement(info.addressing_mode)
            .await
        {
            log::warn!(
                "Skipping group metadata publish for {} until its retirement intent records",
                self.jid
            );
            // The rejected blob stays as the only durable evidence, but the
            // old warm roster must not keep serving sends behind the fresh
            // roster this caller already received. Mark first so a failed
            // eviction still suppresses the warm entry on every read path;
            // the next successful publish overwrites the blob and clears
            // the mark.
            self.reject_marks();
            self.evict_current().await;
            return None;
        }
        self.publish_best_effort_blob(info).await
    }

    /// A refresh replacing a rejected blob must not erase the evidence of
    /// an unfinished retirement. When the persisted snapshot is corrupt or
    /// in another addressing mode, record the retirement intent (and arm
    /// the local duty) before the replacement lands, so a later redelivery
    /// still retires the old sender key instead of deciding from the
    /// refreshed roster alone. Stores without intent support keep only the
    /// process-local duty. Returns false when a real intent-write error
    /// leaves no durable duty: the caller must not overwrite the rejected
    /// blob, which is then the only surviving evidence.
    async fn preserve_retirement_on_replacement(&self, new_mode: AddressingMode) -> bool {
        self.apply_retirement_preservation(self.retirement_preservation(new_mode).await)
            .await
    }

    async fn apply_retirement_preservation(&self, preservation: RetirementPreservation) -> bool {
        match preservation {
            RetirementPreservation::NotNeeded => true,
            RetirementPreservation::Blocked => false,
            RetirementPreservation::RecordIntent => self.record_preservation().await,
        }
    }

    /// The read half of preservation, split out so a caller holding
    /// lanes can cancel the read on connection retirement and recheck
    /// admission before the intent write starts.
    async fn retirement_preservation(&self, new_mode: AddressingMode) -> RetirementPreservation {
        // A failed read cannot prove the blob is absent, so it must not
        // fall through and overwrite what may be the only surviving
        // evidence of an unfinished retirement.
        let blob = match self.read_group_metadata_logged("before publish").await {
            Ok(Some(blob)) => blob,
            Ok(None) => return RetirementPreservation::NotNeeded,
            Err(_) => return RetirementPreservation::Blocked,
        };
        let rejected = match serde_json::from_slice::<GroupRoutingInfo>(&blob) {
            Ok(old) => old.addressing_mode != new_mode,
            Err(_) => true,
        };
        if !rejected {
            return RetirementPreservation::NotNeeded;
        }
        RetirementPreservation::RecordIntent
    }

    /// The write half: once started it runs to completion under the lane.
    async fn record_preservation(&self) -> bool {
        recovery_state::rotation_remember(self.client, self.jid);
        // Suppress the superseded blob and warm roster before the intent
        // await, so a blocked or cancelled put cannot leave either
        // servable. The publish that follows clears the blob mark on a
        // durable write and the warm mark only once the cache replacement
        // is confirmed.
        self.reject_marks();
        self.record_retirement_intent_logged().await.is_ok()
    }

    fn serialize(info: &GroupRoutingInfo, jid: &Jid) -> Result<Vec<u8>, GroupMetadataStoreError> {
        serde_json::to_vec(info).map_err(|error| GroupMetadataStoreError::Serialize {
            jid: jid.clone(),
            source: error,
        })
    }

    async fn write_blob(&self, blob: &[u8]) -> Result<(), GroupMetadataStoreError> {
        let mut write = recovery_state::UnconfirmedChange(Some((self.client, self.jid)));
        self.client
            .persistence_manager
            .backend_ref()
            .put_group_metadata(&self.jid.to_string(), blob)
            .await
            .map_err(|error| GroupMetadataStoreError::Persist {
                jid: self.jid.clone(),
                source: error,
            })?;
        write.0 = None;
        Ok(())
    }

    async fn write_snapshot_blob(
        &self,
        info: &GroupRoutingInfo,
    ) -> Result<Vec<u8>, GroupMetadataStoreError> {
        let blob = Self::serialize(info, self.jid)?;
        self.write_blob(&blob).await?;
        Ok(blob)
    }

    /// Mark the persisted blob unusable after a failed write left it stale
    /// behind a newer roster. The next durable replacement clears the mark.
    fn mark_blob_unusable(&self) {
        recovery_state::blob_remember(self.client, self.jid);
    }

    /// Suppress both the persisted blob and the warm entry: used wherever
    /// recovery rejects the current snapshot. Blob-only marking stays with
    /// `mark_blob_unusable` for failed writes behind a newer warm roster.
    #[inline(never)]
    fn reject_marks(&self) {
        self.client.suppress_group_metadata(self.jid);
    }

    async fn read_group_metadata_logged(
        &self,
        context: &str,
    ) -> Result<Option<Vec<u8>>, wacore::store::error::StoreError> {
        let backend = self.client.persistence_manager.backend_ref();
        match backend.get_group_metadata(&self.jid.to_string()).await {
            Ok(blob) => Ok(blob),
            Err(error) => {
                log::warn!(
                    "Failed to read group metadata {context} for {}: {}",
                    self.jid.observe(),
                    store_failure_reason(&error)
                );
                Err(error)
            }
        }
    }

    /// Persist or publish a patched loaded snapshot by origin. Warm
    /// snapshots publish to L1 through `publish_scoped`. Disk-only
    /// snapshots persist without promotion, after the same scope check.
    pub(crate) async fn publish_patch_scoped(
        &self,
        loaded: LoadedGroupMetadata,
        scope: Option<crate::client::NotificationScope<'_>>,
    ) -> Result<(), GroupMetadataStoreError> {
        let confirmed = matches!(loaded, LoadedGroupMetadata::ConfirmedDiskOnly(_));
        let mode = loaded.info().addressing_mode;
        match loaded {
            LoadedGroupMetadata::Warm(info) => self.publish_scoped(info, scope).await,
            LoadedGroupMetadata::DiskOnly(info) | LoadedGroupMetadata::ConfirmedDiskOnly(info) => {
                if scope.is_some_and(|scope| !scope.is_current(self.client)) {
                    return Err(GroupMetadataStoreError::StaleScope);
                }
                let blob = self.write_snapshot_blob(&info).await?;
                if confirmed {
                    recovery_state::reject_cache(
                        self.client,
                        self.jid,
                        Some(BlobId::new(&blob, info.addressing_mode)),
                    );
                }
                recovery_state::blob_forget(self.client, self.jid);
                recovery_state::record_patch(self.client, self.jid, mode, &blob);
                Ok(())
            }
        }
    }

    /// Publish a voluntary participant patch. Either write failing logs
    /// safely and marks the stale persisted blob unusable.
    async fn publish_patch(&self, loaded: LoadedGroupMetadata) {
        if self.publish_patch_scoped(loaded, None).await.is_err() {
            log::warn!(
                "Failed to persist group metadata patch for {}: \
                 marking the persisted blob unusable",
                self.jid.observe()
            );
            self.mark_blob_unusable();
        }
    }

    pub(crate) async fn publish_scoped(
        &self,
        info: Arc<GroupRoutingInfo>,
        scope: Option<crate::client::NotificationScope<'_>>,
    ) -> Result<(), GroupMetadataStoreError> {
        let mode = info.addressing_mode;
        let blob = self.publish_scoped_with_blob(info, scope).await?;
        recovery_state::record_patch(self.client, self.jid, mode, &blob);
        Ok(())
    }

    /// Publish and return the blob that was written. The blob comes back
    /// only when the durable put reported success. The cache install runs
    /// either way once storage starts, as it did before this split.
    pub(crate) async fn publish_scoped_with_blob(
        &self,
        info: Arc<GroupRoutingInfo>,
        scope: Option<crate::client::NotificationScope<'_>>,
    ) -> Result<Vec<u8>, GroupMetadataStoreError> {
        if scope.is_some_and(|scope| !scope.is_current(self.client)) {
            return Err(GroupMetadataStoreError::StaleScope);
        }
        let blob = Self::serialize(&info, self.jid)?;
        let res = self.write_blob(&blob).await;
        if res.is_ok() {
            recovery_state::blob_forget(self.client, self.jid);
        }

        // Once storage starts, finish cache publication under the same lock.
        // Retirement cannot undo a storage commit.
        self.cache(info, CacheSource::Write(res.is_ok().then_some(&blob)))
            .await;

        res.map(|()| blob)
    }

    fn jid_mode_family(jid: &Jid) -> Option<AddressingMode> {
        if jid.server.is_pn_family() {
            Some(AddressingMode::Pn)
        } else if jid.server.is_lid_family() {
            Some(AddressingMode::Lid)
        } else {
            None
        }
    }

    /// Addressing-mode evidence from one notification's participants.
    ///
    /// The roster identity is the participant `jid` family. The `phone_number`
    /// and `lid` fields are aliases for that identity, so each must sit in its
    /// own family or the shape itself is contradictory. Participants outside
    /// both families (bots, interop agents) carry no mode evidence and never
    /// contradict a snapshot.
    fn participant_mode_evidence(participants: &[GroupParticipantInfo]) -> ParticipantModeEvidence {
        let mut evidence: Option<AddressingMode> = None;
        for participant in participants {
            if participant
                .phone_number
                .as_ref()
                .is_some_and(|pn| Self::jid_mode_family(pn) != Some(AddressingMode::Pn))
                || participant
                    .lid
                    .as_ref()
                    .is_some_and(|lid| Self::jid_mode_family(lid) != Some(AddressingMode::Lid))
            {
                return ParticipantModeEvidence::Contradictory;
            }
            if let Some(participant_family) = Self::jid_mode_family(&participant.jid) {
                match evidence {
                    None => evidence = Some(participant_family),
                    Some(previous) if previous == participant_family => {}
                    Some(_) => return ParticipantModeEvidence::Contradictory,
                }
            }
        }
        match evidence {
            Some(mode) => ParticipantModeEvidence::Mode(mode),
            None => ParticipantModeEvidence::None,
        }
    }

    /// Rotation for a notification Remove, decided from one device-row
    /// read. A matching row rotates through the shared state reset.
    /// Without a match, force only when the namespace cannot be proved
    /// from the incoming evidence. Contradictory evidence proves nothing,
    /// so any warm row forces. A read failure forces, mirroring the
    /// conditional path. Neutral evidence never forces.
    pub(crate) async fn rotate_sender_key_on_remove(
        &self,
        users: &[&str],
        participants: &[GroupParticipantInfo],
    ) -> Result<(), crate::client::SenderKeyResetError> {
        if recovery_state::rotation_contains(self.client, self.jid)
            || self.retirement_intent_pending().await.unwrap_or(true)
        {
            return self.force_retire_sender_key_on_remove().await;
        }
        enum Rotation {
            Skip,
            Force,
        }
        let decision = match self
            .client
            .persistence_manager
            .get_sender_key_devices(&self.jid.to_string())
            .await
        {
            Err(_) => Rotation::Force,
            Ok(rows) => {
                if rows
                    .iter()
                    .any(|row| Client::sender_key_row_matches_removed(row, users))
                {
                    Rotation::Force
                } else {
                    let force = match Self::participant_mode_evidence(participants) {
                        ParticipantModeEvidence::Mode(incoming) => {
                            rows.iter().any(|(jid_str, warm)| {
                                *warm
                                    && jid_str.parse::<Jid>().ok().is_some_and(|row_jid| {
                                        Self::jid_mode_family(&row_jid)
                                            .is_some_and(|family| family != incoming)
                                    })
                            })
                        }
                        ParticipantModeEvidence::Contradictory => {
                            rows.iter().any(|(_, warm)| *warm)
                        }
                        ParticipantModeEvidence::None => false,
                    };
                    if force {
                        Rotation::Force
                    } else {
                        Rotation::Skip
                    }
                }
            }
        };
        match decision {
            Rotation::Skip => Ok(()),
            Rotation::Force => self.retire_recorded().await,
        }
    }

    /// A removal must rotate on a read error. A denied receipt may only
    /// finish a recorded obligation, so it needs to distinguish that error.
    async fn retirement_intent_pending(&self) -> Option<bool> {
        match self
            .client
            .persistence_manager
            .backend_ref()
            .group_retirement_intent(&self.jid.to_string())
            .await
        {
            Ok(token) => Some(token.is_some()),
            Err(error) if intent_unsupported(&error) => Some(false),
            Err(error) => {
                log::warn!(
                    "Failed to read group retirement intent for {}: {}",
                    self.jid.observe(),
                    store_failure_reason(&error)
                );
                None
            }
        }
    }

    /// Record the retirement intent under a fresh token. Returns the
    /// token when the store confirmed the record and `None` when the
    /// store reports unsupported. Real errors propagate to the caller.
    async fn record_retirement_intent(
        &self,
    ) -> Result<Option<GroupRetirementToken>, wacore::store::error::StoreError> {
        let token = GroupRetirementToken::from_bytes(rand::random());
        match self
            .client
            .persistence_manager
            .backend_ref()
            .put_group_retirement_intent(&self.jid.to_string(), &token)
            .await
        {
            Ok(()) => Ok(Some(token)),
            Err(error) if intent_unsupported(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Record the retirement intent, logging a failure once for every
    /// caller. Each caller arms the local duty before calling and decides
    /// what a failure means for its own operation.
    async fn record_retirement_intent_logged(
        &self,
    ) -> Result<Option<GroupRetirementToken>, wacore::store::error::StoreError> {
        match self.record_retirement_intent().await {
            Ok(token) => Ok(token),
            Err(error) => {
                log::warn!(
                    "Failed to record group retirement intent for {}: {}",
                    self.jid.observe(),
                    store_failure_reason(&error)
                );
                Err(error)
            }
        }
    }

    /// Record the retirement duty locally and durably, rotate through the
    /// shared state reset, and clear both duties only when durable key
    /// deletion, tracking reset, and intent clearing all succeed.
    /// Recording first means cancellation during the rotation cannot lose
    /// the obligation in this process or, where the store supports it,
    /// after a reopen.
    async fn retire_recorded(&self) -> Result<(), crate::client::SenderKeyResetError> {
        self.retire_recorded_with(None).await
    }

    async fn retire_recorded_with(
        &self,
        pre_recorded: Option<GroupRetirementToken>,
    ) -> Result<(), crate::client::SenderKeyResetError> {
        recovery_state::rotation_remember(self.client, self.jid);
        let mut intent_error = None;
        let durable_token = match pre_recorded {
            Some(token) => Some(token),
            None => match self.record_retirement_intent_logged().await {
                Ok(token) => token,
                Err(error) => {
                    // The local duty is already armed. Retire through the
                    // existing path anyway so a failed intent write can
                    // never leave the old chain in use, but keep the
                    // error: the caller must withhold the ACK until a
                    // redelivery records the intent durably.
                    intent_error = Some(error);
                    None
                }
            },
        };
        let group_jid = self.jid.to_string();
        match self.client.rotate_own_sender_key_state(&group_jid).await {
            Ok(()) => {
                if let Some(token) = durable_token {
                    match self
                        .client
                        .persistence_manager
                        .backend_ref()
                        .clear_group_retirement_intent(&group_jid, &token)
                        .await
                    {
                        Ok(true) => {}
                        Ok(false) => {
                            log::warn!(
                                "Group retirement intent superseded for {}",
                                self.jid.observe()
                            );
                            return Err(wacore::store::error::StoreError::Io(
                                std::io::Error::other("group retirement intent superseded"),
                            )
                            .into());
                        }
                        Err(error) => {
                            log::warn!(
                                "Failed to clear group retirement intent for {}: {}",
                                self.jid.observe(),
                                store_failure_reason(&error)
                            );
                            return Err(error.into());
                        }
                    }
                }
                if let Some(error) = intent_error {
                    // Rotation landed, but the duty was never recorded
                    // durably. Keep the local duty armed and fail so the
                    // notification stays unacknowledged until a redelivery
                    // records the intent and rotates idempotently.
                    return Err(error.into());
                }
                recovery_state::rotation_forget(self.client, self.jid);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Force-rotate the own sender key for a recovery Remove. The duty is
    /// recorded before the attempt, so cancellation cannot lose it, and
    /// cleared only when both durable key deletion and tracking reset
    /// succeed. It outlives any roster refresh until then.
    pub(crate) async fn force_retire_sender_key_on_remove(
        &self,
    ) -> Result<(), crate::client::SenderKeyResetError> {
        self.retire_recorded().await
    }

    /// Force-retire with the token the loader already recorded durably, so
    /// the rotation clears exactly that intent and never replaces a newer
    /// one recorded after it.
    pub(crate) async fn force_retire_sender_key_on_remove_with_token(
        &self,
        token: Option<GroupRetirementToken>,
    ) -> Result<(), crate::client::SenderKeyResetError> {
        self.retire_recorded_with(token).await
    }

    async fn recover_snapshot(
        &self,
        scope: crate::client::NotificationScope<'_>,
        owe_rotation: bool,
    ) -> Result<PatchableSnapshot, GroupMetadataStoreError> {
        if owe_rotation {
            // Record the duty and mark the blob unusable before evicting.
            // The blob itself stays as durable evidence until the caller
            // completes the owed retirement and confirms deletion, so a
            // reopened handle re-derives the same recovery.
            if !scope.is_current(self.client) {
                return Err(GroupMetadataStoreError::StaleScope);
            }
            recovery_state::rotation_remember(self.client, self.jid);
            self.reject_marks();
            // Evict before the intent write await, so a blocked or
            // cancelled put can never leave the rejected warm roster
            // servable. The blob stays as durable evidence either way.
            if let Err(error) = self.client.get_group_cache().try_invalidate(self.jid).await {
                self.warn_cache_evict_failed(&error);
                return Ok(PatchableSnapshot::RecoveryFailed { token: None });
            }
            // Checked eviction succeeded, so no warm entry remains for the
            // warm mark to suppress during the intent write.
            recovery_state::warm_rejected_forget(self.client, self.jid);
            // On failure the local duty and blob mark are already armed, so
            // deferring still cannot leave the rejected snapshot in service.
            let token = self.record_retirement_intent_logged().await.ok().flatten();
            return Ok(PatchableSnapshot::RecoveryRequired { token });
        }
        // Add/Promote do not retire the own key themselves, but deleting
        // the rejected blob here must not erase the fallback evidence a
        // later Remove redelivery depends on. Record the intent and arm
        // the local duty before discarding a blob that is still present,
        // exactly as a refresh publish does. If the intent cannot record
        // (or the blob cannot be read), leave the blob intact and marked
        // unavailable to routing so a redelivery retries the recovery.
        if !scope.is_current(self.client) {
            return Err(GroupMetadataStoreError::StaleScope);
        }
        // Suppress the rejected roster before the preservation read: while
        // that read waits (or if this operation is cancelled during it),
        // cache-preferred routing must not return the rejected warm entry.
        // An absent blob clears only the premature blob mark below; the
        // warm mark stays until a checked eviction confirms the entry is
        // gone, since an absent blob does not prove the warm entry absent.
        self.reject_marks();
        match self
            .read_group_metadata_logged("before recovery delete")
            .await
        {
            Ok(None) => {
                recovery_state::blob_forget(self.client, self.jid);
            }
            Ok(Some(_)) => {
                recovery_state::rotation_remember(self.client, self.jid);
                // Evict before the intent write await, as on the Remove
                // path, so a blocked or cancelled put cannot leave the
                // rejected warm roster servable; the mark suppresses it
                // even if the eviction itself fails.
                self.evict_current().await;
                if self.record_retirement_intent_logged().await.is_err() {
                    return Ok(PatchableSnapshot::RecoveryFailed { token: None });
                }
            }
            Err(_) => {
                self.evict_current().await;
                return Ok(PatchableSnapshot::RecoveryFailed { token: None });
            }
        }
        match self
            .try_invalidate_scoped(Some(scope), InvalidateMode::Absence)
            .await
        {
            Ok(()) => Ok(PatchableSnapshot::Invalidated),
            Err(GroupMetadataStoreError::StaleScope) => Err(GroupMetadataStoreError::StaleScope),
            Err(_) => Ok(PatchableSnapshot::RecoveryFailed { token: None }),
        }
    }

    /// Complete a deferred recovery delete after the owed retirement has
    /// succeeded. Checked eviction and a confirmation readback run under
    /// the lane, exactly as for an immediate recovery.
    pub(crate) async fn confirm_recovery_delete(
        &self,
        scope: crate::client::NotificationScope<'_>,
    ) -> Result<(), GroupMetadataStoreError> {
        self.try_invalidate_scoped(Some(scope), InvalidateMode::Absence)
            .await
    }

    /// Load the snapshot a participant notification may patch in place.
    ///
    /// A snapshot is unpatchable when any mode evidence contradicts it, and a
    /// blob that no longer parses is dropped the same way. The loaded origin
    /// is preserved in the outcome, so a disk-only patch stays cold through
    /// `publish_patch_scoped` until conditional routing validates it. The
    /// scope cancels only the read. A started recovery delete finishes under
    /// this lane, and the caller rechecks the scope before dispatching or
    /// ACKing. A failed roster read or recovery delete must still let Remove
    /// retire its sender key under the lane while withholding the ACK.
    pub(crate) async fn patchable_snapshot_scoped(
        &self,
        scope: crate::client::NotificationScope<'_>,
        explicit_mode: Option<AddressingMode>,
        participants: &[GroupParticipantInfo],
        owe_rotation: bool,
    ) -> Result<PatchableSnapshot, GroupMetadataStoreError> {
        let loaded = match scope.run(self.client, self.current_or_persisted()).await {
            Some(loaded) => loaded,
            None => return Err(GroupMetadataStoreError::StaleScope),
        };
        let participant_evidence = Self::participant_mode_evidence(participants);
        match loaded {
            Ok(Some(loaded)) => {
                let contradicts = matches!(
                    participant_evidence,
                    ParticipantModeEvidence::Contradictory
                ) || explicit_mode
                    .is_some_and(|mode| mode != loaded.info().addressing_mode)
                    || matches!(
                        participant_evidence,
                        ParticipantModeEvidence::Mode(mode) if mode != loaded.info().addressing_mode
                    );
                if contradicts {
                    self.recover_snapshot(scope, owe_rotation).await
                } else {
                    Ok(PatchableSnapshot::Patchable(loaded))
                }
            }
            Ok(None) => {
                if recovery_state::blob_contains(self.client, self.jid) {
                    self.recover_snapshot(scope, owe_rotation).await
                } else {
                    Ok(PatchableSnapshot::Absent)
                }
            }
            Err(GroupMetadataStoreError::Corrupt { .. }) => {
                self.recover_snapshot(scope, owe_rotation).await
            }
            Err(
                GroupMetadataStoreError::ReadTimeout
                | GroupMetadataStoreError::StalePatchBase
                | GroupMetadataStoreError::Store(_),
            ) if owe_rotation && scope.is_current(self.client) => {
                Ok(PatchableSnapshot::RecoveryFailed { token: None })
            }
            Err(error) => Err(error),
        }
    }

    /// Drop this group's snapshot, in memory and on disk.
    ///
    /// The cache goes first. A lookup defaults to `Freshness::CachePreferred`
    /// and a send does not take this lane, so for as long as the snapshot is
    /// readable a concurrent send can encrypt to a participant set the group no
    /// longer has — and the persisted delete is an `await` on storage, which is
    /// exactly the pause that would let one through.
    #[inline(never)]
    pub(crate) async fn invalidate(&self) -> bool {
        self.invalidate_scoped(None).await
    }

    /// True only when the snapshot cannot be served again: the cache
    /// eviction landed and the persisted blob is either deleted or
    /// quarantined for unconditional reload.
    pub(crate) async fn invalidate_scoped(
        &self,
        scope: Option<crate::client::NotificationScope<'_>>,
    ) -> bool {
        if !self.note_membership_mutation(scope) {
            return false;
        }
        self.try_invalidate_scoped(scope, InvalidateMode::Fast)
            .await
            .is_ok()
    }

    /// Like [`Self::invalidate`], but confirms the persisted blob is
    /// actually gone afterwards. A delete that reports Ok while the
    /// blob survives, which the trait default permits, quarantines the
    /// blob for unconditional reload instead of forgetting it, and that
    /// quarantine qualifies as confirmed cleanup.
    #[inline(never)]
    pub(crate) async fn invalidate_verified(&self) -> bool {
        if !self.note_membership_mutation(None) {
            return false;
        }
        self.try_invalidate_scoped(None, InvalidateMode::AbsenceOrQuarantine)
            .await
            .is_ok()
    }

    #[inline(never)]
    async fn try_invalidate_scoped(
        &self,
        scope: Option<crate::client::NotificationScope<'_>>,
        mode: InvalidateMode,
    ) -> Result<(), GroupMetadataStoreError> {
        if scope.is_some_and(|scope| !scope.is_current(self.client)) {
            return Err(GroupMetadataStoreError::StaleScope);
        }
        match self.client.get_group_cache().try_invalidate(self.jid).await {
            Ok(()) => {
                // Checked eviction succeeded: no warm entry remains to
                // suppress, whatever the blob delete does next.
                recovery_state::warm_rejected_forget(self.client, self.jid);
            }
            Err(error) => {
                // The warm entry is still readable, so deleting the blob
                // and forgetting the mark would leave it servable with
                // nothing durable behind it. Mark instead and stop: the
                // blob stays until a later confirmed delete or publish,
                // and every read path suppresses the marked warm entry.
                self.warn_cache_evict_failed(&error);
                self.reject_marks();
                return Err(GroupMetadataStoreError::Store(
                    wacore::store::error::StoreError::Io(std::io::Error::other(
                        "group cache eviction failed",
                    )),
                ));
            }
        }
        match self
            .client
            .persistence_manager
            .backend_ref()
            .delete_group_metadata(&self.jid.to_string())
            .await
        {
            Ok(()) => {
                // A blob quarantined by an earlier failed delete verifies
                // on the ordinary path too: an unverified no-op delete
                // must not clear the mark while the blob survives.
                // Unmarked blobs keep the read-free Fast path.
                if mode == InvalidateMode::Fast
                    && !recovery_state::blob_contains(self.client, self.jid)
                {
                    recovery_state::blob_forget(self.client, self.jid);
                    Ok(())
                } else {
                    self.verify_blob_deleted(mode).await
                }
            }
            Err(error) => {
                self.warn_blob_delete_failed("invalidate persisted", &error);
                recovery_state::blob_remember(self.client, self.jid);
                if mode == InvalidateMode::AbsenceOrQuarantine {
                    Ok(())
                } else {
                    Err(error.into())
                }
            }
        }
    }

    /// Confirm a reported delete with one bounded readback. The caller
    /// holds the group lane, so expiry quarantines exactly like a read
    /// failure instead of stalling the lane. Only `Absence` reports a
    /// surviving or unverifiable blob as an error; the other modes
    /// count the quarantine as confirmed cleanup.
    #[inline(never)]
    async fn verify_blob_deleted(
        &self,
        mode: InvalidateMode,
    ) -> Result<(), GroupMetadataStoreError> {
        let readback = self.client.groups().read_group_blob_bounded(self.jid).await;
        match readback {
            Ok(Ok(None)) => {
                recovery_state::blob_forget(self.client, self.jid);
                Ok(())
            }
            Ok(Ok(Some(_))) => {
                log::warn!(
                    "Persisted group metadata survived deletion for {}",
                    self.jid.observe()
                );
                recovery_state::blob_remember(self.client, self.jid);
                if mode == InvalidateMode::Absence {
                    Err(GroupMetadataStoreError::Store(
                        wacore::store::error::StoreError::Io(std::io::Error::other(
                            "group metadata survived deletion",
                        )),
                    ))
                } else {
                    Ok(())
                }
            }
            Ok(Err(error)) => {
                self.warn_blob_delete_failed("confirm deletion of", &error);
                recovery_state::blob_remember(self.client, self.jid);
                if mode == InvalidateMode::Absence {
                    Err(error.into())
                } else {
                    Ok(())
                }
            }
            Err(_) => {
                log::warn!(
                    "Timed out verifying group metadata deletion for {}; quarantining the blob",
                    self.jid.observe()
                );
                recovery_state::blob_remember(self.client, self.jid);
                if mode == InvalidateMode::Absence {
                    Err(GroupMetadataStoreError::Store(
                        wacore::store::error::StoreError::Io(std::io::Error::other(
                            "timed out verifying group metadata deletion",
                        )),
                    ))
                } else {
                    Ok(())
                }
            }
        }
    }

    /// Drop only the warm entry, leaving the persisted blob in place.
    ///
    /// The caller holds the lane, so a cold reader queues behind this guard
    /// and rechecks the cache after it. A warm reader must not keep serving
    /// the snapshot this publish is about to replace while the put is in
    /// flight, and a cache-preferred read does not take the lane.
    pub(crate) async fn evict_current(&self) {
        self.client.get_group_cache().invalidate(self.jid).await;
    }

    fn warn_blob_delete_failed(&self, context: &str, error: &wacore::store::error::StoreError) {
        log::warn!(
            "Failed to {context} group metadata for {}: {}",
            self.jid.observe(),
            store_failure_reason(error)
        );
    }

    fn warn_cache_evict_failed(&self, error: &wacore::store::cache::CacheError) {
        log::warn!(
            "Failed to evict group metadata cache for {}: {}",
            self.jid.observe(),
            cache_failure_reason(error)
        );
    }

    /// Evict, then publish with no further scope admission check. Callers
    /// recheck scope immediately before calling, while holding the lane, so
    /// an admitted write finishes eviction, durable publish, and cache
    /// installation even if the scope retires while they are in flight.
    pub(crate) async fn evict_and_publish(
        &self,
        info: Arc<GroupRoutingInfo>,
    ) -> Result<(), GroupMetadataStoreError> {
        self.evict_current().await;
        self.publish_scoped(info, None).await
    }
}

/// Groups whose persisted snapshot an invalidation failed to delete.
///
/// The invalidation exists to make the next routing query a full one, and it
/// does that by deleting the blob whose participant phash the query would
/// otherwise send. When the delete fails, the blob survives and the next cold
/// lookup sends its phash again; on an unchanged participant set the server
/// answers not-modified and the snapshot the caller meant to drop (an old
/// addressing mode after a 421, say) comes back. Remembering the failure keeps
/// that blob out of the query until a publish overwrites it or a later delete
/// succeeds.
///
/// Process-wide rather than per client: a client field would grow every
/// connected client's retained heap, and this set is empty unless storage
/// fails. Another client in the same process sharing the group only pays one
/// unconditional query.
///
/// Warm rejection is the exception: it is keyed by the storage behind the
/// group cache inside the module, because an eviction or replacement only
/// ever affects the storage it ran on — one client's in-process cache, or
/// the custom store several wrappers share.
mod recovery_state {
    use super::BlobId;
    use crate::client::Client;
    use std::sync::{Arc, Mutex, PoisonError, Weak};
    use wacore_binary::Jid;

    pub(super) const BLOB_SURVIVED: u8 = 1;
    pub(super) const ROTATION_OWED: u8 = 2;
    const WRITE_FAILED: u8 = 4;
    // A full reply exactly matched the saved roster behind a Persisted
    // rejection. Narrower than clearing WRITE_FAILED: it only lets the
    // linked-device retry read that saved roster, and any later
    // unconfirmed change revokes it.
    const CONFIRMED_SAVED: u8 = 8;

    // Keep the old record readable for notification redelivery. A later
    // partial edit cannot prove that the failed removal was applied.
    pub(super) struct UnconfirmedChange<'a>(pub(super) Option<(&'a Client, &'a Jid)>);

    impl Drop for UnconfirmedChange<'_> {
        fn drop(&mut self) {
            if let Some((client, jid)) = self.0 {
                recovery_op(client, jid, RecoveryOp::Set(WRITE_FAILED));
                recovery_op(client, jid, RecoveryOp::Clear(CONFIRMED_SAVED));
            }
        }
    }

    pub(super) fn needs_confirmation(client: &Client, jid: &Jid) -> bool {
        recovery_op(client, jid, RecoveryOp::Has(WRITE_FAILED))
    }
    type BackendWeak = Weak<dyn wacore::store::traits::Backend>;
    pub(super) type WirePhones = std::collections::HashMap<wacore_binary::CompactString, Jid>;
    #[derive(Default, Debug)]
    pub(super) struct PendingAliases {
        pub(super) phones: std::collections::HashSet<wacore_binary::CompactString>,
        pub(super) lids: std::collections::HashSet<wacore_binary::CompactString>,
    }

    impl PendingAliases {
        pub(super) fn is_empty(&self) -> bool {
            self.phones.is_empty() && self.lids.is_empty()
        }

        #[inline(never)]
        pub(super) fn blocks(&self, lid: &str, phone: &str) -> bool {
            self.lids.contains(lid) || self.phones.contains(phone)
        }
    }

    type Entries = Vec<(BackendWeak, Jid, u8, PendingAliases)>;

    /// Warm rejection is scoped to the storage behind a group cache, not
    /// to the backend and not merely to the wrapper instance: clients
    /// sharing a backend have separate in-process caches, so one client's
    /// checked eviction must not drop another's suppression — but wrappers
    /// over one shared custom store serve the very same bytes, so they
    /// must share suppression too.
    /// Kept distinct from `BLOB_SURVIVED` for the same reason: a failed
    /// patch write marks the blob, but there the warm entry is the newer
    /// patched roster and must stay servable.
    type GroupCache = crate::cache_store::TypedCache<Jid, Arc<super::GroupRoutingInfo>>;

    // A backend without group persistence cannot tell a private cache that a
    // peer changed membership. Keep that veto even after the peer disconnects.
    struct Reader {
        backend: BackendWeak,
        cache: WarmKey,
        groups: Vec<(Jid, Option<Arc<PeerProof>>)>,
        allowlist: bool,
    }

    #[inline(never)]
    fn readers(client: &Client) -> std::sync::MutexGuard<'static, Vec<Reader>> {
        static READERS: [Mutex<Vec<Reader>>; 64] = [const { Mutex::new(Vec::new()) }; 64];
        let addr = std::ptr::from_ref(client.persistence_manager.backend_ref()).addr();
        let mut readers = READERS[(addr >> 5) % READERS.len()]
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        readers.retain(|r| r.cache.alive() && r.backend.strong_count() > 0);
        readers
    }

    impl Client {
        pub(crate) fn register_custom_group_cache(&self) {
            if let Some(store) = &self.cache_config.group_cache_store {
                self.register_group_reader(WarmKey::Custom(Arc::downgrade(store), "group"));
            }
        }

        pub(crate) fn register_local_group_cache(&self, cache: &Arc<GroupCache>) {
            self.register_group_reader(WarmKey::Local(Arc::downgrade(cache)));
        }

        fn register_group_reader(&self, cache: WarmKey) {
            let mut readers = readers(self);
            if readers
                .iter()
                .any(|r| r.belongs_to(self) && r.cache.matches(&cache))
            {
                return;
            }
            readers.push(Reader {
                backend: backend(self),
                cache,
                groups: Vec::new(),
                allowlist: false,
            });
        }
    }

    impl Reader {
        fn belongs_to(&self, client: &Client) -> bool {
            std::ptr::addr_eq(
                self.backend.as_ptr(),
                client.persistence_manager.backend_ref(),
            )
        }
    }

    pub(super) enum PeerProof {
        Patch(BlobId),
        Full {
            members: BlobId,
            roster: Weak<super::GroupRoutingInfo>,
            routing: BlobId,
            announcement: Option<bool>,
            restricted_chat: bool,
        },
    }

    pub(super) enum Event<'a> {
        Change,
        Verified(Option<&'a Arc<PeerProof>>),
        Check(Option<&'a super::GroupRoutingInfo>),
        Recipient {
            warm: &'a super::GroupRoutingInfo,
            alias: Option<&'a crate::retry::RetryAlias>,
            stored: Option<(&'a super::GroupRoutingInfo, &'a [u8])>,
        },
        Routing(
            Option<&'a super::GroupRoutingInfo>,
            Option<&'a super::GroupRoutingInfo>,
        ),
    }

    fn members(info: &super::GroupRoutingInfo) -> Option<BlobId> {
        Some(BlobId::new(
            &serde_json::to_vec(&info.participants).ok()?,
            info.addressing_mode,
        ))
    }

    fn routing(info: &super::GroupRoutingInfo) -> Option<BlobId> {
        let mut bytes = serde_json::to_vec(&info.participants).ok()?;
        if info.addressing_mode == super::AddressingMode::Lid {
            for member in &info.participants {
                serde_json::to_writer(&mut bytes, &info.phone_jid_for_lid_user(&member.user))
                    .ok()?;
            }
        }
        Some(BlobId::new(&bytes, info.addressing_mode))
    }

    pub(super) fn has_peer(client: &Client) -> bool {
        let cache = WarmKey::new(client.get_group_cache());
        readers(client)
            .iter()
            .any(|r| r.belongs_to(client) && !r.cache.matches(&cache))
    }

    pub(super) fn confirm_roster(client: &Client, jid: &Jid, info: &Arc<super::GroupRoutingInfo>) {
        // Only clients sharing a backend across distinct caches need a digest.
        // Compute it outside the registry lock, including on the retry read.
        let proof = if has_peer(client) {
            members(info).and_then(|members| {
                Some(PeerProof::Full {
                    roster: Arc::downgrade(info),
                    members,
                    routing: if info.addressing_mode == super::AddressingMode::Lid {
                        routing(info)?
                    } else {
                        members
                    },
                    announcement: info.is_community_announce,
                    restricted_chat: info.is_restricted_chat(),
                })
            })
        } else {
            None
        };
        let proof = proof.map(Arc::new);
        observe_caches(client, jid, Event::Verified(proof.as_ref()));
        recovery_op(
            client,
            jid,
            RecoveryOp::Clear(WRITE_FAILED | CONFIRMED_SAVED),
        );
    }

    pub(super) fn confirm_saved_roster(client: &Client, jid: &Jid) {
        recovery_op(client, jid, RecoveryOp::Set(CONFIRMED_SAVED));
    }

    pub(super) fn saved_roster_confirmed(client: &Client, jid: &Jid) -> bool {
        recovery_op(client, jid, RecoveryOp::Has(CONFIRMED_SAVED))
    }

    impl PeerProof {
        pub(super) fn matches_base(
            &self,
            info: &super::GroupRoutingInfo,
            id: Option<BlobId>,
        ) -> bool {
            match self {
                // A cache-only writer may edit its own exact publication again.
                // Recipient authorization still requires the durable bytes.
                Self::Patch(expected) => id.or_else(|| BlobId::of(info)) == Some(*expected),
                Self::Full {
                    routing: digest,
                    announcement,
                    restricted_chat,
                    ..
                } => {
                    info.is_community_announce == *announcement
                        && info.is_restricted_chat() == *restricted_chat
                        && routing(info) == Some(*digest)
                }
            }
        }
    }

    pub(super) fn patch_base(client: &Client, jid: &Jid) -> Option<Arc<PeerProof>> {
        let cache = WarmKey::new(client.get_group_cache());
        let registered = readers(client);
        let reader = registered
            .iter()
            .find(|r| r.belongs_to(client) && r.cache.matches(&cache))?;
        let (_, proof) = reader
            .groups
            .iter()
            .find(|(group, _)| super::same_exact_jid(group, jid))?;
        proof.clone()
    }

    // A successful put can be a no-op. The reader must see exactly the bytes
    // written by the patch before it may use them to corroborate membership.
    pub(super) fn record_patch(
        client: &Client,
        jid: &Jid,
        mode: super::AddressingMode,
        blob: &[u8],
    ) {
        if has_peer(client) || patch_base(client, jid).is_some() {
            observe_caches(
                client,
                jid,
                Event::Verified(Some(&Arc::new(PeerProof::Patch(BlobId::new(blob, mode))))),
            );
        }
    }

    #[inline(never)]
    pub(super) fn observe_caches(client: &Client, jid: &Jid, event: Event<'_>) -> bool {
        let cache = WarmKey::new(client.get_group_cache());
        let mut registered = readers(client);
        for reader in registered.iter_mut() {
            if !reader.belongs_to(client) {
                continue;
            }
            let same_cache = reader.cache.matches(&cache);
            match event {
                Event::Change if same_cache => continue,
                Event::Check(_) | Event::Recipient { .. } | Event::Routing(..) if !same_cache => {
                    continue;
                }
                _ => {}
            }
            let index = reader
                .groups
                .iter()
                .position(|(g, _)| super::same_exact_jid(g, jid));
            if same_cache
                && let Event::Verified(Some(proof)) = event
                && matches!(proof.as_ref(), PeerProof::Patch(_))
            {
                // A local replay supersedes the peer's bytes, but cannot
                // clear a failed removal or create evidence on a cache miss.
                let Some(i) = index else { continue };
                if reader.groups[i].1.is_some() {
                    reader.groups[i].1 = Some(Arc::clone(proof));
                }
                continue;
            }
            let checking = matches!(
                event,
                Event::Check(_) | Event::Recipient { .. } | Event::Routing(..)
            );
            if checking && let Some(expected) = index.and_then(|i| reader.groups[i].1.clone()) {
                drop(registered);
                return match (event, expected.as_ref()) {
                    (Event::Check(Some(info)), proof) => proof.matches_base(info, None),
                    (
                        Event::Recipient {
                            warm,
                            alias,
                            stored: Some((info, bytes)),
                        },
                        PeerProof::Patch(id),
                    ) => {
                        BlobId::new(bytes, info.addressing_mode) == *id
                            && alias.is_none_or(|pair| {
                                pair.confirmed_by(info) && pair.confirmed_by(warm)
                            })
                    }
                    (
                        Event::Recipient {
                            warm,
                            alias,
                            stored,
                        },
                        PeerProof::Full {
                            members: confirmed,
                            roster,
                            routing: digest,
                            ..
                        },
                    ) => {
                        let current = stored.map_or(warm, |(info, _)| info);
                        members(current) == Some(*confirmed)
                            && alias.is_none_or(|pair| match roster.upgrade() {
                                Some(peer) => pair.confirmed_by(&peer),
                                None => {
                                    pair.confirmed_by(current) && routing(current) == Some(*digest)
                                }
                            })
                    }
                    (
                        Event::Routing(Some(prior), reply),
                        PeerProof::Full {
                            routing: digest,
                            announcement,
                            restricted_chat,
                            ..
                        },
                    ) => {
                        let next = reply.unwrap_or(prior);
                        next.is_community_announce
                            .is_none_or(|flag| Some(flag) == *announcement)
                            && next.is_restricted_chat() == *restricted_chat
                            && routing(prior) == Some(*digest)
                            && reply.is_none_or(|info| routing(info) == Some(*digest))
                    }
                    _ => false,
                };
            }
            if checking {
                return reader.allowlist == index.is_some();
            }
            let proof = match event {
                Event::Verified(proof) if !same_cache => proof.cloned(),
                _ => None,
            };
            if proof.is_none() && same_cache != reader.allowlist {
                let Some(i) = index else { continue };
                reader.groups.swap_remove(i);
            } else if let Some(i) = index {
                reader.groups[i].1 = proof;
            } else {
                // Dropping an old veto would revive stale membership. On
                // overflow require proof instead and evict only positive entries.
                if reader.groups.len() == super::MAX_GROUP_SERVER_REFRESH_PROOFS {
                    if !reader.allowlist {
                        reader.groups.clear();
                        reader.allowlist = true;
                        continue;
                    }
                    // An unsolicited peer proof must not displace a local confirmation.
                    if proof.is_some() {
                        continue;
                    }
                    let victim = reader
                        .groups
                        .iter()
                        .position(|(_, proof)| proof.is_some())
                        .unwrap_or(0);
                    reader.groups.swap_remove(victim);
                }
                reader.groups.push((jid.clone(), proof));
            }
        }
        false
    }

    #[derive(Clone)]
    enum WarmKey {
        /// Wrappers over this store+namespace share entries (and therefore
        /// share warm rejection). The weak keeps the identity honest:
        /// allocation identity decides matches and dead stores prune.
        Custom(Weak<dyn crate::cache_store::CacheStore>, &'static str),
        /// In-process caches are never shared, so the wrapper instance
        /// itself is the storage identity.
        Local(Weak<GroupCache>),
    }

    impl WarmKey {
        #[inline(never)]
        fn new(cache: &Arc<GroupCache>) -> Self {
            match cache.custom_store_identity() {
                Some((store, namespace)) => Self::Custom(store, namespace),
                None => Self::Local(Arc::downgrade(cache)),
            }
        }

        #[inline(never)]
        fn matches(&self, other: &WarmKey) -> bool {
            match (self, other) {
                (WarmKey::Custom(store_a, ns_a), WarmKey::Custom(store_b, ns_b)) => {
                    ns_a == ns_b && store_a.ptr_eq(store_b)
                }
                (WarmKey::Local(cache_a), WarmKey::Local(cache_b)) => cache_a.ptr_eq(cache_b),
                _ => false,
            }
        }

        fn alive(&self) -> bool {
            match self {
                WarmKey::Custom(store, _) => store.strong_count() > 0,
                WarmKey::Local(cache) => cache.strong_count() > 0,
            }
        }
    }

    #[derive(Clone, Copy)]
    pub(super) enum Rejection {
        Blocked,
        Persisted(BlobId),
    }

    // A shared cache can be newer than the reader's private disk. Only a
    // verified full reply replacing those exact bytes proves the ordering.
    struct Replacement {
        store: Weak<dyn crate::cache_store::CacheStore>,
        group: Jid,
        writer: BackendWeak,
        previous: BlobId,
        current: BlobId,
        wire_phones: Box<[bool]>,
        valid: bool,
    }

    static REPLACEMENTS: Mutex<Vec<Replacement>> = Mutex::new(Vec::new());

    #[inline(never)]
    fn replacement<'a>(
        entries: &'a mut [Replacement],
        client: &Client,
        jid: &Jid,
    ) -> Option<&'a mut Replacement> {
        let store = client.cache_config.group_cache_store.as_ref()?;
        entries.iter_mut().find(|entry| {
            entry.valid
                && std::ptr::addr_eq(entry.store.as_ptr(), Arc::as_ptr(store))
                && super::same_exact_jid(&entry.group, jid)
        })
    }

    pub(super) fn forget_replacement(client: &Client, jid: &Jid) {
        let mut entries = REPLACEMENTS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = replacement(&mut entries, client, jid) {
            entry.valid = false;
        }
    }

    pub(super) struct Predecessor {
        current: BlobId,
        earlier: Option<(BlobId, Arc<super::GroupRoutingInfo>)>,
    }

    impl Predecessor {
        pub(super) fn for_reply(self, next: &super::GroupRoutingInfo) -> BlobId {
            match self.earlier {
                Some((previous, cached)) if cached.same_roster(next) => previous,
                _ => self.current,
            }
        }
    }

    pub(super) fn predecessor(
        client: &Client,
        jid: &Jid,
        cached: Arc<super::GroupRoutingInfo>,
    ) -> Option<Predecessor> {
        client.cache_config.group_cache_store.as_ref()?;
        let current = BlobId::of(&cached)?;
        // The same writer reconfirming an unchanged roster replaces the
        // publication token without changing which private copy it superseded.
        let mut entries = REPLACEMENTS.lock().unwrap_or_else(PoisonError::into_inner);
        let earlier = replacement(&mut entries, client, jid)
            .filter(|entry| {
                entry.current == current
                    && std::ptr::addr_eq(
                        entry.writer.as_ptr(),
                        client.persistence_manager.backend_ref(),
                    )
            })
            .map(|entry| (entry.previous, cached));
        Some(Predecessor { current, earlier })
    }

    pub(super) fn record_replacement(
        client: &Client,
        jid: &Jid,
        previous: BlobId,
        current: BlobId,
        wire_phones: Box<[bool]>,
    ) {
        let Some(store) = &client.cache_config.group_cache_store else {
            return;
        };
        let mut entries = REPLACEMENTS.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|entry| entry.valid && entry.store.strong_count() > 0);
        if entries.len() == super::MAX_GROUP_SERVER_REFRESH_PROOFS {
            entries.remove(0);
        }
        entries.push(Replacement {
            store: Arc::downgrade(store),
            group: jid.clone(),
            writer: backend(client),
            previous,
            current,
            wire_phones,
            valid: true,
        });
    }

    pub(super) fn replaced_by_peer(
        client: &Client,
        jid: &Jid,
        previous: BlobId,
        current: BlobId,
        changed_phone: Option<usize>,
    ) -> bool {
        let mut entries = REPLACEMENTS.lock().unwrap_or_else(PoisonError::into_inner);
        replacement(&mut entries, client, jid).is_some_and(|entry| {
            entry.previous == previous
                && entry.current == current
                && changed_phone.is_none_or(|i| entry.wire_phones.get(i) == Some(&true))
                && !std::ptr::addr_eq(
                    entry.writer.as_ptr(),
                    client.persistence_manager.backend_ref(),
                )
        })
    }

    type WarmEntries = Vec<(WarmKey, Jid, BackendWeak, Rejection)>;

    static WARM_STATE: Mutex<Option<WarmEntries>> = Mutex::new(None);

    fn warm_with<R>(f: impl FnOnce(&mut Option<WarmEntries>) -> R) -> R {
        let mut guard = WARM_STATE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entries) = guard.as_mut() {
            entries.retain(|(key, _, _, _)| key.alive());
            if entries.is_empty() {
                *guard = None;
            }
        }
        f(&mut guard)
    }

    /// `None` until the first failure, so it holds no allocation otherwise.
    /// Keyed by weak backend identity plus group in a short linear list,
    /// since `Weak<dyn Backend>` has no usable hash or equality bound:
    /// clients sharing one backend share state, clients with different
    /// backends stay isolated, allocation identity (not address reuse)
    /// decides matches, and entries for dropped backends are pruned on the
    /// next operation instead of leaking or transferring.
    static STATE: Mutex<Option<Entries>> = Mutex::new(None);

    #[inline(never)]
    fn backend(client: &Client) -> BackendWeak {
        Arc::downgrade(&client.persistence_manager.backend())
    }

    #[inline(never)]
    fn lock_state() -> std::sync::MutexGuard<'static, Option<Entries>> {
        let mut guard = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entries) = guard.as_mut() {
            // Strong counts only: no temporary strong reference is created
            // or dropped while the lock is held.
            entries.retain(|(backend, ..)| backend.strong_count() > 0);
            if entries.is_empty() {
                *guard = None;
            }
        }
        guard
    }

    fn with<R>(f: impl FnOnce(&mut Option<Entries>) -> R) -> R {
        f(&mut lock_state())
    }

    #[derive(Clone, Copy)]
    enum RecoveryOp<'a> {
        Set(u8),
        Clear(u8),
        Has(u8),
        Confirm(&'a WirePhones),
        Pending(Option<&'a crate::retry::RetryAlias>),
    }

    #[inline(never)]
    fn entry(entries: &Entries, client: &Client, jid: &Jid) -> Option<usize> {
        entries.iter().position(|(writer, group, ..)| {
            std::ptr::addr_eq(writer.as_ptr(), client.persistence_manager.backend_ref())
                && super::same_exact_jid(group, jid)
        })
    }

    fn recovery_op(client: &Client, jid: &Jid, op: RecoveryOp<'_>) -> bool {
        with(|state| {
            let Some(i) = state
                .as_ref()
                .and_then(|entries| entry(entries, client, jid))
            else {
                if let RecoveryOp::Set(flag) = op {
                    state.get_or_insert_default().push((
                        backend(client),
                        jid.clone(),
                        flag,
                        PendingAliases::default(),
                    ));
                }
                return false;
            };
            let entries = state.get_or_insert_default();
            let (_, _, flags, pending) = &mut entries[i];
            match op {
                RecoveryOp::Has(flag) => return *flags & flag != 0,
                RecoveryOp::Set(flag) => *flags |= flag,
                RecoveryOp::Clear(flag) => *flags &= !flag,
                RecoveryOp::Pending(pair) => {
                    return pair.map_or(!pending.is_empty(), |pair| {
                        pending.blocks(&pair.lid, &pair.pn)
                    });
                }
                RecoveryOp::Confirm(wire) => {
                    for (lid, pn) in wire {
                        pending.phones.remove(&pn.user);
                        pending.lids.remove(lid);
                    }
                }
            }
            if *flags == 0 && pending.is_empty() {
                entries.swap_remove(i);
                if entries.is_empty() {
                    *state = None;
                }
            }
            true
        })
    }

    pub(super) fn blob_remember(client: &Client, jid: &Jid) {
        recovery_op(client, jid, RecoveryOp::Set(BLOB_SURVIVED));
    }

    /// Clears only the blob mark. A durable write proves the persisted
    /// state was replaced, but not that the warm entry was, so the warm
    /// mark survives until a checked cache replacement or eviction
    /// confirms it (`warm_rejected_forget`).
    pub(super) fn blob_forget(client: &Client, jid: &Jid) {
        recovery_op(client, jid, RecoveryOp::Clear(BLOB_SURVIVED));
    }

    pub(super) fn blob_contains(client: &Client, jid: &Jid) -> bool {
        recovery_op(client, jid, RecoveryOp::Has(BLOB_SURVIVED))
    }

    pub(super) fn retry_blocked(client: &Client, jid: &Jid) -> bool {
        recovery_op(client, jid, RecoveryOp::Has(BLOB_SURVIVED | WRITE_FAILED))
    }

    pub(super) fn defer_aliases(client: &Client, jid: &Jid, pending: PendingAliases) {
        if pending.is_empty() {
            return;
        }
        with(|state| {
            let entries = state.get_or_insert_default();
            if let Some(i) = entry(entries, client, jid) {
                entries[i].3.phones.extend(pending.phones);
                entries[i].3.lids.extend(pending.lids);
            } else {
                entries.push((backend(client), jid.clone(), 0, pending));
            }
        });
    }

    pub(super) fn confirm_aliases(client: &Client, jid: &Jid, wire: &WirePhones) {
        recovery_op(client, jid, RecoveryOp::Confirm(wire));
    }

    pub(super) fn aliases_pending(
        client: &Client,
        jid: &Jid,
        pair: Option<&crate::retry::RetryAlias>,
    ) -> bool {
        recovery_op(client, jid, RecoveryOp::Pending(pair))
    }

    pub(super) fn filter_pending(
        client: &Client,
        jid: &Jid,
        pairs: &mut Vec<(wacore_binary::CompactString, Jid)>,
    ) {
        with(|state| {
            if let Some(entries) = state
                && let Some(i) = entry(entries, client, jid)
            {
                pairs.retain(|(lid, pn)| !entries[i].3.blocks(lid, &pn.user));
            }
        });
    }

    enum WarmOp {
        Remember(Rejection),
        Forget,
        Read,
    }

    fn warm_op(client: &Client, jid: &Jid, op: WarmOp) -> Option<Rejection> {
        let cache = client.get_group_cache();
        warm_with(|state| {
            if state.is_none() && !matches!(op, WarmOp::Remember(_)) {
                return None;
            }
            let key = WarmKey::new(cache);
            let index = state.as_ref().and_then(|entries| {
                entries.iter().position(|(cache, group, _, _)| {
                    cache.matches(&key) && super::same_exact_jid(group, jid)
                })
            });
            match op {
                WarmOp::Remember(rejection) => {
                    let entries = state.get_or_insert_default();
                    let writer = backend(client);
                    if let Some(i) = index {
                        entries[i].2 = writer;
                        entries[i].3 = rejection;
                    } else {
                        entries.push((key, jid.clone(), writer, rejection));
                    }
                }
                WarmOp::Forget => {
                    let entries = state.as_mut()?;
                    entries.swap_remove(index?);
                    if entries.is_empty() {
                        *state = None;
                    }
                }
                WarmOp::Read => {
                    let (_, _, writer, rejection) = &state.as_ref()?[index?];
                    return Some(
                        if std::ptr::addr_eq(
                            writer.as_ptr(),
                            client.persistence_manager.backend_ref(),
                        ) {
                            *rejection
                        } else {
                            Rejection::Blocked
                        },
                    );
                }
            }
            None
        })
    }

    pub(super) fn reject_cache(client: &Client, jid: &Jid, persisted: Option<BlobId>) {
        let rejection = persisted.map_or(Rejection::Blocked, Rejection::Persisted);
        warm_op(client, jid, WarmOp::Remember(rejection));
    }

    #[inline(never)]
    pub(super) fn warm_rejected_remember(client: &Client, jid: &Jid) {
        reject_cache(client, jid, None);
    }

    #[inline(never)]
    pub(super) fn warm_rejected_forget(client: &Client, jid: &Jid) {
        warm_op(client, jid, WarmOp::Forget);
    }

    pub(super) fn rejection(client: &Client, jid: &Jid) -> Option<Rejection> {
        warm_op(client, jid, WarmOp::Read)
    }

    #[inline(never)]
    pub(super) fn warm_rejected_contains(client: &Client, jid: &Jid) -> bool {
        rejection(client, jid).is_some()
    }

    pub(super) fn rotation_remember(client: &Client, jid: &Jid) {
        recovery_op(client, jid, RecoveryOp::Set(ROTATION_OWED));
    }

    pub(super) fn rotation_forget(client: &Client, jid: &Jid) {
        recovery_op(client, jid, RecoveryOp::Clear(ROTATION_OWED));
    }

    pub(super) fn rotation_contains(client: &Client, jid: &Jid) -> bool {
        recovery_op(client, jid, RecoveryOp::Has(ROTATION_OWED))
    }
}

#[derive(Clone, Copy)]
enum ParticipantRemovalScope {
    Group,
    LinkedGroups,
}

#[derive(Clone, Copy)]
enum PhoneSource<'a> {
    Routing(&'a GroupRoutingInfo, Option<&'a Jid>),
    Metadata(&'a GroupMetadata),
    History(&'a GroupMetadata),
}

impl<'a> Groups<'a> {
    pub(crate) fn new(client: &'a Client) -> Self {
        Self { client }
    }

    /// Cached, send-oriented routing view of a group.
    ///
    /// Returns the slim [`GroupRoutingInfo`] the encryption path needs:
    /// participant JIDs, the group's addressing mode, the LID/PN mapping, and
    /// whether it is a community announcement group. A cached entry is
    /// returned as-is, so a repeated call is free. Only a cache miss goes to
    /// the network, and it sends the persisted participant phash, so an
    /// unchanged group costs a `not-modified` answer instead of a full
    /// metadata download.
    ///
    /// This may be cache-preferred; the cost does not read at the callsite.
    /// This is the right call for routing and encrypting a message. For the
    /// user-facing fields (subject, description, admin roles, group settings),
    /// use [`Groups::fetch_metadata`].
    pub async fn routing_info(&self, jid: &Jid) -> Result<Arc<GroupRoutingInfo>, GroupError> {
        self.routing_info_with_freshness(jid, crate::cache::Freshness::CachePreferred)
            .await
    }

    /// Bounded, checked read for routing and retirement decisions. The outer `None`
    /// means the entry is unknown (the read stalled or failed); the inner
    /// `None` means it is confirmed absent. Holding the lane on a stalled
    /// custom cache would block membership updates, and an unknown entry
    /// must not be mistaken for a peer's fresh publication.
    async fn routing_snapshot_bounded(&self, jid: &Jid) -> Option<Option<Arc<GroupRoutingInfo>>> {
        // An existing rejection already suppresses the entry, and a
        // Persisted one carries the saved-roster fallback identity.
        // Reporting unknown here would let the caller replace it with a
        // plain Blocked mark.
        if recovery_state::warm_rejected_contains(self.client, jid) {
            return Some(None);
        }
        let read = self.client.get_group_cache().get_checked(jid);
        match wacore::runtime::timeout(&*self.client.runtime, crate::send::OWNED_MARKING_WAIT, read)
            .await
        {
            Ok(Ok(entry)) => {
                // A rejection recorded during the read suppresses the
                // entry just read; do not let the caller replace it.
                if entry.is_some() && recovery_state::warm_rejected_contains(self.client, jid) {
                    Some(None)
                } else {
                    Some(entry)
                }
            }
            Ok(Err(_)) | Err(_) => None,
        }
    }

    /// A disk-only roster may still await validation after a failed removal patch.
    #[inline(never)]
    pub(crate) async fn routing_snapshot(&self, jid: &Jid) -> Option<Arc<GroupRoutingInfo>> {
        if recovery_state::warm_rejected_contains(self.client, jid) {
            return None;
        }
        let info = self.client.get_group_cache().get(jid).await?;
        (!recovery_state::warm_rejected_contains(self.client, jid)).then_some(info)
    }

    #[inline(never)]
    async fn read_group_blob_bounded(
        &self,
        jid: &Jid,
    ) -> Result<Result<Option<Vec<u8>>, wacore::store::error::StoreError>, wacore::runtime::Elapsed>
    {
        let backend = self.client.persistence_manager.backend_ref();
        wacore::runtime::timeout(
            &*self.client.runtime,
            crate::send::OWNED_MARKING_WAIT,
            backend.get_group_metadata(&jid.to_string()),
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn retry_membership_agrees(
        &self,
        jid: &Jid,
        warm: &GroupRoutingInfo,
        member: &Jid,
    ) -> bool {
        self.retry_recipient_agrees(jid, warm, member, None).await
    }

    // The warm roster is mandatory. A durable peer patch can corroborate
    // this recipient even if other participants differ between the copies.
    pub(crate) async fn retry_recipient_agrees(
        &self,
        jid: &Jid,
        warm: &GroupRoutingInfo,
        member: &Jid,
        alias: Option<&crate::retry::RetryAlias>,
    ) -> bool {
        let blocked = || {
            recovery_state::retry_blocked(self.client, jid)
                || alias.is_some_and(|pair| self.retry_alias_pending(jid, pair))
        };
        if blocked() {
            return false;
        }
        let Ok(Ok(bytes)) = self.read_group_blob_bounded(jid).await else {
            return false;
        };
        // A refresh may quarantine a phone pair without changing membership
        // while the read is pending. Reject it before session repair starts.
        if blocked() {
            return false;
        }
        let peer_agrees = |stored| {
            recovery_state::observe_caches(
                self.client,
                jid,
                recovery_state::Event::Recipient {
                    warm,
                    alias,
                    stored,
                },
            )
        };
        let Some(bytes) = bytes else {
            return peer_agrees(None);
        };
        let Ok(stored) = serde_json::from_slice::<GroupRoutingInfo>(&bytes) else {
            return false;
        };
        if stored.addressing_mode != warm.addressing_mode {
            return false;
        }
        let alias_agrees = alias.is_none_or(|pair| pair.agrees_with(&stored));
        if stored
            .participants
            .iter()
            .any(|jid| same_participant_jid(jid, member))
            && alias_agrees
        {
            return peer_agrees(Some((&stored, &bytes)));
        }
        // An exact, verified replacement can supersede a phone assignment
        // as well as a pre-join roster. Only a conflict needs a wire binding.
        let changed_phone = if member.is_lid() && !alias_agrees {
            warm.participants
                .iter()
                .position(|p| same_participant_jid(p, member))
        } else {
            None
        };
        self.client.get_group_cache().is_custom()
            && alias.is_none_or(|pair| pair.confirmed_by(warm))
            && BlobId::of(warm).is_some_and(|current| {
                recovery_state::replaced_by_peer(
                    self.client,
                    jid,
                    BlobId::new(&bytes, stored.addressing_mode),
                    current,
                    changed_phone,
                )
            })
            && peer_agrees(None)
    }

    /// Membership hint for sender-key rotation only: the warm roster
    /// retry_roster withholds while confirmation is owed. It never
    /// authorizes a resend.
    pub(crate) async fn retry_membership_hint(&self, jid: &Jid) -> Option<Arc<GroupRoutingInfo>> {
        if !self.retry_needs_confirmation(jid) {
            return None;
        }
        self.routing_snapshot_bounded(jid).await.flatten()
    }

    // A private roster superseded by a peer cannot corroborate the LID.
    // This only affects rotation, never permission to resend.
    pub(crate) fn tracked_lid_in_hint(
        &self,
        jid: &Jid,
        hint: &GroupRoutingInfo,
        requester: &Jid,
        resolved: &Jid,
    ) -> bool {
        let pair = crate::retry::RetryAlias {
            pn: requester.user.clone(),
            lid: resolved.user.clone(),
        };
        requester.is_pn()
            && resolved.is_lid()
            && requester.device == resolved.device
            && hint
                .participants
                .iter()
                .any(|p| same_participant_jid(p, resolved))
            && pair.agrees_with(hint)
            && !self.retry_alias_pending(jid, &pair)
            && recovery_state::observe_caches(
                self.client,
                jid,
                recovery_state::Event::Check(Some(hint)),
            )
    }

    pub(crate) fn retry_needs_confirmation(&self, jid: &Jid) -> bool {
        recovery_state::needs_confirmation(self.client, jid)
    }

    pub(crate) async fn retry_roster(&self, jid: &Jid) -> Option<RetrySnapshot> {
        // A warm entry that survived a failed removal read is unconfirmed:
        // it must not supply retry addressing or membership. The caller
        // falls through to the verified refresh paths instead.
        if self.retry_needs_confirmation(jid) {
            return None;
        }
        let mut checkpoint = publication::Checkpoint::capture(self.client, jid);
        let info = self.routing_snapshot(jid).await?;
        checkpoint.finish_read();
        if self.retry_needs_confirmation(jid) {
            return None;
        }
        Some(RetrySnapshot { info, checkpoint })
    }

    pub(crate) fn retry_alias_pending(&self, jid: &Jid, pair: &crate::retry::RetryAlias) -> bool {
        recovery_state::aliases_pending(self.client, jid, Some(pair))
    }

    pub(crate) async fn retry_routing_for_own_device(
        &self,
        jid: &Jid,
    ) -> Result<Option<Arc<GroupRoutingInfo>>, RetryPrepareError> {
        wacore::runtime::timeout(
            &*self.client.runtime,
            crate::send::OWNED_MARKING_WAIT,
            async {
                self.client
                    .lock_group_metadata(jid)
                    .await
                    .retry_snapshot(true)
                    .await
            },
        )
        .await
        .map_err(|_| RetryPrepareError::GroupRoutingUnavailable)?
    }

    /// Only a caller explicitly requesting Refresh takes this path. A cache
    /// replacement during the query cannot stand in for the requested answer.
    pub(crate) async fn refresh_retry_routing(
        &self,
        jid: &Jid,
        required_pn: Option<&Jid>,
    ) -> Result<RetrySnapshot, GroupError> {
        self.refresh_retry_inner(jid, required_pn)
            .await?
            .1
            .ok_or_else(|| GroupError::InvalidRequest("retry roster publication failed".into()))
    }

    pub(crate) async fn refresh_retry_addressing(
        &self,
        jid: &Jid,
    ) -> Result<AddressingMode, GroupError> {
        self.refresh_retry_inner(jid, None)
            .await
            .map(|(mode, _)| mode)
    }

    // Check before conversion to a map can hide a duplicate LID. A missing
    // pair still leaves a usable roster, but conflicting pairs cannot be learnt.
    fn validate_retry_phones(
        group: &GroupMetadataResponse,
    ) -> Result<(), Box<recovery_state::PendingAliases>> {
        use std::collections::HashSet;
        if !group.participants.iter().any(|p| p.phone_number.is_some()) {
            return Ok(());
        }
        let mut users = HashSet::with_capacity(group.participants.len());
        let mut phones = HashSet::new();
        let mut pending = recovery_state::PendingAliases::default();
        for participant in &group.participants {
            if !users.insert(&participant.jid.user) {
                pending.lids.insert(participant.jid.user.clone());
            }
            if let Some(pn) = &participant.phone_number
                && (!participant.jid.is_lid() || !pn.is_pn() || !phones.insert(&pn.user))
            {
                pending.phones.insert(pn.user.clone());
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        // Include both ends of each conflict, including its first occurrence.
        // Unrelated pairs can still be resolved from independent local evidence.
        for participant in &group.participants {
            if let Some(pn) = &participant.phone_number
                && pending.blocks(&participant.jid.user, &pn.user)
            {
                pending.lids.insert(participant.jid.user.clone());
                pending.phones.insert(pn.user.clone());
            }
        }
        Err(Box::new(pending))
    }

    fn ambiguous_phones() -> GroupError {
        GroupError::InvalidRequest("ambiguous retry phone mapping".into())
    }

    // Inspect the independent live alias cache before yielding the lane for
    // enrichment. A busy writer or an unavailable direction cannot prove that
    // the old roster is safe to keep during a cancelled refresh.
    fn check_retry_aliases(
        &self,
        cached: Option<&GroupRoutingInfo>,
        pairs: &recovery_state::WirePhones,
    ) -> (bool, recovery_state::PendingAliases) {
        use futures::FutureExt as _;
        let mut pending = recovery_state::PendingAliases::default();
        if pairs.is_empty() {
            return (true, pending);
        }
        let aliases = &self.client.lid_pn_cache;
        let guard = aliases.try_lock_mutation();
        let mut compatible = true;
        for (lid, pn) in pairs {
            let old_pn = cached.and_then(|old| old.phone_jid_for_lid_user(lid));
            let old_lid = cached.and_then(|old| old.lid_user_for_phone_user(&pn.user));
            let live_pn = if guard.is_some() && aliases.is_unbounded_local() {
                aliases.get_phone_number_compact(lid).now_or_never()
            } else {
                None
            };
            // Replacing a phone invalidates both ends of the old assignment.
            // A later reply can omit this LID's phone and expose a historical row.
            for prior in old_pn
                .map(|previous| &previous.user)
                .into_iter()
                .chain(live_pn.as_ref().and_then(Option::as_ref))
            {
                if prior != pn.user {
                    pending.phones.insert(prior.clone());
                }
            }
            let agrees = guard.is_some()
                && aliases.is_unbounded_local()
                && old_pn.is_none_or(|prior| same_participant_jid(prior, pn))
                && old_lid.is_none_or(|prior| prior == lid)
                && aliases
                    .get_current_lid(&pn.user)
                    .now_or_never()
                    .is_some_and(|live| live.as_ref().is_none_or(|known| known == lid))
                && live_pn.is_some_and(|live| live.is_none_or(|known| known == pn.user));
            compatible &= agrees;
            if !agrees || old_pn.is_none() || old_lid.is_none() {
                pending.phones.insert(pn.user.clone());
                pending.lids.insert(lid.clone());
            }
        }
        (compatible, pending)
    }

    async fn refresh_retry_inner(
        &self,
        jid: &Jid,
        required_pn: Option<&Jid>,
    ) -> Result<(AddressingMode, Option<RetrySnapshot>), GroupError> {
        let client = self
            .client
            .self_weak
            .get()
            .and_then(std::sync::Weak::upgrade)
            .ok_or(IqError::NotConnected)?;
        let generation = client
            .connection_generation
            .load(std::sync::atomic::Ordering::Acquire);
        enum Start<'g> {
            Cold(GroupMetadataGuard<'g>),
            Warm(RetrySnapshot),
        }
        let guard = self.client.lock_group_metadata(jid).await;
        let start = if let Some(cached) = guard.current().await {
            let checkpoint = guard._guard.checkpoint();
            drop(guard);
            Start::Warm(RetrySnapshot {
                info: cached,
                checkpoint,
            })
        } else {
            Start::Cold(guard)
        };
        let GroupMetadataOutcome::Full(group) = client.execute(GroupQueryIq::new(jid)).await?
        else {
            return Err(GroupError::InvalidRequest(
                "missing group in retry response".into(),
            ));
        };
        if !same_exact_jid(&group.id, jid) {
            return Err(GroupError::InvalidRequest(
                "unexpected group in retry response".into(),
            ));
        }
        let validated = Self::validate_retry_phones(&group);
        let (mut metadata, cached) = match start {
            Start::Cold(guard) => (guard, None),
            Start::Warm(cached) => {
                let guard = self.client.lock_group_metadata(jid).await;
                if !guard.matches_retry_snapshot(&cached).await {
                    return Err(GroupError::InvalidRequest(
                        "group changed during retry".into(),
                    ));
                }
                (guard, Some(cached.info))
            }
        };
        let check_generation = || {
            (client
                .connection_generation
                .load(std::sync::atomic::Ordering::Acquire)
                == generation)
                .then_some(())
                .ok_or(IqError::NotConnected)
        };
        check_generation()?;
        if let Err(pending) = validated {
            recovery_state::defer_aliases(self.client, jid, *pending);
            metadata.begin_retry_publication();
            return Err(Self::ambiguous_phones());
        }
        let (mut info, wire_map) = Self::build_routing_info(*group);
        let mode = info.addressing_mode;
        let mapping_valid = required_pn.is_none_or(|pn| {
            wire_map
                .values()
                .any(|owner| same_participant_jid(owner, pn))
        });
        if !wire_map.is_empty() {
            info.set_lid_to_pn_map(wire_map.clone());
        }
        let needs_fill = mode == AddressingMode::Lid
            && info
                .participants
                .iter()
                .any(|p| p.is_lid() && info.phone_jid_for_lid_user(&p.user).is_none());
        // Only a confirmed wire assignment can settle a new or conflicting
        // number. A later reply may omit it and pick up the old durable pair.
        let (aliases_agree, pending) = self.check_retry_aliases(cached.as_deref(), &wire_map);
        let unchanged = aliases_agree
            && cached.as_ref().is_some_and(|old| {
                old.addressing_mode == mode && old.participants == info.participants
            });
        recovery_state::defer_aliases(self.client, jid, pending);
        let previous = cached.and_then(|old| recovery_state::predecessor(self.client, jid, old));
        // Quarantine contradicted membership before yielding. A removal is
        // free to proceed during enrichment and supersedes this reply.
        if needs_fill {
            if !unchanged {
                metadata.begin_retry_publication();
            }
            let checkpoint = metadata._guard.checkpoint();
            drop(metadata);
            self.fill_routing_pns(jid, &mut info, required_pn).await;
            metadata = self.client.lock_group_metadata(jid).await;
            if !checkpoint.unchanged() {
                return Err(GroupError::InvalidRequest(
                    "group changed during phone lookup".into(),
                ));
            }
        }
        let previous = previous.map(|prior| prior.for_reply(&info));
        check_generation()?;
        metadata.begin_retry_publication();
        self.learn_wire_mappings(&wire_map).await;
        let preservation = metadata.retirement_preservation(info.addressing_mode).await;
        check_generation()?;
        let guard = metadata._guard;
        let jid = jid.clone();
        let (tx, rx) = futures::channel::oneshot::channel();
        // Once admitted, the owner keeps the lane through both storage and L1,
        // even when the request times out or the caller drops its future.
        self.client.runtime.spawn_detached(Box::pin(async move {
            let metadata = GroupMetadataGuard {
                client: &client,
                jid: &jid,
                _guard: guard,
            };
            let info = Arc::new(info);
            let installed = metadata
                .publish_retry_snapshot(&info, preservation, previous, &wire_map)
                .await;
            if installed {
                recovery_state::confirm_aliases(&client, &jid, &wire_map);
            }
            let _ = tx.send(installed.then(|| RetrySnapshot {
                info,
                checkpoint: metadata._guard.checkpoint(),
            }));
        }));
        let published = rx.await.map_err(|_| IqError::NotConnected)?;
        if !mapping_valid {
            return Err(GroupError::InvalidRequest(
                "retry needs one explicit phone mapping".into(),
            ));
        }
        Ok((mode, published))
    }

    /// Take the lane before the corroborating query. A timeout here can
    /// defer preparation without losing an already confirmed retirement.
    pub(crate) async fn lock_history_retirement<'g>(
        &self,
        jid: &'g Jid,
        expected: &GroupMetadata,
    ) -> Result<Option<GroupMetadataGuard<'g>>, RetryPrepareError>
    where
        'a: 'g,
    {
        let guard = self
            .metadata_guard(jid, true)
            .await
            .map_err(|_| RetryPrepareError::HistoryRoutingTimeout)?;
        let current = wacore::runtime::timeout(
            &*self.client.runtime,
            crate::send::OWNED_MARKING_WAIT,
            guard.retry_snapshot(false),
        )
        .await
        .map_err(|_| RetryPrepareError::GroupRoutingUnavailable)??;
        if let Some(info) = current
            && (info.addressing_mode != AddressingMode::Pn
                || !expected.matches_pn_members(info.participants.iter()))
        {
            return Ok(None);
        }
        Ok(Some(guard))
    }

    /// Routing view of a group using the requested cache freshness policy.
    ///
    /// A refresh leaves the current snapshot readable while the network request
    /// is in flight, then atomically replaces it after a successful response.
    pub(crate) async fn routing_info_with_freshness(
        &self,
        jid: &Jid,
        freshness: crate::cache::Freshness,
    ) -> Result<Arc<GroupRoutingInfo>, GroupError> {
        Ok(self.routing_info_inner(jid, freshness, false).await?.info)
    }

    /// Send-path routing: the per-group lane acquisitions inside the slow
    /// path are bounded by the shared owned-marking deadline, so a send
    /// parked behind a stalled marking operation fails closed instead of
    /// hanging forever. Only acquisition waits are bounded; the group IQ
    /// and any admitted metadata write run to completion as before.
    #[inline(never)]
    pub(crate) async fn routing_info_with_freshness_bounded(
        &self,
        jid: &Jid,
        freshness: crate::cache::Freshness,
    ) -> Result<Arc<GroupRoutingInfo>, GroupError> {
        Ok(self.routing_info_inner(jid, freshness, true).await?.info)
    }

    pub(crate) fn routing_for_send(
        &self,
        jid: &Jid,
        freshness: crate::cache::Freshness,
    ) -> impl Future<Output = Result<SendRouting, GroupError>> {
        self.routing_info_inner(jid, freshness, true)
    }

    // A peer can retire the sender key without replacing our private roster.
    // Recheck the original roster before distributing a new key to its devices.
    #[inline(never)]
    fn can_distribute(&self, jid: &Jid, info: &GroupRoutingInfo) -> bool {
        !recovery_state::needs_confirmation(self.client, jid)
            && recovery_state::observe_caches(
                self.client,
                jid,
                recovery_state::Event::Check(Some(info)),
            )
    }

    #[inline(never)]
    async fn routing_info_inner(
        &self,
        jid: &Jid,
        freshness: crate::cache::Freshness,
        bound_metadata_lock: bool,
    ) -> Result<SendRouting, GroupError> {
        let mut checkpoint = publication::Checkpoint::capture(self.client, jid);
        let cache = self.client.get_group_cache();
        let mut cached = cache.get(jid).await;
        checkpoint.finish_read();
        // A warm entry that survived a failed eviction of a rejected roster
        // must not be served, and its phash must not feed a refresh either:
        // fall through as a cold miss so the persisted blob stays
        // suppressed and the server answers with a full roster. Unmarked
        // groups keep the warm hit.
        if cached.is_some() && recovery_state::warm_rejected_contains(self.client, jid) {
            cached = None;
        }
        if freshness == crate::cache::Freshness::CachePreferred
            && let Some(cached) = cached.take()
            && (!bound_metadata_lock || self.can_distribute(jid, &cached))
        {
            return Ok(SendRouting::new(cached, checkpoint));
        }

        // Cache hits must not reserve the network/storage state machine in
        // every caller's future. Allocate that phase only on a miss/refresh.
        self.routing_info_from_source(jid, cached, bound_metadata_lock)
            .await
    }

    /// Acquire the group metadata lane, optionally bounded. The bounded
    /// form shares the send path's distribution-lock deadline and error.
    pub(crate) async fn metadata_guard<'g>(
        &self,
        jid: &'g Jid,
        bound: bool,
    ) -> Result<GroupMetadataGuard<'g>, GroupError>
    where
        'a: 'g,
    {
        if !bound {
            return Ok(self.client.lock_group_metadata(jid).await);
        }
        match wacore::runtime::timeout(
            &*self.client.runtime,
            crate::send::OWNED_MARKING_WAIT,
            self.client.lock_group_metadata(jid),
        )
        .await
        {
            Ok(guard) => Ok(guard),
            Err(_) => Err(GroupError::Internal(Box::new(
                crate::send::SendInternalError::GroupDistributionLockTimeout,
            ))),
        }
    }

    #[inline(never)]
    fn routing_info_from_source<'b>(
        &'b self,
        jid: &'b Jid,
        mut cached: Option<Arc<GroupRoutingInfo>>,
        bound_metadata_lock: bool,
    ) -> wacore::runtime::BoxFuture<'b, Result<SendRouting, GroupError>> {
        // Keep the large, network-bound state machine shared between refresh
        // and cache-miss callers. The cache-hit fast path stays in
        // `routing_info_with_freshness`, while this boundary prevents LTO from
        // cloning the slow path for each statically known freshness policy.
        Box::pin(async move {
            loop {
                // Send the persisted participant phash (WA Web queryGroup phash) so
                // the server can omit <group> for an unchanged snapshot. On a cold
                // L1, keep the lane through the request: without an Arc to compare,
                // this is the only way to distinguish "still absent" from a
                // notification that invalidated an already-absent snapshot.
                // A private cache vetoed by a peer needs a full answer ordered
                // after that change. Never clear it from an overlapping warm IQ.
                let mut cold_metadata = None;
                let (pending_aliases, recover) = loop {
                    // A patch can fail while a cold reader is queued. Check
                    // the recovery state only after acquiring the lane.
                    if cached.is_none() {
                        cold_metadata = Some(self.metadata_guard(jid, bound_metadata_lock).await?);
                    }
                    let pending = recovery_state::aliases_pending(self.client, jid, None);
                    let recover = pending
                        || recovery_state::needs_confirmation(self.client, jid)
                        || !recovery_state::observe_caches(
                            self.client,
                            jid,
                            recovery_state::Event::Check(None),
                        );
                    if cold_metadata.is_some() || !recover {
                        break (pending, recover);
                    }
                    cached = None;
                };
                let mut cold_current_unknown = false;
                if !recover && cold_metadata.is_some() {
                    match self.routing_snapshot_bounded(jid).await {
                        Some(Some(current)) => {
                            cached = Some(current);
                            continue;
                        }
                        Some(None) => {}
                        // A stalled or failed read is not a confirmed
                        // eviction: do not feed the persisted phash either,
                        // the full answer below replaces whatever is there.
                        None => cold_current_unknown = true,
                    }
                }
                // The linked-device exception proves addressing only. A
                // participant hash cannot validate the announcement flag.
                let persisted = if !recover
                    && !cold_current_unknown
                    && let Some(metadata) = &cold_metadata
                    && !recovery_state::warm_rejected_contains(self.client, jid)
                {
                    metadata.read_persisted().await.ok().flatten()
                } else {
                    None
                };
                let phash = cached
                    .as_deref()
                    .or(persisted.as_ref().map(|(info, _)| info))
                    .and_then(|info| {
                        wacore::messages::MessageUtils::participant_list_hash(&info.participants)
                            .ok()
                    });
                // Captured after cold preparation, immediately before
                // the IQ is sent, on every iteration: a notice landing
                // during the persisted read is included, one landing
                // while the IQ is in flight is not.
                let query_notice_seq = self.client.groups_dirty_notice_seq();
                let registry = &self.client.group_metadata_inflight;
                let verify_dirty = query_notice_seq != 0 && registry.has_outstanding_groups_dirty();
                // A peer can initialize its private cache during the IQ.
                // Capture the connection now and decide on readback after the write.
                let generation = self
                    .client
                    .connection_generation
                    .load(std::sync::atomic::Ordering::Acquire);
                let shutdown = self.client.connection_shutdown_signal();
                let scope = crate::client::NotificationScope::new(generation, &shutdown);

                let group = match self
                    .client
                    .execute(GroupQueryIq::with_phash(jid, phash))
                    .await?
                {
                    GroupMetadataOutcome::NotModified => {
                        if let Some(metadata) = cold_metadata.take() {
                            let (mut info, persisted) = persisted.ok_or_else(|| {
                                GroupError::InvalidRequest(
                                    "server returned not-modified group but nothing was cached"
                                        .into(),
                                )
                            })?;
                            self.fill_routing_pns(jid, &mut info, None).await;
                            // Promotion publishes the decoded blob as a
                            // new cache entry, so it mints its own token
                            // instead of keeping the blob writer's.
                            info.refresh_publication_token();
                            let info = Arc::new(info);
                            metadata
                                .cache(Arc::clone(&info), CacheSource::Promotion(persisted))
                                .await;
                            return Ok(SendRouting::new(info, metadata._guard.checkpoint()));
                        }

                        // Participant mutations use the same per-group lane, so the
                        // snapshot and its persisted blob cannot change between this
                        // check and the decision below.
                        let metadata = self.metadata_guard(jid, bound_metadata_lock).await?;
                        let current = self.routing_snapshot_bounded(jid).await;
                        metadata.check_warm_reply(
                            cached.as_ref(),
                            None,
                            current.as_ref().map(|entry| entry.as_ref()),
                        )?;
                        if let Some(Some(current)) = current {
                            // A warm snapshot can predate mappings learned since
                            // it was published; enrich a copy rather than serve
                            // stale LIDs to the device query.
                            let missing = current.addressing_mode == AddressingMode::Lid
                                && current.participants.iter().any(|participant| {
                                    participant.is_lid()
                                        && current
                                            .phone_jid_for_lid_user(&participant.user)
                                            .is_none()
                                });
                            if missing {
                                let mut enriched = (*current).clone();
                                self.fill_routing_pns(jid, &mut enriched, None).await;
                                let learned = enriched.participants.iter().any(|participant| {
                                    participant.is_lid()
                                        && current
                                            .phone_jid_for_lid_user(&participant.user)
                                            .is_none()
                                        && enriched
                                            .phone_jid_for_lid_user(&participant.user)
                                            .is_some()
                                });
                                // Publish only on actual learning: publish
                                // rewrites the durable blob, which a plain
                                // warm hit must not pay for.
                                if learned {
                                    // The enriched copy publishes over
                                    // the warm entry as a replacement.
                                    enriched.refresh_publication_token();
                                    let enriched = Arc::new(enriched);
                                    metadata.publish(Arc::clone(&enriched)).await;
                                    return Ok(SendRouting::new(
                                        enriched,
                                        metadata._guard.checkpoint(),
                                    ));
                                }
                            }
                            return Ok(SendRouting::new(current, metadata._guard.checkpoint()));
                        }

                        // The warm snapshot used for the conditional request was
                        // invalidated while the IQ was in flight. Retry without it
                        // instead of resurrecting pre-notification membership.
                        drop(metadata);
                        cached = None;
                        continue;
                    }
                    GroupMetadataOutcome::Full(group) => *group,
                };

                if !same_exact_jid(&group.id, jid) {
                    return Err(GroupError::InvalidRequest(
                        "unexpected group in routing response".into(),
                    ));
                }
                let prepared = self
                    .routing_info_from_response(jid, group, pending_aliases)
                    .await;

                // Compare and publish while holding the same lane as participant
                // mutations. Persisting inside the guard prevents the durable blob
                // and L1 snapshot from being committed in opposite orders.
                let metadata = match cold_metadata {
                    Some(metadata) => metadata,
                    None => {
                        let metadata = self.metadata_guard(jid, bound_metadata_lock).await?;
                        let current = self.routing_snapshot_bounded(jid).await;
                        metadata.check_warm_reply(
                            cached.as_ref(),
                            prepared.as_ref().ok().map(|(info, _)| info.as_ref()),
                            current.as_ref().map(|entry| entry.as_ref()),
                        )?;
                        let current = current.flatten();
                        let unchanged = same_routing_snapshot(cached.as_ref(), current.as_ref());
                        if !unchanged {
                            let checkpoint = metadata._guard.checkpoint();
                            drop(metadata);
                            prepared.map_err(|_| Self::ambiguous_phones())?;
                            if let Some(current) = current {
                                return Ok(SendRouting::new(current, checkpoint));
                            }
                            cached = None;
                            continue;
                        }
                        metadata
                    }
                };

                let (info, supplied) = prepared.map_err(|pending| {
                    if scope.is_current(self.client) {
                        recovery_state::defer_aliases(self.client, jid, *pending);
                        metadata.begin_retry_publication();
                    }
                    Self::ambiguous_phones()
                })?;
                // Finish an admitted write even on shutdown. Only the optional
                // readback is cancellable, using the connection from before the IQ.
                let written = metadata.publish_with_written_blob(Arc::clone(&info)).await;
                if (recover
                    || recovery_state::has_peer(self.client)
                    || (bound_metadata_lock && written.is_none()))
                    && let Some(Some(current)) = scope
                        .run(self.client, self.routing_snapshot_bounded(jid))
                        .await
                    && scope.is_current(self.client)
                    && same_routing_snapshot(Some(&info), current.as_ref())
                {
                    // A full reply retained in cache can serve this send even
                    // when persistence failed. Keep the retry veto and reject
                    // the reply if either store changes before distribution.
                    if written.is_none() {
                        return Ok(SendRouting::verified(info, metadata._guard.checkpoint()));
                    }
                    recovery_state::confirm_roster(self.client, jid, &info);
                    if let Some(wire) = supplied {
                        recovery_state::confirm_aliases(self.client, jid, &wire);
                    }
                }
                // Both replacement writes can fail after a full reply that
                // exactly confirms the saved roster behind a Persisted
                // rejection. The lane has been held since the reply was
                // checked, so no removal could have applied in between.
                // Record the narrow saved-roster confirmation instead of
                // clearing the write-failure flag group-wide, which would
                // also release an older send holding the pre-removal
                // roster. A peer that could set this backend's
                // write-failure flag shares the backend lane held here, and
                // a peer sharing only the cache would have replaced the
                // Persisted rejection checked below.
                if written.is_none()
                    && !pending_aliases
                    && !recovery_state::blob_contains(self.client, jid)
                    && scope.is_current(self.client)
                    && let Some(recovery_state::Rejection::Persisted(expected)) =
                        recovery_state::rejection(self.client, jid)
                    && let Some(Ok(Some((saved, id)))) =
                        scope.run(self.client, metadata.read_persisted()).await
                    && id == expected
                    && saved.addressing_mode == info.addressing_mode
                    && saved.participants == info.participants
                    && saved.is_restricted_chat() == info.is_restricted_chat()
                    && saved
                        .is_community_announce
                        .is_none_or(|flag| Some(flag) == info.is_community_announce)
                {
                    recovery_state::confirm_saved_roster(self.client, jid);
                }
                if let Some(blob) = written
                    && verify_dirty
                    && registry.has_outstanding_groups_dirty()
                    && scope
                        .run(self.client, metadata.written_blob_matches(&blob))
                        .await
                        == Some(true)
                    && scope.is_current(self.client)
                {
                    registry.record_group_server_refresh(
                        jid,
                        query_notice_seq,
                        Arc::downgrade(&info),
                    );
                    metadata._guard.confirm_restriction(query_notice_seq);
                }
                return Ok(SendRouting::verified(info, metadata._guard.checkpoint()));
            }
        })
    }

    /// Convert one full group answer into the cached routing view: participant
    /// roster, LID-to-PN map learned from the wire, and announcement-group flag.
    /// Runs no lane guard; callers compare and publish under the lane.
    async fn routing_info_from_response(
        &self,
        jid: &Jid,
        group: GroupMetadataResponse,
        pending_aliases: bool,
    ) -> Result<
        (Arc<GroupRoutingInfo>, Option<recovery_state::WirePhones>),
        Box<recovery_state::PendingAliases>,
    > {
        Self::validate_retry_phones(&group)?;
        let (mut info, wire_map) = Self::build_routing_info(group);
        self.learn_wire_mappings(&wire_map).await;
        let supplied = pending_aliases.then(|| wire_map.clone());
        if !wire_map.is_empty() {
            info.set_lid_to_pn_map(wire_map);
        }
        self.fill_routing_pns(jid, &mut info, None).await;
        Ok((Arc::new(info), supplied))
    }

    /// Local half of the conversion: roster and wire LID map, no writes.
    /// The caller sets the map into the info once it decides to keep both.
    fn build_routing_info(
        group: GroupMetadataResponse,
    ) -> (GroupRoutingInfo, HashMap<wacore_binary::CompactString, Jid>) {
        // Single pass: move participants out and build lid_to_pn_map alongside.
        let participant_count = group.participants.len();
        let is_lid = group.addressing_mode == AddressingMode::Lid;
        let mut participants = Vec::with_capacity(participant_count);
        let mut lid_to_pn_map: HashMap<wacore_binary::CompactString, Jid> = if is_lid {
            HashMap::with_capacity(participant_count)
        } else {
            HashMap::new()
        };
        for participant in group.participants {
            if is_lid && let Some(pn) = participant.phone_number {
                lid_to_pn_map.insert(participant.jid.user.clone(), pn);
            }
            participants.push(participant.jid);
        }

        let mut info = GroupRoutingInfo::new(participants, group.addressing_mode);
        info.is_community_announce = Some(group.is_default_sub_group);
        info.is_limit_companion_sharing_enabled = Some(group.is_limit_companion_sharing_enabled);
        (info, lid_to_pn_map)
    }

    /// Write side of the conversion: populate lid_pn_cache so
    /// silent-observer participants (no messages from them) get their
    /// mapping; otherwise `invalidate_device_cache` can't resolve the PN
    /// alias and leaves zombie registry entries. Callers that must not
    /// publish mappings for a stale answer learn only after their final
    /// freshness check.
    async fn learn_wire_mappings(
        &self,
        lid_to_pn_map: &HashMap<wacore_binary::CompactString, Jid>,
    ) {
        if lid_to_pn_map.is_empty() {
            return;
        }
        let Some(client_arc) = self.client.self_weak.get().and_then(|w| w.upgrade()) else {
            return;
        };
        let mut batch = Vec::with_capacity(lid_to_pn_map.len());
        for (lid_user, pn_jid) in lid_to_pn_map {
            if pn_jid.is_pn() {
                batch.push((lid_user.as_str().to_string(), pn_jid.user.to_string()));
            }
        }
        client_arc
            .learn_lid_pn_mappings_batch(batch, crate::lid_pn_cache::LearningSource::Other)
            .await;
    }

    async fn fill_routing_pns(
        &self,
        jid: &Jid,
        info: &mut GroupRoutingInfo,
        wire_only: Option<&Jid>,
    ) {
        if info.addressing_mode != AddressingMode::Lid {
            return;
        }
        let mut resolved = self
            .resolve_missing_phones(PhoneSource::Routing(info, wire_only))
            .await
            .into_iter()
            .map(|(i, pn)| (info.participants[i].user.clone(), pn))
            .collect();
        recovery_state::filter_pending(self.client, jid, &mut resolved);
        info.fill_missing_lid_to_pn_mappings(resolved);
    }

    pub(super) async fn fill_participant_pns(&self, meta: &mut GroupMetadata) {
        self.fill_participant_pns_with_freshness(meta, false).await;
    }

    async fn fill_participant_pns_with_freshness(
        &self,
        meta: &mut GroupMetadata,
        current_only: bool,
    ) {
        if meta.addressing_mode != AddressingMode::Lid {
            return;
        }
        let source = if current_only {
            PhoneSource::History(meta)
        } else {
            PhoneSource::Metadata(meta)
        };
        for (i, pn) in self.resolve_missing_phones(source).await {
            meta.participants[i].phone_number = Some(pn);
        }
    }

    // Keep one bounded lookup pipeline for all three policies. Borrowing
    // participants by index avoids copying every missing JID before the reads.
    #[inline(never)]
    async fn resolve_missing_phones(&self, source: PhoneSource<'_>) -> Vec<(usize, Jid)> {
        use futures::StreamExt;
        let count = match source {
            PhoneSource::Routing(info, _) => info.participants.len(),
            PhoneSource::Metadata(meta) | PhoneSource::History(meta) => meta.participants.len(),
        };
        let mut pending = (0..count)
            .filter(|&i| {
                let jid = match source {
                    PhoneSource::Routing(info, _) => {
                        let jid = &info.participants[i];
                        if info.phone_jid_for_lid_user(&jid.user).is_some() {
                            return false;
                        }
                        jid
                    }
                    PhoneSource::Metadata(meta) | PhoneSource::History(meta) => {
                        let participant = &meta.participants[i];
                        if participant.phone_number.is_some() {
                            return false;
                        }
                        &participant.jid
                    }
                };
                jid.is_lid()
            })
            .peekable();
        if pending.peek().is_none() {
            return Vec::new();
        }
        futures::stream::iter(pending)
            .map(|i| async move {
                let pn = match source {
                    PhoneSource::History(meta) => {
                        let jid = &meta.participants[i].jid;
                        self.client.known_history_recipient_alias(jid).await?
                    }
                    PhoneSource::Metadata(meta) => {
                        let jid = &meta.participants[i].jid;
                        let entry = self.client.get_lid_pn_entry(jid).await.ok()??;
                        Jid::pn(&*entry.phone_number)
                    }
                    PhoneSource::Routing(roster, wire_only) => {
                        let jid = &roster.participants[i];
                        // A historical row must not warm the alias cache or take
                        // a phone number assigned to another LID by this reply.
                        let phone = match self
                            .client
                            .lid_pn_cache
                            .get_phone_number_compact(&jid.user)
                            .await
                        {
                            Some(phone) => phone,
                            None => self
                                .client
                                .persistence_manager
                                .backend_ref()
                                .get_lid_mapping(&jid.user)
                                .await
                                .ok()??
                                .phone_number
                                .into(),
                        };
                        if wire_only.is_some_and(|pn| pn.user == phone)
                            || roster.lid_user_for_phone_user(&phone).is_some()
                        {
                            return None;
                        }
                        Jid::pn(phone)
                    }
                };
                Some((i, pn))
            })
            .buffer_unordered(16)
            .filter_map(std::future::ready)
            .collect()
            .await
    }

    /// List every group the account participates in as slim overviews.
    ///
    /// Always hits the network (one `participating` IQ sent as the overview
    /// projection: no `<participants>` / `<description>` children requested)
    /// and parses only id, subject, size, and the community-hierarchy flags
    /// from each `<group>` node — participants are never collected. Never
    /// backfills LID/PN mappings and never fans out per group, so this stays
    /// one round trip no matter how many groups come back. For the full
    /// user-facing object use [`Groups::fetch_metadata`].
    pub async fn list_participating(&self) -> Result<Vec<GroupOverview>, GroupError> {
        let response = self
            .client
            .execute(GroupParticipatingOverviewIq::new())
            .await?;

        Ok(response
            .groups
            .iter()
            .map(GroupOverview::from_overview_data)
            .collect())
    }

    /// Refresh every participating group's routing snapshot from one bulk
    /// participating IQ, for the groups dirty bit. Truncated entries are
    /// batch-fetched by cumulative participant size and count, never one IQ
    /// per group. Refreshes serialize behind a client-local gate, each
    /// running its own query, and a revision journal records guard-mediated
    /// mutations per IQ checkpoint; a group changed during its request
    /// flight stops the refresh, and the caller must leave the dirty bit
    /// set instead of cleaning it.
    ///
    /// The refresh machinery is outlined (`inline(never)` here and on its
    /// cold helpers): it runs once per dirty bit, so its state machines
    /// stay out of the notification and publish callers instead of being
    /// cloned into each of them.
    #[inline(never)]
    pub(crate) async fn refresh_participating_groups(
        &self,
        scope: wacore::sync_engine::app_state::SyncScope,
        shutdown: &wacore::runtime::ShutdownSignal,
    ) -> Result<(), GroupRefreshError> {
        let nscope = crate::client::NotificationScope::new(scope.generation(), shutdown);
        if !self.refresh_admits(scope, nscope) {
            return Err(GroupRefreshError::StaleScope);
        }
        // Bound to the connection this refresh was admitted on, captured
        // before the gate wait: both IQs below send on that socket or not
        // at all, so a replacement installed while this refresh queued or
        // waited for capacity cannot receive the old worker's query.
        let bound = crate::client::OwnedBoundConnection::capture(
            self.client,
            scope.generation(),
            shutdown.clone(),
        );
        let registry = &self.client.group_metadata_inflight;
        let _bulk = registry.begin_bulk_refresh();
        // Idle waits cancel promptly on retirement; nothing has started
        // yet, so cancelling here leaves no partial effect.
        let Some(_gate) = nscope.run(self.client, _bulk.gate.lock_arc()).await else {
            return Err(GroupRefreshError::StaleScope);
        };
        registry.reset_bulk_journal();
        let _reader = publication::BulkReader::register(self.client);
        // Rechecked on acquisition, before the first IQ: a caller that
        // queued behind an older refresh sends nothing once retired.
        if !self.refresh_admits(scope, nscope) {
            return Err(GroupRefreshError::StaleScope);
        }
        let checkpoint = registry.bulk_checkpoint();
        let dirty_capture = self.client.groups_dirty_notice_seq();
        let entries = self
            .execute_bound_iq(GroupParticipatingRefreshIq::new(), &bound, scope, nscope)
            .await?;
        // An empty answer is still an answer from a connection that may
        // have retired underneath it.
        if !self.refresh_admits(scope, nscope) {
            return Err(GroupRefreshError::StaleScope);
        }

        // Validate the whole answer before publishing any of it: duplicate
        // rows for one group that disagree are contradicted state, and
        // picking the first would publish a guessed roster and clean. A
        // forbidden, missing or empty row anywhere in the reply rejects
        // the whole reply, so no row publishes ahead of the failure.
        for entry in &entries {
            match entry {
                RawBatchResult::Full(info) if info.participants.is_empty() => {
                    return Err(GroupRefreshError::Incomplete(
                        "participating answer carried a group with no participants",
                    ));
                }
                RawBatchResult::Forbidden(_) | RawBatchResult::NotFound(_) => {
                    return Err(GroupRefreshError::Incomplete(
                        "participating answer carried a forbidden or missing group",
                    ));
                }
                _ => {}
            }
        }
        let entries = self
            .check_refresh_rows(
                entries,
                "participating answer carried conflicting rows for one group",
                checkpoint,
                scope,
                nscope,
                None,
            )
            .await?;

        let mut published: Vec<(Jid, Arc<GroupRoutingInfo>)> = Vec::new();
        let mut truncated: Vec<TruncatedRefetch> = Vec::new();
        for entry in entries {
            match entry {
                RawBatchResult::Full(info) => {
                    self.publish_refreshed_group(
                        *info,
                        checkpoint,
                        dirty_capture,
                        scope,
                        nscope,
                        &mut published,
                    )
                    .await?;
                }
                RawBatchResult::Truncated {
                    id,
                    size,
                    is_parent_group,
                } => {
                    truncated.push(TruncatedRefetch {
                        id,
                        size,
                        is_parent_group,
                    });
                }
                RawBatchResult::Forbidden(_) | RawBatchResult::NotFound(_) => {
                    return Err(GroupRefreshError::Incomplete(
                        "participating answer carried a forbidden or missing group",
                    ));
                }
            }
        }

        for batch in truncated_refetch_batches(truncated) {
            self.refetch_truncated_batch(batch, scope, shutdown, &bound, &mut published)
                .await?;
        }
        self.verify_final_retention(&published, scope, shutdown)
            .await?;
        Ok(())
    }

    #[inline(never)]
    async fn check_refresh_rows(
        &self,
        rows: Vec<RawBatchResult>,
        conflict: &'static str,
        checkpoint: u64,
        scope: wacore::sync_engine::app_state::SyncScope,
        nscope: crate::client::NotificationScope<'_>,
        batch: Option<&[TruncatedRefetch]>,
    ) -> Result<Vec<RawBatchResult>, GroupRefreshError> {
        let conflicts = match checked_bulk_rows(rows, conflict) {
            Ok(rows) => return Ok(rows),
            Err(BulkRowError::Conflict(reason)) => {
                return Err(GroupRefreshError::Incomplete(reason));
            }
            Err(BulkRowError::Phones(conflicts)) => conflicts,
        };
        for (jid, pending) in conflicts {
            if batch.is_none_or(|entries| entries.iter().any(|row| same_exact_jid(&row.id, &jid))) {
                let guard = nscope
                    .run(self.client, self.client.lock_group_metadata(&jid))
                    .await
                    .ok_or(GroupRefreshError::StaleScope)?;
                // One superseded group must not skip later quarantines.
                if self
                    .check_publishable(&jid, checkpoint, scope, nscope)
                    .is_ok()
                {
                    recovery_state::defer_aliases(self.client, &jid, *pending);
                    guard.begin_retry_publication();
                }
            }
        }
        Err(GroupRefreshError::Incomplete(
            "ambiguous group phone mapping",
        ))
    }

    /// Publish one refreshed roster unless the group changed after this
    /// request's checkpoint. The local build and the cache-read PN fill run
    /// before the lane and write nothing; under the lane the checkpoint and
    /// scope are checked, mappings are learned, and the check repeats
    /// before the storage commit starts, so a stale answer leaves no side
    /// effects behind. A commit already started is never cancelled.
    #[inline(never)]
    async fn publish_refreshed_group(
        &self,
        group: GroupMetadataResponse,
        checkpoint: u64,
        dirty_capture: u64,
        scope: wacore::sync_engine::app_state::SyncScope,
        nscope: crate::client::NotificationScope<'_>,
        published: &mut Vec<(Jid, Arc<GroupRoutingInfo>)>,
    ) -> Result<(), GroupRefreshError> {
        let jid = group.id.clone();
        if !self.refresh_admits(scope, nscope) {
            return Err(GroupRefreshError::StaleScope);
        }
        let (mut info, wire_map) = Self::build_routing_info(group);
        if !wire_map.is_empty() {
            info.set_lid_to_pn_map(wire_map.clone());
        }
        // The PN fill is read-only backend work parked before the lane: it
        // runs through the captured scope so retirement cancels it (and
        // releases the bulk gate) instead of holding the refresh open.
        // Owned side effects (learning, publishing) stay outside this race.
        let Some(()) = nscope
            .run(self.client, self.fill_routing_pns(&jid, &mut info, None))
            .await
        else {
            return Err(GroupRefreshError::StaleScope);
        };
        let info = Arc::new(info);
        let proof = (dirty_capture != 0).then(|| (dirty_capture, Arc::downgrade(&info)));

        // The lane wait is idle time: retirement cancels it promptly. Once
        // the lane is held, learning runs to completion (already started);
        // the recheck after it gates the storage commit.
        let Some(metadata) = nscope
            .run(self.client, self.client.lock_group_metadata(&jid))
            .await
        else {
            return Err(GroupRefreshError::StaleScope);
        };
        self.check_publishable(&jid, checkpoint, scope, nscope)?;
        // The wait for the detached learner is idle time too: retirement
        // releases the lane and the bulk gate instead of holding them
        // behind a learner whose mapping mutex an earlier write still
        // holds. Cancelling this wait drops only the wait. The learner
        // task runs detached, so a mapping commit it already started
        // still finishes.
        let Some(()) = nscope
            .run(self.client, self.learn_wire_mappings(&wire_map))
            .await
        else {
            return Err(GroupRefreshError::StaleScope);
        };
        self.check_publishable(&jid, checkpoint, scope, nscope)?;
        // The bulk path replaces the stored roster exactly like `publish`
        // does, so it owes the same retirement preservation first: a
        // rejected blob (corrupt, or the other addressing mode) can be the
        // only surviving evidence of an unfinished sender-key retirement
        // after a restart, and overwriting it without recording the intent
        // would let a redelivered Remove skip the required key reset.
        // Failing here leaves the groups dirty marker pending, so the
        // refresh is retried instead of cleaning over the evidence.
        // The preservation read is idle time under the lane and the bulk
        // gate: retirement cancels it instead of blocking a replacement
        // connection's refresh behind a read nobody will publish from.
        // The intent write, once started, runs to completion.
        let Some(preservation) = nscope
            .run(
                self.client,
                metadata.retirement_preservation(info.addressing_mode),
            )
            .await
        else {
            return Err(GroupRefreshError::StaleScope);
        };
        self.check_publishable(&jid, checkpoint, scope, nscope)?;
        if !metadata.apply_retirement_preservation(preservation).await {
            metadata.reject_marks();
            metadata.evict_current().await;
            return Err(GroupRefreshError::Incomplete(
                "retirement intent could not be recorded before roster replacement",
            ));
        }
        // The preservation read/write above is an await under the lane: a
        // mutation or retirement landing across it must still stop the
        // stale answer before its storage commit starts.
        self.check_publishable(&jid, checkpoint, scope, nscope)?;
        let written_blob = metadata
            .publish_scoped_with_blob(Arc::clone(&info), None)
            .await?;
        self.verify_retention(&metadata, &info, &written_blob, nscope)
            .await?;
        recovery_state::confirm_roster(self.client, &jid, &info);
        recovery_state::confirm_aliases(self.client, &jid, &wire_map);
        published.push((jid.clone(), Arc::clone(&info)));
        if let Some((seq, snapshot)) = proof
            && self
                .client
                .group_metadata_inflight
                .has_outstanding_groups_dirty()
            && nscope
                .run(self.client, metadata.written_blob_matches(&written_blob))
                .await
                .unwrap_or(false)
        {
            self.client
                .group_metadata_inflight
                .record_group_server_refresh(&jid, seq, snapshot);
            metadata._guard.confirm_restriction(seq);
        }
        Ok(())
    }

    /// Prove the exact published snapshot is retained somewhere before the
    /// caller may clean. The common local-cache path matches by pointer and
    /// reads nothing else. A custom store decodes a fresh Arc on every get,
    /// so pointer equality never holds there. Its copy matches by
    /// publication identity and roster instead of by serializing both
    /// snapshots again. The identity covers the token fields and the roster
    /// covers every other serialized field, so the pair says what byte
    /// equality said. A mismatching cached entry shadows the correct copy,
    /// so it is evicted under the lane; failure to evict withholds the
    /// clean. The reads here are cancellable on retirement; an eviction
    /// once started runs to completion.
    #[inline(never)]
    async fn verify_retention(
        &self,
        metadata: &GroupMetadataGuard<'_>,
        info: &Arc<GroupRoutingInfo>,
        written_blob: &[u8],
        nscope: crate::client::NotificationScope<'_>,
    ) -> Result<(), GroupRefreshError> {
        let jid = metadata.jid;
        let Some(cached) = nscope.run(self.client, metadata.current()).await else {
            return Err(GroupRefreshError::StaleScope);
        };
        if same_routing_snapshot(Some(info), cached.as_ref()) {
            return Ok(());
        }
        let cache_absent_unconfirmed = cached.is_none();
        let client = self.client;
        let backend = self.client.persistence_manager.backend_ref();
        let jid_string = jid.to_string();
        let cache = self.client.get_group_cache();
        let verification = async {
            let blob_matches = matches!(
                backend.get_group_metadata(&jid_string).await,
                Ok(Some(bytes)) if bytes.as_slice() == written_blob
            );
            // Only an explicit Ok(false) from a cache that read as empty
            // confirms absence. An errored custom get stays unconfirmed,
            // so a possible stale shadow must still be evicted below.
            let confirmed_absent = cache_absent_unconfirmed
                && matches!(cache.contains_key_checked(jid).await, Ok(false));
            (blob_matches, confirmed_absent)
        };
        let Some((blob_matches, confirmed_absent)) = nscope.run(client, verification).await else {
            return Err(GroupRefreshError::StaleScope);
        };
        if !confirmed_absent {
            // Suppress the stale warm entry before attempting removal:
            // a failed eviction must not leave it servable while the
            // matching durable blob stays usable cold.
            recovery_state::reject_cache(
                self.client,
                jid,
                blob_matches.then(|| BlobId::new(written_blob, info.addressing_mode)),
            );
            metadata.evict_cache().await.map_err(|_| {
                GroupRefreshError::Incomplete("stale cached roster could not be evicted")
            })?;
            recovery_state::warm_rejected_forget(self.client, jid);
        }
        if blob_matches {
            return Ok(());
        }
        Err(GroupRefreshError::Incomplete(
            "published roster was not retained",
        ))
    }

    /// Reprove every published roster at refresh completion. Publishing a
    /// later group can evict an earlier roster from a capacity-sized L1,
    /// and a backend whose group put retains nothing leaves that roster
    /// nowhere. The per-publish check cannot see the later eviction, so
    /// the caller may clean only when each exact snapshot is still in L1
    /// or still matches the durable blob.
    #[inline(never)]
    async fn verify_final_retention(
        &self,
        published: &[(Jid, Arc<GroupRoutingInfo>)],
        scope: wacore::sync_engine::app_state::SyncScope,
        shutdown: &wacore::runtime::ShutdownSignal,
    ) -> Result<(), GroupRefreshError> {
        let nscope = crate::client::NotificationScope::new(scope.generation(), shutdown);
        for (jid, info) in published {
            if !self.refresh_admits(scope, nscope) {
                return Err(GroupRefreshError::StaleScope);
            }
            let Some(metadata) = nscope
                .run(self.client, self.client.lock_group_metadata(jid))
                .await
            else {
                return Err(GroupRefreshError::StaleScope);
            };
            let Some(cached) = nscope.run(self.client, metadata.current()).await else {
                return Err(GroupRefreshError::StaleScope);
            };
            // Pointer and roster matching below needs no serialization.
            // The snapshot is serialized only on the path that falls back
            // to comparing the durable blob.
            let matching_current = cached
                .as_ref()
                .filter(|current| Arc::ptr_eq(current, info) || current.same_roster(info));
            if let Some(current) = matching_current {
                // Reinstall under the lane so a cache-only roster's
                // TTL runs from this completion pass, not from its
                // earlier publish. The entry reinstalled is the one
                // the cache holds now. Reinstalling the earlier
                // publication would resurrect its identity after a
                // cache-only promotion replaced it with the same
                // roster under a new publication.
                if self
                    .client
                    .get_group_cache()
                    .try_insert(jid.clone(), Arc::clone(current))
                    .await
                    .is_err()
                {
                    return Err(GroupRefreshError::Incomplete(
                        "published roster was not retained at refresh completion",
                    ));
                }
                continue;
            }
            if cached.is_some() {
                // A mismatching warm entry may be a newer roster a
                // notification published after this refresh, not a
                // stale shadow: withhold the clean without hiding it.
                // The per-publish check already marks a shadow whose
                // eviction failed.
                return Err(GroupRefreshError::Incomplete(
                    "published roster was not retained at refresh completion",
                ));
            }
            // A cache read that came back empty may be a failed custom
            // get hiding a newer snapshot: only confirmed absence lets
            // the durable blob count, and a blob an invalidation marked
            // rejected is not retained however well its bytes match.
            let expected = GroupMetadataGuard::serialize(info.as_ref(), jid)?;
            let cache = self.client.get_group_cache();
            let backend = self.client.persistence_manager.backend_ref();
            let jid_string = jid.to_string();
            let verification = async {
                let confirmed_absent = matches!(cache.contains_key_checked(jid).await, Ok(false));
                let blob = backend.get_group_metadata(&jid_string).await;
                (confirmed_absent, blob)
            };
            let Some((confirmed_absent, blob)) = nscope.run(self.client, verification).await else {
                return Err(GroupRefreshError::StaleScope);
            };
            if !confirmed_absent
                || recovery_state::blob_contains(self.client, jid)
                || !matches!(blob, Ok(Some(bytes)) if bytes == expected)
            {
                return Err(GroupRefreshError::Incomplete(
                    "published roster was not retained at refresh completion",
                ));
            }
        }
        Ok(())
    }

    /// Send one refresh IQ on the connection captured at refresh entry.
    /// A binding that no longer matches the live socket is a stale scope,
    /// not an IQ failure on the replacement connection.
    #[inline(never)]
    async fn execute_bound_iq<S>(
        &self,
        spec: S,
        bound: &Option<crate::client::OwnedBoundConnection>,
        scope: wacore::sync_engine::app_state::SyncScope,
        nscope: crate::client::NotificationScope<'_>,
    ) -> Result<S::Response, GroupRefreshError>
    where
        S: wacore::iq::spec::IqSpec,
    {
        let Some(bound) = bound else {
            return Err(GroupRefreshError::Iq(IqError::NotConnected));
        };
        let bound = bound.bind(self.client);
        if bound.ensure_current().is_err() {
            return Err(GroupRefreshError::StaleScope);
        }
        match self.client.execute_in_scope(spec, &bound).await {
            Ok(response) => Ok(response),
            Err(error) => Err(if self.refresh_admits(scope, nscope) {
                GroupRefreshError::Iq(error)
            } else {
                GroupRefreshError::StaleScope
            }),
        }
    }

    /// Refresh admission: sync scope, per-connection signal, and teardown
    /// all still current. Generation alone misses a connection that ended
    /// through its shutdown signal without a generation change.
    #[inline(never)]
    fn refresh_admits(
        &self,
        scope: wacore::sync_engine::app_state::SyncScope,
        nscope: crate::client::NotificationScope<'_>,
    ) -> bool {
        self.client.admits(scope).is_ok()
            && nscope.is_current(self.client)
            && !self.client.is_shutting_down()
    }

    /// Whether this connection may still publish for `jid` and nothing
    /// mutated it during the refresh. Called with the group lane held, so
    /// the answer cannot change before the publish that follows it.
    fn check_publishable(
        &self,
        jid: &Jid,
        checkpoint: u64,
        scope: wacore::sync_engine::app_state::SyncScope,
        nscope: crate::client::NotificationScope<'_>,
    ) -> Result<(), GroupRefreshError> {
        if !self.refresh_admits(scope, nscope) {
            return Err(GroupRefreshError::StaleScope);
        }
        if self
            .client
            .group_metadata_inflight
            .bulk_changed_after(jid, checkpoint)
        {
            return Err(GroupRefreshError::Incomplete(
                "group changed while its refresh was in flight",
            ));
        }
        Ok(())
    }

    /// Batch-fetch one group of truncated entries and publish each answer.
    /// The checkpoint is taken as this batch's IQ goes out, so a mutation
    /// that landed earlier in the refresh does not block these answers and
    /// one during the batch flight still aborts them.
    #[inline(never)]
    async fn refetch_truncated_batch(
        &self,
        batch: Vec<TruncatedRefetch>,
        scope: wacore::sync_engine::app_state::SyncScope,
        shutdown: &wacore::runtime::ShutdownSignal,
        bound: &Option<crate::client::OwnedBoundConnection>,
        published: &mut Vec<(Jid, Arc<GroupRoutingInfo>)>,
    ) -> Result<(), GroupRefreshError> {
        let nscope = crate::client::NotificationScope::new(scope.generation(), shutdown);
        if !self.refresh_admits(scope, nscope) {
            return Err(GroupRefreshError::StaleScope);
        }
        let checkpoint = self.client.group_metadata_inflight.bulk_checkpoint();
        let dirty_capture = self.client.groups_dirty_notice_seq();
        let results = self
            .execute_bound_iq(
                BatchGetGroupInfoIq::new(
                    &batch
                        .iter()
                        .map(|entry| entry.id.clone())
                        .collect::<Vec<_>>(),
                ),
                bound,
                scope,
                nscope,
            )
            .await?;

        let results = self
            .check_refresh_rows(
                results,
                "batch refetch carried conflicting rows for one group",
                checkpoint,
                scope,
                nscope,
                Some(&batch),
            )
            .await?;
        let mut by_id: HashMap<Jid, RawBatchResult> = HashMap::with_capacity(results.len());
        for result in results {
            by_id.insert(bulk_result_id(&result).clone(), result);
        }

        // Every requested row must be a usable full roster before the
        // first one publishes. A reply that omits, truncates, forbids or
        // empties a later row rejects the batch without writing any row.
        for entry in &batch {
            match by_id.get(&entry.id) {
                Some(RawBatchResult::Full(info)) if !info.participants.is_empty() => {}
                Some(RawBatchResult::Full(_)) => {
                    return Err(GroupRefreshError::Incomplete(
                        "batch refetch carried a group with no participants",
                    ));
                }
                Some(RawBatchResult::Truncated { .. }) => {
                    return Err(GroupRefreshError::Incomplete(
                        "batch refetch returned a still-truncated group",
                    ));
                }
                Some(RawBatchResult::Forbidden(_)) | Some(RawBatchResult::NotFound(_)) => {
                    return Err(GroupRefreshError::Incomplete(
                        "batch refetch returned a forbidden or missing group",
                    ));
                }
                None => {
                    return Err(GroupRefreshError::Incomplete(
                        "batch refetch omitted a truncated group",
                    ));
                }
            }
        }

        for entry in &batch {
            match by_id.remove(&entry.id) {
                Some(RawBatchResult::Full(mut info)) => {
                    info.is_parent_group |= entry.is_parent_group;
                    if info.participants.is_empty() {
                        return Err(GroupRefreshError::Incomplete(
                            "batch refetch carried a group with no participants",
                        ));
                    }
                    self.publish_refreshed_group(
                        *info,
                        checkpoint,
                        dirty_capture,
                        scope,
                        nscope,
                        published,
                    )
                    .await?;
                }
                Some(RawBatchResult::Truncated { .. }) => {
                    return Err(GroupRefreshError::Incomplete(
                        "batch refetch returned a still-truncated group",
                    ));
                }
                Some(RawBatchResult::Forbidden(_)) | Some(RawBatchResult::NotFound(_)) => {
                    return Err(GroupRefreshError::Incomplete(
                        "batch refetch returned a forbidden or missing group",
                    ));
                }
                None => {
                    return Err(GroupRefreshError::Incomplete(
                        "batch refetch omitted a truncated group",
                    ));
                }
            }
        }
        Ok(())
    }

    /// Fetch the complete, user-facing metadata of a group.
    ///
    /// Returns an owned [`GroupMetadata`]: subject, description, creator,
    /// per-participant admin roles, and ephemeral and membership settings. The
    /// query hits the network (no phash is sent, so the server never answers
    /// `not-modified`) and the result does not populate the group cache.
    /// Protocol data only: participant phone numbers the server left out are
    /// NOT backfilled here. When PN-keyed display data is needed, call
    /// [`Groups::resolve_participant_addresses`] explicitly after this
    /// returns, so the extra cache/database cost reads at the callsite.
    ///
    /// **Concurrent calls for one group share a round trip.** A call that
    /// arrives while another is in flight is answered by that one instead of
    /// sending its own, so the metadata it returns can describe an instant
    /// slightly before the call was made — bounded by how long the query in
    /// flight has been running. Sequential calls are unaffected: each sends its
    /// own query. If you need a read that is strictly ordered after the moment
    /// you asked, wait for the outstanding call rather than issuing a second
    /// one alongside it.
    ///
    /// This is the right call for displaying or auditing a group. When you
    /// only need the participant list to send a message, the send path uses
    /// the crate-internal cached routing view instead.
    pub async fn fetch_metadata(&self, jid: &Jid) -> Result<GroupMetadata, GroupError> {
        self.fetch_metadata_with(jid, |metadata| metadata.into_owned())
            .await
    }

    pub(super) async fn fetch_metadata_with<T>(
        &self,
        jid: &Jid,
        project: impl FnOnce(Cow<'_, GroupMetadata>) -> T,
    ) -> Result<T, GroupError> {
        // Coalesced, because this is the one metadata entry point with no cache
        // in front of it: an offline-sync drain puts a burst of callers on the
        // same group at once, and each would otherwise send its own query. WA
        // Web never gets there, since its `queryGroup` runs through a job queue
        // with `maxConcurrency: 1`; ours is called directly, so the
        // deduplication has to live here.
        // A leader that produced nothing has answered for nobody, so its waiters
        // try again — but by re-entering the registry, never by querying around
        // it. An escape hatch here would let a run of failures release several
        // waiters at once, which is this fix in reverse and lands hardest
        // against the `rate-overlimit` that motivated it.
        //
        // Unbounded on purpose, and it terminates: each turn either makes this
        // caller the leader, or waits on one that will finish. Only a leader
        // queries, so however long a run of failures lasts, the wire carries one
        // query for this group at a time.
        loop {
            match self.client.group_metadata_inflight.claim(jid) {
                MetadataClaim::Leader(lease) => {
                    let queried = self.query_metadata_uncoalesced(jid).await;
                    if !lease.close() {
                        return queried.map(|metadata| project(Cow::Owned(metadata)));
                    }
                    match queried {
                        Ok(metadata) => {
                            // A caller reading just the announcement flag can
                            // borrow the shared answer without cloning a roster.
                            let result = project(Cow::Borrowed(&metadata));
                            lease.publish(FlightOutcome::Answered(Box::new(metadata)));
                            return Ok(result);
                        }
                        // Every completed outcome is passed on, failures
                        // included: the leader asked and got an answer, even
                        // when the answer is that it did not work. An empty
                        // flight is reserved for a leader that never got that
                        // far — cancelled or panicking — where nobody has asked
                        // yet and a waiter is right to take a turn.
                        Err(error) => {
                            let outcome = match server_refusal(&error) {
                                Some(refusal) => FlightOutcome::Refused(refusal),
                                None => FlightOutcome::Failed {
                                    kind: FailureKind::of(&error),
                                    message: error.to_string(),
                                },
                            };
                            lease.publish(outcome);
                            return Err(error);
                        }
                    }
                }
                MetadataClaim::Joined(flight) => match flight.wait().await.as_deref() {
                    // Derived here, with no lock held.
                    Some(FlightOutcome::Answered(metadata)) => {
                        return Ok(project(Cow::Borrowed(metadata)));
                    }
                    // The server just told us to stop asking. Querying again
                    // inside the cooldown it asked for is what produced the
                    // refusal in the first place, and the error is rebuilt whole
                    // so a caller can read its `backoff` as the leader could.
                    Some(FlightOutcome::Refused(refusal)) => {
                        return Err(refusal.clone().into_error());
                    }
                    Some(FlightOutcome::Failed { kind, message }) => {
                        return Err(kind.into_error(message));
                    }
                    None => {}
                },
            }
        }
    }

    /// The query itself, with no coalescing. Only a leader reaches it.
    ///
    /// Protocol data only: no LID/PN backfill. Call
    /// [`Groups::resolve_participant_addresses`] after this returns when
    /// PN-keyed display data is needed.
    pub(crate) async fn query_metadata_uncoalesced(
        &self,
        jid: &Jid,
    ) -> Result<GroupMetadata, GroupError> {
        // No phash is sent, so the server always returns the full group.
        match self.client.execute(GroupQueryIq::new(jid)).await? {
            GroupMetadataOutcome::Full(group) => Ok(GroupMetadata::from(*group)),
            GroupMetadataOutcome::NotModified => Err(GroupError::InvalidRequest(
                "group query returned not-modified without a phash".into(),
            )),
        }
    }

    /// Opt-in enrichment of [`Groups::fetch_metadata`] output: backfills each
    /// LID participant's `phone_number` from the client's LID-PN cache
    /// (`get_lid_pn_entry`, same warm-cache + backend path `create_group`
    /// uses). The server often omits the attribute on `<participant>` nodes of
    /// LID-addressed groups, so consumers keying data by PN would treat current
    /// members as absent without it.
    ///
    /// Kept separate from `fetch_metadata` (rather than a combined
    /// `fetch_metadata_resolved`) so the extra cache/database cost reads at
    /// the callsite. No-op outside LID-addressed groups or when the PN is
    /// already present; unknown mappings leave the participant untouched.
    ///
    /// Prefer calling this over `fetch_metadata` alone when rendering
    /// participant phone numbers; prefer bare `fetch_metadata` when only
    /// protocol data (subject, roles, settings) is needed.
    pub async fn resolve_participant_addresses(&self, meta: &mut GroupMetadata) {
        self.fill_participant_pns(meta).await;
    }

    pub async fn create_group(
        &self,
        mut options: GroupCreateOptions,
    ) -> Result<CreateGroupResult, GroupError> {
        // Resolve phone numbers for LID participants that don't have one
        let mut resolved_participants = Vec::with_capacity(options.participants.len());

        for participant in options.participants {
            let resolved = if participant.jid.is_lid() && participant.phone_number.is_none() {
                let entry = self
                    .client
                    .get_lid_pn_entry(&participant.jid)
                    .await
                    .map_err(|e| GroupError::Internal(Box::new(e)))?
                    .ok_or_else(|| {
                        GroupError::InvalidRequest(format!(
                            "missing phone number mapping for LID {}",
                            participant.jid
                        ))
                    })?;
                participant.with_phone_number(Jid::pn(&*entry.phone_number))
            } else {
                participant
            };
            resolved_participants.push(resolved);
        }

        options.participants = normalize_participants(&resolved_participants);

        if self
            .client
            .ab_props()
            .is_enabled(wacore::iq::abprops::web::PRIVACY_TOKEN_SENDING_ON_GROUP_CREATE)
            .await
        {
            self.attach_tokens_to_participants(&mut options.participants)
                .await;
        }

        let group = self.client.execute(GroupCreateIq::new(options)).await?;

        Ok(CreateGroupResult {
            metadata: GroupMetadata::from(group),
        })
    }

    pub async fn set_subject(
        &self,
        jid: impl Into<Jid>,
        subject: GroupSubject,
    ) -> Result<(), GroupError> {
        let jid = &jid.into();
        Ok(self
            .client
            .execute(SetGroupSubjectIq::new(jid, subject))
            .await?)
    }

    /// Set or delete a group's description.
    ///
    /// Pass `None` as the description to delete it. `prev` names the
    /// description this update replaces; the server accepts the change only
    /// when that token matches the group's current description, so a group that
    /// already has one cannot be updated without it. With
    /// [`PreviousDescription::Resolve`] the token is read from the server first,
    /// which costs one extra query but is always current; a caller holding
    /// fresh [`GroupMetadata::description_id`] can pass it directly instead.
    ///
    /// Returns [`GroupError::DescriptionConflict`] when the group's description
    /// changed between the read and this update.
    pub async fn set_description(
        &self,
        jid: impl Into<Jid>,
        description: Option<GroupDescription>,
        prev: PreviousDescription<'_>,
    ) -> Result<(), GroupError> {
        let jid = &jid.into();
        let prev: Option<Cow<'_, str>> = match prev {
            PreviousDescription::Absent => None,
            PreviousDescription::Id(id) => Some(Cow::Borrowed(id)),
            // Resolution runs first so a failed read never sends an update
            // carrying a token the server would reject or, worse, accept
            // against a description the caller never saw.
            PreviousDescription::Resolve => self.query_description_id(jid).await?.map(Cow::Owned),
        };

        self.client
            .execute(SetGroupDescriptionIq::new(
                jid,
                description,
                prev.as_deref(),
            ))
            .await
            .map_err(|err| match err {
                IqError::ServerError {
                    code: CONFLICT_STATUS_CODE,
                    ..
                } => GroupError::DescriptionConflict,
                other => other.into(),
            })
    }

    /// Read just the group's current description id from the server.
    ///
    /// Deliberately not served from the group cache: that snapshot is the slim
    /// send-path view, and its refresh is conditional on the participant phash,
    /// so it can be current for participants while the description behind it
    /// has already moved. For the same reason the query carries no phash, which
    /// makes the server answer with the whole group; on a large community that
    /// is a full participant list downloaded for one attribute. The protocol
    /// offers no narrower read, so the cost is the price of a correct token.
    async fn query_description_id(&self, jid: &Jid) -> Result<Option<String>, GroupError> {
        match self.client.execute(GroupQueryIq::new(jid)).await? {
            GroupMetadataOutcome::Full(group) => Ok(group.description_id),
            GroupMetadataOutcome::NotModified => Err(GroupError::InvalidRequest(
                "group query returned not-modified without a phash".into(),
            )),
        }
    }

    pub async fn leave(&self, jid: impl Into<Jid>) -> Result<(), GroupError> {
        let jid = &jid.into();
        self.client.execute(LeaveGroupIq::new(jid)).await?;
        self.client
            .lock_group_metadata(jid)
            .await
            .invalidate()
            .await;
        Ok(())
    }

    pub async fn add_participants(
        &self,
        jid: impl Into<Jid>,
        participants: &[Jid],
    ) -> Result<Vec<ParticipantChangeResponse>, GroupError> {
        let jid = &jid.into();
        let iq = if self
            .client
            .ab_props()
            .is_enabled(wacore::iq::abprops::web::PRIVACY_TOKEN_SENDING_ON_GROUP_PARTICIPANT_ADD)
            .await
        {
            let options = self.resolve_participant_tokens(participants).await;
            AddParticipantsIq::with_options(jid, options)
        } else {
            AddParticipantsIq::new(jid, participants)
        };

        let result = self.client.execute(iq).await?;
        if result.iter().any(|r| r.is_ok()) {
            let metadata = self
                .client
                .lock_group_membership_change(jid, None, true)
                .await;
            match metadata.current_or_persisted().await {
                Ok(Some(mut loaded)) => {
                    // The response parser accepts any parseable JID namespace and
                    // `add_participants` trusts its pairs, so a snapshot whose mode
                    // predates a namespace migration would patch into a mixed
                    // roster and publish it as authoritative. Drop it instead and
                    // let the next routing read fetch the current mode.
                    let accepted_match_mode = result.iter().filter(|r| r.is_ok()).all(|r| {
                        match loaded.info().addressing_mode {
                            AddressingMode::Pn => r.jid.server.is_pn_family(),
                            AddressingMode::Lid => {
                                r.jid.server.is_lid_family()
                                    && r.phone_number
                                        .as_ref()
                                        .is_none_or(|pn| pn.server.is_pn_family())
                            }
                        }
                    });
                    if accepted_match_mode {
                        loaded.info_mut().add_participants(
                            result
                                .iter()
                                .filter(|r| r.is_ok())
                                .map(|r| (&r.jid, r.phone_number.as_ref())),
                        );
                        metadata.publish_patch(loaded).await;
                    } else {
                        log::warn!(
                            "Skipping in-place addition for {}: accepted participants \
                             do not match the cached addressing mode",
                            jid.observe()
                        );
                        metadata.invalidate().await;
                    }
                }
                Ok(None) => {
                    log::debug!(
                        target: "Client/Group",
                        "Group metadata not cached or persisted for {}: skipping in-place addition",
                        jid.observe()
                    );
                }
                Err(_) => {
                    log::warn!(
                        "Failed to read group metadata for addition to {}: \
                         invalidating the snapshot",
                        jid.observe()
                    );
                    metadata.invalidate().await;
                }
            }
        }
        Ok(result)
    }

    async fn group_history_metadata_and_props(
        &self,
        jid: &Jid,
        gate: super::group_history::HistoryShareGate,
    ) -> Result<
        (
            GroupMetadata,
            wacore::store::ab_props::AbPropsSnapshot,
            wacore::iq::props::GroupPropsResponse,
        ),
        GroupHistorySkipReason,
    > {
        // A pre-add query may still be in flight; joining it could hide the
        // just-added members. This privacy-sensitive read must start after add.
        let mut metadata = self
            .query_metadata_uncoalesced(jid)
            .await
            .map_err(|error| {
                log::warn!("Could not verify group history sharing metadata: {error}");
                GroupHistorySkipReason::GroupMetadataUnavailable
            })?;
        self.fill_participant_pns_with_freshness(&mut metadata, true)
            .await;
        if metadata.has_capi || metadata.is_parent_group {
            return Err(GroupHistorySkipReason::UnsupportedGroup);
        }
        if gate == super::group_history::HistoryShareGate::DirectAdd && !metadata.has_group_history
        {
            return Err(GroupHistorySkipReason::SharingDisabled);
        }

        let device_snapshot = self.client.persistence_manager.get_device_snapshot();
        let own_participant = metadata.participants.iter().find(|member| {
            device_snapshot
                .pn
                .as_ref()
                .is_some_and(|jid| group_participant_matches_jid(member, jid))
                || device_snapshot
                    .lid
                    .as_ref()
                    .is_some_and(|jid| group_participant_matches_jid(member, jid))
        });
        let Some(own_participant) = own_participant else {
            return Err(GroupHistorySkipReason::SenderNotAuthorized);
        };
        let can_share = match gate {
            super::group_history::HistoryShareGate::DirectAdd => can_current_user_share_history(
                own_participant.participant_type,
                metadata.member_share_history_mode,
            ),
            super::group_history::HistoryShareGate::PostJoin => {
                // Same flag precedence as hierarchy normalization, without
                // requiring a linked parent: the announcement rule keys off
                // the default-subgroup marker itself.
                let subgroup = if metadata.is_default_sub_group {
                    SubgroupKind::Announcement
                } else if metadata.is_general_chat {
                    SubgroupKind::General
                } else {
                    SubgroupKind::Regular
                };
                can_current_user_share_post_join_history(
                    own_participant.participant_type,
                    subgroup,
                    metadata.member_share_history_mode,
                )
            }
        };
        if !can_share {
            return Err(GroupHistorySkipReason::SenderNotAuthorized);
        }

        let group_props = self
            .client
            .execute(GroupPropsSpec::new(jid))
            .await
            .map_err(|error| {
                log::warn!("Could not verify group history AB properties: {error}");
                GroupHistorySkipReason::GroupPropsUnavailable
            })?;
        let account_props = self.client.ab_props().snapshot().await;
        Ok((metadata, account_props, group_props))
    }

    pub(crate) async fn group_history_context(
        &self,
        jid: &Jid,
    ) -> Result<(GroupMetadata, GroupHistoryLimits), GroupHistorySkipReason> {
        let (metadata, account_props, group_props) = self
            .group_history_metadata_and_props(
                jid,
                super::group_history::HistoryShareGate::DirectAdd,
            )
            .await?;
        let limits = resolve_group_history_limits(&account_props, &group_props)
            .map_err(group_history_policy_skip_reason)?;
        Ok((metadata, limits))
    }

    pub(crate) async fn group_history_post_join_context(
        &self,
        jid: &Jid,
    ) -> Result<(GroupMetadata, GroupHistoryPostJoinLimits), GroupHistorySkipReason> {
        let (metadata, account_props, group_props) = self
            .group_history_metadata_and_props(jid, super::group_history::HistoryShareGate::PostJoin)
            .await?;
        let limits = resolve_group_history_post_join_limits(&account_props, &group_props)
            .map_err(group_history_policy_skip_reason)?;
        Ok((metadata, limits))
    }

    #[inline(never)]
    pub(crate) fn group_history_send_context<'s>(
        &'s self,
        jid: &'s Jid,
        kind: GroupHistoryShareKind,
    ) -> wacore::runtime::BoxFuture<'s, Result<GroupHistorySendContext, GroupHistorySkipReason>>
    {
        Box::pin(async move {
            let gate = match kind {
                GroupHistoryShareKind::DirectAdd => {
                    super::group_history::HistoryShareGate::DirectAdd
                }
                GroupHistoryShareKind::PostJoin { .. } => {
                    super::group_history::HistoryShareGate::PostJoin
                }
            };
            let (metadata, account_props, group_props) =
                self.group_history_metadata_and_props(jid, gate).await?;
            let (limits, post_join_window) = match kind {
                GroupHistoryShareKind::DirectAdd => (
                    resolve_group_history_limits(&account_props, &group_props)
                        .map_err(group_history_policy_skip_reason)?,
                    None,
                ),
                GroupHistoryShareKind::PostJoin { newest_timestamp } => {
                    let post_join =
                        resolve_group_history_post_join_limits(&account_props, &group_props)
                            .map_err(group_history_policy_skip_reason)?;
                    (
                        post_join.limits,
                        Some((post_join.new_user_threshold_seconds, newest_timestamp)),
                    )
                }
            };
            Ok(GroupHistorySendContext {
                metadata,
                limits,
                post_join_window,
            })
        })
    }

    /// Add group members and optionally share consumer-supplied recent
    /// history with the opted-in receivers: prepare, then deliver. The
    /// combined future keeps the established [`GroupHistoryAddResult`]
    /// contract; callers that need cancellation recovery should use
    /// [`Groups::prepare_group_history_share`] plus
    /// [`Groups::deliver_prepared_history_share`] directly, where a dropped
    /// future never destroys the prepared share needed to resume.
    pub async fn add_participants_with_history(
        &self,
        jid: impl Into<Jid>,
        participants: &[Jid],
        opted_in_receivers: &[Jid],
        history_messages: &[wa::WebMessageInfo],
    ) -> Result<GroupHistoryAddResult, GroupError> {
        let prepared = match self
            .prepare_group_history_share(jid, participants, opted_in_receivers, history_messages)
            .await?
        {
            HistorySharePreparation::Ready(prepared) => prepared,
            HistorySharePreparation::Settled(result) => return Ok(result),
        };
        let participants = prepared.participants.clone();
        let history_share = self.deliver_prepared_history_share(&prepared).await;
        Ok(GroupHistoryAddResult {
            participants,
            history_share,
        })
    }

    /// Prepare a history share without delivering it: adds the members,
    /// selects the consumer-supplied messages under the current policy,
    /// compresses and uploads the bundle, and returns a
    /// [`PreparedGroupHistoryShare`] that survives cancellation of any
    /// future. Drive it with [`Groups::deliver_prepared_history_share`]
    /// (which rechecks current policy before publishing) or, after an
    /// upload failure, with [`Groups::retry_group_history`].
    ///
    /// The existing [`Groups::add_participants`] API remains the simple path.
    /// This method does not access the caller's history storage. It filters
    /// the supplied protobuf messages by group, effective account/group AB-prop
    /// window, and message-count limit. Only acknowledged plain text is
    /// eligible. The bundle is pairwise-encrypted only to opted-in successful
    /// additions and own devices; the notice goes to the whole group.
    ///
    /// Authorization uncertainty skips history sharing but does not undo an
    /// otherwise successful add. A notice is sent only after a correlated
    /// bundle ACK and complete pairwise device fanout.
    /// Both bundle and notice publication recheck current account/group policy
    /// and sender permission after send preparation.
    ///
    /// Pass the members to add in `participants`, the subset who consented to
    /// history sharing in `opted_in_receivers`, and messages from your storage
    /// in `history_messages`. An empty opt-in list performs only the add.
    /// Messages need a nonempty ID, this group's remote JID, an ACKed plain-text
    /// payload, and a timestamp within the effective window. Other payload
    /// types (including older bundles) and unverified status are omitted.
    /// All records with ephemeral metadata are excluded, even before expiry,
    /// because immutable retries cannot revoke content from the uploaded bundle.
    /// Each selected record retains only its message key, plain-text payload,
    /// timestamp, acknowledged status, and participant. The payload may retain
    /// `message_context_info.message_secret`. The context's
    /// `reporting_token_version` is accepted but stripped; other context and
    /// nested content make the record ineligible. Account-local outer metadata,
    /// including stars, labels, receipts, message secrets, and addons, is omitted.
    /// Duplicate IDs share one dedup slot bounded by the count limit: the
    /// first eligible record wins while it is retained, and a later duplicate
    /// of an evicted ID is admitted as new. The newest eligible messages are
    /// kept up to the count limit; later input records win ties in timestamp.
    ///
    /// Inspect `participants` and `history_share` in the result separately.
    /// See [`GroupHistoryShareOutcome`] for ACK and fanout semantics, and pass
    /// any returned retry token to [`Groups::retry_group_history`] rather
    /// than repeating the add. This API covers direct additions only, not invite,
    /// QR, or post-join sharing. Live interoperability has not been verified.
    ///
    /// Cancelling this future can still leave members added without
    /// returning the prepared share; the add itself is one server round
    /// trip, so resume by preparing again is not possible for already-added
    /// members — but once `Ready` is returned, no cancellation can take
    /// recovery away from the caller again.
    pub async fn prepare_group_history_share(
        &self,
        jid: impl Into<Jid>,
        participants: &[Jid],
        opted_in_receivers: &[Jid],
        history_messages: &[wa::WebMessageInfo],
    ) -> Result<HistorySharePreparation, GroupError> {
        let jid = jid.into();
        let participant_results = self.add_participants(jid.clone(), participants).await?;
        if opted_in_receivers.is_empty() {
            return Ok(HistorySharePreparation::Settled(GroupHistoryAddResult {
                participants: participant_results,
                history_share: GroupHistoryShareOutcome::NotRequested,
            }));
        }

        let (metadata, limits) = match self.group_history_context(&jid).await {
            Ok(context) => context,
            Err(reason) => {
                return Ok(HistorySharePreparation::Settled(GroupHistoryAddResult {
                    participants: participant_results,
                    history_share: GroupHistoryShareOutcome::Skipped(reason),
                }));
            }
        };

        let (added_members, history_members) = select_group_history_recipients(
            &metadata.participants,
            &participant_results,
            opted_in_receivers,
        );
        if history_members.is_empty() {
            return Ok(HistorySharePreparation::Settled(GroupHistoryAddResult {
                participants: participant_results,
                history_share: GroupHistoryShareOutcome::Skipped(
                    GroupHistorySkipReason::NoOptedInSuccessfulRecipients,
                ),
            }));
        }

        let now = self.client.runtime.wall_time_secs_u64();
        let Some(selected) = select_group_history_messages(&jid, history_messages, now, limits)
        else {
            return Ok(HistorySharePreparation::Settled(GroupHistoryAddResult {
                participants: participant_results,
                history_share: GroupHistoryShareOutcome::Skipped(
                    GroupHistorySkipReason::NoEligibleMessages,
                ),
            }));
        };
        let message_count = selected.messages.len();
        let history_receivers: Vec<Jid> = history_members
            .iter()
            .map(|member| member.jid.to_non_ad())
            .collect();
        let non_history_receivers: Vec<String> = added_members
            .iter()
            .filter(|member| {
                !history_receivers
                    .iter()
                    .any(|receiver| group_participant_matches_jid(member, receiver))
            })
            .map(|member| member.jid.to_non_ad().to_string())
            .collect();
        let history_metadata = {
            let mut proto = wa::message::MessageHistoryMetadata::default();
            proto.history_receivers = history_receivers.iter().map(ToString::to_string).collect();
            proto.oldest_message_timestamp_in_window =
                Some(now.saturating_sub(limits.time_window_seconds) as i64);
            proto.message_count = Some(selected.messages.len() as i64);
            proto.non_history_receivers = non_history_receivers;
            proto.oldest_message_timestamp_in_bundle = Some(selected.oldest_timestamp as i64);
            proto
        };

        let messages = selected.messages;
        let compressed = wacore::runtime::blocking(&*self.client.runtime, move || {
            compress_group_history(messages)
        })
        .await;
        let compressed = match compressed {
            Ok(compressed) => compressed,
            Err(error) => {
                return Ok(HistorySharePreparation::Settled(GroupHistoryAddResult {
                    participants: participant_results,
                    history_share: GroupHistoryShareOutcome::PreparationFailed {
                        error: error.to_string(),
                    },
                }));
            }
        };
        let notice_message = Arc::new({
            let mut proto = wa::Message::default();
            proto.message_history_notice = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::MessageHistoryNotice::default();
                proto.message_history_metadata =
                    waproto::protobuf::MessageField::some(history_metadata);
                proto
            });
            proto
        });
        let bundle_message_id = self
            .client
            .generate_message_id_at(self.client.runtime.wall_time_secs_u64());
        let notice_message_id = self
            .client
            .generate_message_id_at(self.client.runtime.wall_time_secs_u64());
        let device_snapshot = self.client.persistence_manager.get_device_snapshot();
        let owner_pn = device_snapshot.pn.as_ref().map(Jid::to_non_ad);
        let owner_lid = device_snapshot.lid.as_ref().map(Jid::to_non_ad);
        let retry_payload = compressed.clone();
        let upload = match self
            .client
            .upload(
                compressed,
                MediaType::GroupHistory,
                crate::upload::UploadOptions::default(),
            )
            .await
        {
            Ok(upload) => upload,
            Err(error) => {
                return Ok(HistorySharePreparation::Settled(GroupHistoryAddResult {
                    participants: participant_results,
                    history_share: GroupHistoryShareOutcome::UploadFailed {
                        error: error.to_string(),
                        retry: GroupHistoryRetryToken::new(
                            jid,
                            history_receivers,
                            GroupHistoryPayload::Upload(Arc::new(retry_payload)),
                            notice_message,
                            bundle_message_id,
                            notice_message_id,
                            message_count,
                        )
                        .with_context(
                            GroupHistoryShareKind::DirectAdd,
                            owner_pn,
                            owner_lid,
                        ),
                    },
                }));
            }
        };
        drop(retry_payload);

        let (current_metadata, current_limits) = match self.group_history_context(&jid).await {
            Ok(context) => context,
            Err(reason) => {
                return Ok(HistorySharePreparation::Settled(GroupHistoryAddResult {
                    participants: participant_results,
                    history_share: GroupHistoryShareOutcome::Skipped(reason),
                }));
            }
        };
        if history_receivers.iter().any(|recipient| {
            !current_metadata.participants.iter().any(|member| {
                group_participant_matches_jid(member, recipient)
                    && member
                        .details
                        .as_ref()
                        .is_none_or(|details| details.group_history_sent != Some(true))
            })
        }) {
            return Ok(HistorySharePreparation::Settled(GroupHistoryAddResult {
                participants: participant_results,
                history_share: GroupHistoryShareOutcome::Skipped(
                    GroupHistorySkipReason::NoOptedInSuccessfulRecipients,
                ),
            }));
        }
        if message_count > current_limits.max_messages
            || selected.oldest_timestamp
                < self
                    .client
                    .runtime
                    .wall_time_secs_u64()
                    .saturating_sub(current_limits.time_window_seconds)
        {
            return Ok(HistorySharePreparation::Settled(GroupHistoryAddResult {
                participants: participant_results,
                history_share: GroupHistoryShareOutcome::Skipped(
                    GroupHistorySkipReason::NoEligibleMessages,
                ),
            }));
        }

        Ok(HistorySharePreparation::Ready(PreparedGroupHistoryShare {
            participants: participant_results,
            group: jid,
            recipients: history_receivers,
            upload,
            notice_message,
            bundle_message_id,
            notice_message_id,
            message_count,
            kind: GroupHistoryShareKind::DirectAdd,
            owner_pn,
            owner_lid,
            delivery: Default::default(),
        }))
    }

    /// Share recent group history with existing members who recently joined
    /// (for example by invite link or approved join request): prepare, then
    /// deliver. See [`Groups::prepare_group_history_share_to_members`] for
    /// eligibility and recovery semantics.
    pub async fn share_group_history_with_members(
        &self,
        jid: impl Into<Jid>,
        receivers: &[Jid],
        history_messages: &[wa::WebMessageInfo],
    ) -> Result<GroupHistoryShareOutcome, GroupError> {
        let prepared = match self
            .prepare_group_history_share_to_members(jid, receivers, history_messages)
            .await?
        {
            HistorySharePreparation::Ready(prepared) => prepared,
            HistorySharePreparation::Settled(result) => return Ok(result.history_share),
        };
        Ok(self.deliver_prepared_history_share(&prepared).await)
    }

    /// Prepare a post-join history share for existing members who recently joined
    /// (such as via invite link or approved join request), without adding any
    /// participants.
    ///
    /// Eligibility is verified strictly from server-authoritative group
    /// metadata (`join_time` present, positive, not in the future, within
    /// `group_history_new_user_threshold_secs`, and `group_history_sent != Some(true)`),
    /// post-join AB properties (`group_history_send_after_join` or
    /// `group_history_send_after_join_group_level`), and sender permissions.
    /// Current membership alone is never sufficient. Drive the returned
    /// [`PreparedGroupHistoryShare`] with [`Groups::deliver_prepared_history_share`]
    /// or resume an upload failure with [`Groups::retry_group_history`].
    pub async fn prepare_group_history_share_to_members(
        &self,
        jid: impl Into<Jid>,
        receivers: &[Jid],
        history_messages: &[wa::WebMessageInfo],
    ) -> Result<HistorySharePreparation, GroupError> {
        let jid = jid.into();
        let settled = |history_share| {
            Ok(HistorySharePreparation::Settled(GroupHistoryAddResult {
                participants: Vec::new(),
                history_share,
            }))
        };
        if receivers.is_empty() {
            return settled(GroupHistoryShareOutcome::NotRequested);
        }

        let (metadata, post_join_limits) = match self.group_history_post_join_context(&jid).await {
            Ok(context) => context,
            Err(reason) => return settled(GroupHistoryShareOutcome::Skipped(reason)),
        };

        let mut expanded_receivers = Vec::new();
        for receiver in receivers {
            if !metadata
                .participants
                .iter()
                .any(|member| group_participant_matches_jid(member, receiver))
                && let Some(alias) = self.client.known_history_recipient_alias(receiver).await
            {
                if expanded_receivers.is_empty() {
                    expanded_receivers.extend_from_slice(receivers);
                }
                expanded_receivers.push(alias);
            }
        }
        let receivers = if expanded_receivers.is_empty() {
            receivers
        } else {
            &expanded_receivers
        };
        let device_snapshot = self.client.persistence_manager.get_device_snapshot();
        let owner_pn = device_snapshot.pn.as_ref().map(Jid::to_non_ad);
        let owner_lid = device_snapshot.lid.as_ref().map(Jid::to_non_ad);
        let now = self.client.runtime.wall_time_secs_u64();

        let Some((history_members, target_join_time)) = select_post_join_history_recipients(
            &metadata.participants,
            receivers,
            owner_pn.as_ref(),
            owner_lid.as_ref(),
            now,
            post_join_limits.new_user_threshold_seconds,
        ) else {
            return settled(GroupHistoryShareOutcome::Skipped(
                GroupHistorySkipReason::NoOptedInSuccessfulRecipients,
            ));
        };

        let Some(selected) = select_group_history_messages_before(
            &jid,
            history_messages,
            now,
            target_join_time,
            post_join_limits.limits,
        ) else {
            return settled(GroupHistoryShareOutcome::Skipped(
                GroupHistorySkipReason::NoEligibleMessages,
            ));
        };

        let kind = GroupHistoryShareKind::PostJoin {
            newest_timestamp: selected.newest_timestamp,
        };
        let message_count = selected.messages.len();
        let history_receivers: Vec<Jid> = history_members
            .iter()
            .map(|member| member.jid.to_non_ad())
            .collect();
        let history_metadata = {
            let mut proto = wa::message::MessageHistoryMetadata::default();
            proto.history_receivers = history_receivers.iter().map(ToString::to_string).collect();
            proto.oldest_message_timestamp_in_window =
                Some(now.saturating_sub(post_join_limits.limits.time_window_seconds) as i64);
            proto.message_count = Some(selected.messages.len() as i64);
            proto.oldest_message_timestamp_in_bundle = Some(selected.oldest_timestamp as i64);
            proto
        };

        let messages = selected.messages;
        let compressed = match wacore::runtime::blocking(&*self.client.runtime, move || {
            compress_group_history(messages)
        })
        .await
        {
            Ok(compressed) => compressed,
            Err(error) => {
                return settled(GroupHistoryShareOutcome::PreparationFailed {
                    error: error.to_string(),
                });
            }
        };

        let notice_message = Arc::new({
            let mut proto = wa::Message::default();
            proto.message_history_notice = waproto::protobuf::MessageField::some({
                let mut proto = wa::message::MessageHistoryNotice::default();
                proto.message_history_metadata =
                    waproto::protobuf::MessageField::some(history_metadata);
                proto
            });
            proto
        });
        let bundle_message_id = self
            .client
            .generate_message_id_at(self.client.runtime.wall_time_secs_u64());
        let notice_message_id = self
            .client
            .generate_message_id_at(self.client.runtime.wall_time_secs_u64());
        let retry_payload = compressed.clone();
        let upload = match self
            .client
            .upload(
                compressed,
                MediaType::GroupHistory,
                crate::upload::UploadOptions::default(),
            )
            .await
        {
            Ok(upload) => upload,
            Err(error) => {
                return settled(GroupHistoryShareOutcome::UploadFailed {
                    error: error.to_string(),
                    retry: GroupHistoryRetryToken::new(
                        jid,
                        history_receivers,
                        GroupHistoryPayload::Upload(Arc::new(retry_payload)),
                        notice_message,
                        bundle_message_id,
                        notice_message_id,
                        message_count,
                    )
                    .with_context(kind, owner_pn, owner_lid),
                });
            }
        };
        drop(retry_payload);

        let (current_metadata, current_post_join_limits) =
            match self.group_history_post_join_context(&jid).await {
                Ok(context) => context,
                Err(reason) => return settled(GroupHistoryShareOutcome::Skipped(reason)),
            };
        let current_now = self.client.runtime.wall_time_secs_u64();
        let current_device = self.client.persistence_manager.get_device_snapshot();
        if !account_matches_owner(&current_device, owner_pn.as_ref(), owner_lid.as_ref()) {
            return settled(GroupHistoryShareOutcome::Skipped(
                GroupHistorySkipReason::SenderNotAuthorized,
            ));
        }
        if !group_history_post_join_audience_is_current(
            &current_metadata.participants,
            &history_receivers,
            current_device.pn.as_ref(),
            current_device.lid.as_ref(),
            current_now,
            current_post_join_limits.new_user_threshold_seconds,
            selected.newest_timestamp,
        ) {
            return settled(GroupHistoryShareOutcome::Skipped(
                GroupHistorySkipReason::NoOptedInSuccessfulRecipients,
            ));
        }
        if message_count > current_post_join_limits.limits.max_messages
            || selected.oldest_timestamp
                < current_now.saturating_sub(current_post_join_limits.limits.time_window_seconds)
        {
            return settled(GroupHistoryShareOutcome::Skipped(
                GroupHistorySkipReason::NoEligibleMessages,
            ));
        }

        Ok(HistorySharePreparation::Ready(PreparedGroupHistoryShare {
            participants: Vec::new(),
            group: jid,
            recipients: history_receivers,
            upload,
            notice_message,
            bundle_message_id,
            notice_message_id,
            message_count,
            kind,
            owner_pn,
            owner_lid,
            delivery: Default::default(),
        }))
    }

    /// Deliver a [`PreparedGroupHistoryShare`]: recheck current
    /// account/group policy, sender permission, recipient membership and
    /// count/age limits, then drive the shared bundle→notice state machine
    /// (correlated bundle ACK and complete fanout before the group-wide
    /// notice). Takes the prepared share by reference, so cancelling this
    /// future keeps recovery in the caller's hands: drive it again, or hand
    /// an upload-failure token to [`Groups::retry_group_history`].
    pub async fn deliver_prepared_history_share(
        &self,
        prepared: &PreparedGroupHistoryShare,
    ) -> GroupHistoryShareOutcome {
        let Some(history_metadata) = prepared
            .notice_message
            .message_history_notice
            .as_option()
            .and_then(|notice| notice.message_history_metadata.as_option())
        else {
            return GroupHistoryShareOutcome::Skipped(GroupHistorySkipReason::NoEligibleMessages);
        };
        let bundle_message = Arc::new(group_history_bundle_message(
            &prepared.upload,
            history_metadata,
        ));
        let retry = GroupHistoryRetryToken {
            group: prepared.group.clone(),
            recipients: prepared.recipients.clone(),
            payload: GroupHistoryPayload::Bundle(bundle_message),
            notice_message: Arc::clone(&prepared.notice_message),
            bundle_message_id: prepared.bundle_message_id.clone(),
            notice_message_id: prepared.notice_message_id.clone(),
            message_count: prepared.message_count,
            kind: prepared.kind,
            owner_pn: prepared.owner_pn.clone(),
            owner_lid: prepared.owner_lid.clone(),
            delivery: Arc::clone(&prepared.delivery),
        };
        self.retry_group_history(&retry).await
    }

    /// Resume a failed upload or an indeterminate or partially delivered share
    /// using its [`GroupHistoryRetryToken`], without adding members again.
    /// See the token's documentation for the retained content and audience.
    /// Bundle retries keep the notice behind a new correlated bundle ACK;
    /// notice retries never retransmit the bundle.
    /// Current account/group policy and sender permission follow the publication
    /// checks documented on [`Groups::add_participants_with_history`], with an
    /// additional check before retry preparation.
    /// Bundle publication also rechecks that every retained recipient is still
    /// a member of the group.
    /// A retained bundle must still fit the current count and time-window
    /// limits, otherwise the retry returns `Skipped(NoEligibleMessages)`.
    /// Notice-only retries do not revalidate the bundle's count or age.
    /// Shared bundle→notice delivery state machine. The initial send and
    /// `retry_group_history` both drive delivery through here after their
    /// own authorization checks, so ACK semantics stay identical: the notice
    /// goes out only after a correlated bundle ACK with complete pairwise
    /// fanout, and every indeterminate or partial outcome retains the same
    /// message IDs and audience for a later retry.
    async fn drive_group_history_delivery(
        &self,
        group: &Jid,
        retry: &GroupHistoryRetryToken,
        limits: GroupHistoryLimits,
        delivery: &mut GroupHistoryDelivery,
    ) -> GroupHistoryShareOutcome {
        loop {
            let notice_stage = delivery.stage == GroupHistoryDeliveryStage::Notice;
            if !notice_stage
                && !retry.fits_current_limits(limits, self.client.runtime.wall_time_secs_u64())
            {
                return GroupHistoryShareOutcome::Skipped(
                    GroupHistorySkipReason::NoEligibleMessages,
                );
            }
            let send = if notice_stage {
                self.client
                    .send_group_history_notice(
                        group,
                        &retry.notice_message,
                        &retry.notice_message_id,
                        retry.kind,
                    )
                    .await
            } else if let GroupHistoryPayload::Bundle(bundle) = &retry.payload {
                self.client
                    .send_group_direct_message(
                        group,
                        &retry.recipients,
                        bundle,
                        &retry.bundle_message_id,
                        retry.kind,
                    )
                    .await
            } else {
                return GroupHistoryShareOutcome::Skipped(
                    GroupHistorySkipReason::NoEligibleMessages,
                );
            };
            let send = match send {
                Ok(send) => send,
                Err(error) => {
                    let (may_have_reached_server, error_message) =
                        classify_group_direct_error(error);
                    if may_have_reached_server {
                        log::warn!("Group history send outcome is indeterminate: {error_message}");
                        return if notice_stage {
                            GroupHistoryShareOutcome::NoticeIndeterminate {
                                bundle_message_id: retry.bundle_message_id.clone(),
                                notice_message_id: retry.notice_message_id.clone(),
                                retry: retry.retained_for_retry(),
                            }
                        } else {
                            GroupHistoryShareOutcome::BundleIndeterminate {
                                bundle_message_id: retry.bundle_message_id.clone(),
                                retry: retry.retained_for_retry(),
                            }
                        };
                    }
                    return if notice_stage {
                        GroupHistoryShareOutcome::NoticeNotSent {
                            bundle_message_id: retry.bundle_message_id.clone(),
                            notice_message_id: retry.notice_message_id.clone(),
                            error: error_message,
                            retry: retry.retained_for_retry(),
                        }
                    } else {
                        GroupHistoryShareOutcome::BundleNotSent {
                            bundle_message_id: retry.bundle_message_id.clone(),
                            error: error_message,
                            retry: retry.retained_for_retry(),
                        }
                    };
                }
            };
            match send.acknowledgement {
                crate::send::GroupDirectAcknowledgement::Rejected { error, code } => {
                    return if let Some(ref retry_code) = code
                        && retryable_history_rejection(retry_code)
                    {
                        if notice_stage {
                            GroupHistoryShareOutcome::NoticeRetryableRejection {
                                bundle_message_id: retry.bundle_message_id.clone(),
                                notice_message_id: retry.notice_message_id.clone(),
                                error,
                                code: retry_code.clone(),
                                retry: retry.retained_for_retry(),
                            }
                        } else {
                            GroupHistoryShareOutcome::BundleRetryableRejection {
                                bundle_message_id: retry.bundle_message_id.clone(),
                                error,
                                code: retry_code.clone(),
                                retry: retry.retained_for_retry(),
                            }
                        }
                    } else if notice_stage {
                        GroupHistoryShareOutcome::NoticeRejected {
                            bundle_message_id: retry.bundle_message_id.clone(),
                            notice_message_id: retry.notice_message_id.clone(),
                            error,
                            code,
                        }
                    } else {
                        GroupHistoryShareOutcome::BundleRejected {
                            bundle_message_id: retry.bundle_message_id.clone(),
                            error,
                            code,
                        }
                    };
                }
                crate::send::GroupDirectAcknowledgement::Indeterminate => {
                    return if notice_stage {
                        GroupHistoryShareOutcome::NoticeIndeterminate {
                            bundle_message_id: retry.bundle_message_id.clone(),
                            notice_message_id: retry.notice_message_id.clone(),
                            retry: retry.retained_for_retry(),
                        }
                    } else {
                        GroupHistoryShareOutcome::BundleIndeterminate {
                            bundle_message_id: retry.bundle_message_id.clone(),
                            retry: retry.retained_for_retry(),
                        }
                    };
                }
                crate::send::GroupDirectAcknowledgement::Accepted => {}
            }
            if notice_stage {
                delivery.notice_publication = send.retry_publication;
                delivery.stage = GroupHistoryDeliveryStage::Complete;
                return self.confirm_history_publication(retry, delivery).await;
            }
            let Some(fanout) = send.recipient_fanout else {
                return GroupHistoryShareOutcome::BundleIndeterminate {
                    bundle_message_id: retry.bundle_message_id.clone(),
                    retry: retry.retained_for_retry(),
                };
            };
            if fanout.is_partial() {
                return GroupHistoryShareOutcome::BundlePartialFanout {
                    bundle_message_id: retry.bundle_message_id.clone(),
                    encrypted_devices: fanout.encrypted,
                    addressed_devices: fanout.addressed,
                    retry: retry.retained_for_retry(),
                };
            }
            // Checkpoint the ACK before any await in the notice stage.
            delivery.bundle_publication = send.retry_publication;
            delivery.stage = GroupHistoryDeliveryStage::Notice;
        }
    }

    #[inline(never)]
    fn confirm_history_publication<'s>(
        &'s self,
        retry: &'s GroupHistoryRetryToken,
        delivery: &'s mut GroupHistoryDelivery,
    ) -> wacore::runtime::BoxFuture<'s, GroupHistoryShareOutcome> {
        Box::pin(async move {
            for record in [
                &mut delivery.bundle_publication,
                &mut delivery.notice_publication,
            ] {
                if let Some(publication) = record {
                    if let Err(error) = publication.confirm(self.client).await {
                        return GroupHistoryShareOutcome::RetryRecordsNotStored {
                            error,
                            retry: retry.retained_for_retry(),
                        };
                    }
                    *record = None;
                }
            }
            retry.shared_outcome()
        })
    }

    pub async fn retry_group_history(
        &self,
        retry: &GroupHistoryRetryToken,
    ) -> GroupHistoryShareOutcome {
        let mut delivery = retry.delivery.lock().await;
        let device_snapshot = self.client.persistence_manager.get_device_snapshot();
        if !account_matches_owner(
            &device_snapshot,
            retry.owner_pn.as_ref(),
            retry.owner_lid.as_ref(),
        ) {
            return GroupHistoryShareOutcome::Skipped(GroupHistorySkipReason::SenderNotAuthorized);
        }
        if delivery.stage == GroupHistoryDeliveryStage::Complete {
            return self.confirm_history_publication(retry, &mut delivery).await;
        }

        if !notice_receivers_match(&retry.notice_message, &retry.recipients) {
            return GroupHistoryShareOutcome::Skipped(
                GroupHistorySkipReason::NoOptedInSuccessfulRecipients,
            );
        }
        let GroupHistorySendContext {
            metadata: current_metadata,
            limits,
            post_join_window,
        } = match self
            .group_history_send_context(&retry.group, retry.kind)
            .await
        {
            Ok(context) => context,
            Err(reason) => return GroupHistoryShareOutcome::Skipped(reason),
        };
        let now = self.client.runtime.wall_time_secs_u64();
        let device_snapshot = self.client.persistence_manager.get_device_snapshot();
        if !account_matches_owner(
            &device_snapshot,
            retry.owner_pn.as_ref(),
            retry.owner_lid.as_ref(),
        ) {
            return GroupHistoryShareOutcome::Skipped(GroupHistorySkipReason::SenderNotAuthorized);
        }
        if delivery.stage == GroupHistoryDeliveryStage::Bundle {
            let audience_valid = match post_join_window {
                None => {
                    !retry.recipients.is_empty()
                        && retry.recipients.iter().all(|recipient| {
                            current_metadata.participants.iter().any(|member| {
                                group_participant_matches_jid(member, recipient)
                                    && member.details.as_ref().is_none_or(|details| {
                                        details.group_history_sent != Some(true)
                                    })
                            })
                        })
                }
                Some((threshold, newest_timestamp)) => group_history_post_join_audience_is_current(
                    &current_metadata.participants,
                    &retry.recipients,
                    device_snapshot.pn.as_ref(),
                    device_snapshot.lid.as_ref(),
                    now,
                    threshold,
                    newest_timestamp,
                ),
            };
            if !audience_valid {
                return GroupHistoryShareOutcome::Skipped(
                    GroupHistorySkipReason::NoOptedInSuccessfulRecipients,
                );
            }
            if !retry.fits_current_limits(limits, now) {
                return GroupHistoryShareOutcome::Skipped(
                    GroupHistorySkipReason::NoEligibleMessages,
                );
            }
        }

        let prepared_retry;
        let retry = if delivery.stage == GroupHistoryDeliveryStage::Bundle
            && let Some(compressed) = retry.prepared_upload()
        {
            let bundle = if let Some(bundle) = &delivery.uploaded_bundle {
                Arc::clone(bundle)
            } else {
                let upload = match self
                    .client
                    .upload(
                        compressed.to_vec(),
                        MediaType::GroupHistory,
                        crate::upload::UploadOptions::default(),
                    )
                    .await
                {
                    Ok(upload) => upload,
                    Err(error) => {
                        return GroupHistoryShareOutcome::UploadFailed {
                            error: error.to_string(),
                            retry: retry.clone(),
                        };
                    }
                };
                let Some(metadata) = retry
                    .notice_message
                    .message_history_notice
                    .as_option()
                    .and_then(|notice| notice.message_history_metadata.as_option())
                else {
                    return GroupHistoryShareOutcome::Skipped(
                        GroupHistorySkipReason::NoEligibleMessages,
                    );
                };
                let bundle = Arc::new(group_history_bundle_message(&upload, metadata));
                delivery.uploaded_bundle = Some(Arc::clone(&bundle));
                bundle
            };
            prepared_retry = GroupHistoryRetryToken {
                payload: GroupHistoryPayload::Bundle(bundle),
                ..retry.clone()
            };
            &prepared_retry
        } else {
            retry
        };
        self.drive_group_history_delivery(&retry.group, retry, limits, &mut delivery)
            .await
    }
    pub async fn remove_participants(
        &self,
        jid: impl Into<Jid>,
        participants: &[Jid],
    ) -> Result<Vec<ParticipantChangeResponse>, GroupError> {
        let jid = &jid.into();
        let result = self
            .client
            .execute(RemoveParticipantsIq::new(jid, participants))
            .await?;
        self.apply_participant_removals(jid, &result, ParticipantRemovalScope::Group)
            .await;
        Ok(result)
    }

    async fn apply_participant_removals(
        &self,
        jid: &Jid,
        result: &[ParticipantChangeResponse],
        scope: ParticipantRemovalScope,
    ) {
        let accepted: Vec<&str> = result
            .iter()
            .filter(|r| r.is_ok())
            .map(|r| r.jid.user.as_str())
            .collect();
        if !accepted.is_empty() {
            match scope {
                ParticipantRemovalScope::Group => {
                    let metadata = self
                        .client
                        .lock_group_membership_change(jid, None, true)
                        .await;
                    match metadata.current_or_persisted().await {
                        Ok(Some(mut loaded)) => {
                            loaded.info_mut().remove_participants(&accepted);
                            metadata.publish_patch(loaded).await;
                        }
                        Ok(None) => {
                            log::debug!(
                                target: "Client/Group",
                                "Group metadata not cached or persisted for {}: skipping in-place removal",
                                jid.observe()
                            );
                        }
                        Err(e) => {
                            log::warn!("Failed to read group metadata for removal: {e}");
                            metadata.invalidate().await;
                        }
                    }
                }
                ParticipantRemovalScope::LinkedGroups => {
                    // The response carries no subgroup IDs, and the lean send
                    // cache intentionally stores no hierarchy. Invalidate the
                    // known parent here; the per-subgroup remove notifications
                    // carry the affected JIDs, patch their own cache entries,
                    // and rotate their sender-key chains without evicting
                    // unrelated groups.
                    self.client
                        .lock_group_metadata(jid)
                        .await
                        .invalidate()
                        .await;
                }
            }
            self.client
                .rotate_sender_key_on_participant_remove(jid, &accepted)
                .await;
        }
    }

    /// Remove participants from a parent group and all of its linked groups.
    pub async fn remove_participants_including_linked_groups(
        &self,
        jid: impl Into<Jid>,
        participants: &[Jid],
    ) -> Result<Vec<ParticipantChangeResponse>, GroupError> {
        let jid = &jid.into();
        let result = self
            .client
            .execute(RemoveParticipantsIncludingLinkedGroupsIq::new(
                jid,
                participants,
            ))
            .await?;
        self.apply_participant_removals(jid, &result, ParticipantRemovalScope::LinkedGroups)
            .await;
        Ok(result)
    }

    pub async fn promote_participants(
        &self,
        jid: impl Into<Jid>,
        participants: &[Jid],
    ) -> Result<Vec<ParticipantChangeResponse>, GroupError> {
        let jid = &jid.into();
        Ok(self
            .client
            .execute(PromoteParticipantsIq::new(jid, participants))
            .await?)
    }

    pub async fn demote_participants(
        &self,
        jid: impl Into<Jid>,
        participants: &[Jid],
    ) -> Result<Vec<ParticipantChangeResponse>, GroupError> {
        let jid = &jid.into();
        Ok(self
            .client
            .execute(DemoteParticipantsIq::new(jid, participants))
            .await?)
    }

    pub async fn get_invite_link(
        &self,
        jid: impl Into<Jid>,
        reset: bool,
    ) -> Result<String, GroupError> {
        let jid = &jid.into();
        Ok(self
            .client
            .execute(GetGroupInviteLinkIq::new(jid, reset))
            .await?)
    }

    /// Lock the group so only admins can change group info.
    pub async fn set_locked(&self, jid: impl Into<Jid>, locked: bool) -> Result<(), GroupError> {
        let jid = &jid.into();
        let spec = if locked {
            SetGroupLockedIq::lock(jid)
        } else {
            SetGroupLockedIq::unlock(jid)
        };
        Ok(self.client.execute(spec).await?)
    }

    /// Set announcement mode. When enabled, only admins can send messages.
    pub async fn set_announce(
        &self,
        jid: impl Into<Jid>,
        announce: bool,
    ) -> Result<(), GroupError> {
        let jid = &jid.into();
        let spec = if announce {
            SetGroupAnnouncementIq::announce(jid)
        } else {
            SetGroupAnnouncementIq::unannounce(jid)
        };
        Ok(self.client.execute(spec).await?)
    }

    /// Set ephemeral (disappearing) messages timer on the group.
    ///
    /// Common values: 86400 (24h), 604800 (7d), 7776000 (90d).
    /// Pass 0 to disable.
    pub async fn set_ephemeral(
        &self,
        jid: impl Into<Jid>,
        expiration: u32,
    ) -> Result<(), GroupError> {
        let jid = &jid.into();
        let spec = match std::num::NonZeroU32::new(expiration) {
            Some(exp) => SetGroupEphemeralIq::enable(jid, exp),
            None => SetGroupEphemeralIq::disable(jid),
        };
        Ok(self.client.execute(spec).await?)
    }

    /// Set membership approval mode. When on, new members must be approved by an admin.
    pub async fn set_membership_approval(
        &self,
        jid: impl Into<Jid>,
        mode: MembershipApprovalMode,
    ) -> Result<(), GroupError> {
        let jid = &jid.into();
        Ok(self
            .client
            .execute(SetGroupMembershipApprovalIq::new(jid, mode))
            .await?)
    }

    /// Join a group using an invite code.
    pub async fn join_with_invite_code(&self, code: &str) -> Result<JoinGroupResult, GroupError> {
        let code = extract_invite_code(code)
            .ok_or_else(|| GroupError::InvalidRequest("invalid or empty invite code".into()))?;
        Ok(self.client.execute(AcceptGroupInviteIq::new(code)).await?)
    }

    /// Accept a V4 invite (received as a GroupInviteMessage, not a link).
    pub async fn join_with_invite_v4(
        &self,
        group_jid: impl Into<Jid>,
        code: &str,
        expiration: i64,
        admin_jid: impl Into<Jid>,
    ) -> Result<JoinGroupResult, GroupError> {
        let group_jid = &group_jid.into();
        let admin_jid = &admin_jid.into();
        if expiration > 0 {
            let now = self.client.runtime.wall_time_millis() / 1000;
            if expiration < now {
                return Err(GroupError::InvalidRequest(format!(
                    "V4 invite has expired (expiration={expiration}, now={now})"
                )));
            }
        }
        Ok(self
            .client
            .execute(AcceptGroupInviteV4Iq::new(
                group_jid, code, expiration, admin_jid,
            ))
            .await?)
    }

    /// Get group metadata from an invite code without joining.
    pub async fn get_invite_info(&self, code: &str) -> Result<GroupMetadata, GroupError> {
        let code = extract_invite_code(code)
            .ok_or_else(|| GroupError::InvalidRequest("invalid or empty invite code".into()))?;
        let group = self.client.execute(GetGroupInviteInfoIq::new(code)).await?;
        Ok(GroupMetadata::from(group))
    }

    /// Get pending membership approval requests.
    pub async fn get_membership_requests(
        &self,
        jid: impl Into<Jid>,
    ) -> Result<Vec<MembershipRequest>, GroupError> {
        let jid = &jid.into();
        Ok(self
            .client
            .execute(GetMembershipRequestsIq::new(jid))
            .await?)
    }

    /// Report messages to the group's admins.
    ///
    /// Reports to the group's own admins, not to WhatsApp; the group has to
    /// allow admin reports for the server to accept it. The result is empty on
    /// success and says nothing about which ids were accepted.
    pub async fn report_messages_to_admins(
        &self,
        jid: impl Into<Jid>,
        message_ids: &[String],
    ) -> Result<(), GroupError> {
        let jid = &jid.into();
        Ok(self
            .client
            .execute(ReportGroupMessagesIq::new(jid, message_ids))
            .await?)
    }

    /// Fetch the messages reported to this group's admins.
    pub async fn get_reported_messages(
        &self,
        jid: impl Into<Jid>,
    ) -> Result<ReportedGroupMessages, GroupError> {
        let jid = &jid.into();
        Ok(self
            .client
            .execute(GetReportedGroupMessagesIq::new(jid))
            .await?)
    }

    /// Approve pending membership requests.
    pub async fn approve_membership_requests(
        &self,
        jid: impl Into<Jid>,
        participants: &[Jid],
    ) -> Result<Vec<ParticipantChangeResponse>, GroupError> {
        let jid = &jid.into();
        Ok(self
            .client
            .execute(MembershipRequestActionIq::approve(jid, participants))
            .await?)
    }

    /// Reject pending membership requests.
    pub async fn reject_membership_requests(
        &self,
        jid: impl Into<Jid>,
        participants: &[Jid],
    ) -> Result<Vec<ParticipantChangeResponse>, GroupError> {
        let jid = &jid.into();
        Ok(self
            .client
            .execute(MembershipRequestActionIq::reject(jid, participants))
            .await?)
    }

    /// Set who can add members to the group.
    pub async fn set_member_add_mode(
        &self,
        jid: impl Into<Jid>,
        mode: MemberAddMode,
    ) -> Result<(), GroupError> {
        let jid = &jid.into();
        Ok(self
            .client
            .execute(SetMemberAddModeIq::new(jid, mode))
            .await?)
    }

    /// Restrict or allow frequently-forwarded messages in the group.
    pub async fn set_no_frequently_forwarded(
        &self,
        jid: impl Into<Jid>,
        restrict: bool,
    ) -> Result<(), GroupError> {
        let jid = &jid.into();
        let spec = SetNoFrequentlyForwardedIq::new(jid, restrict)
            .map_err(|error| GroupError::InvalidRequest(error.to_string()))?;
        Ok(self.client.execute(spec).await?)
    }

    /// Enable or disable admin reports in the group.
    pub async fn set_allow_admin_reports(
        &self,
        jid: impl Into<Jid>,
        allow: bool,
    ) -> Result<(), GroupError> {
        let jid = &jid.into();
        let spec = SetAllowAdminReportsIq::new(jid, allow)
            .map_err(|error| GroupError::InvalidRequest(error.to_string()))?;
        Ok(self.client.execute(spec).await?)
    }

    /// Enable or disable group history sharing.
    pub async fn set_group_history(
        &self,
        jid: impl Into<Jid>,
        enabled: bool,
    ) -> Result<(), GroupError> {
        let jid = &jid.into();
        let spec = SetGroupHistoryIq::new(jid, enabled)
            .map_err(|error| GroupError::InvalidRequest(error.to_string()))?;
        Ok(self.client.execute(spec).await?)
    }

    /// Set who can share invite links (via MEX).
    pub async fn set_member_link_mode(
        &self,
        jid: &Jid,
        mode: MemberLinkMode,
    ) -> Result<(), GroupError> {
        let value = match mode {
            MemberLinkMode::AdminLink => "ADMIN_LINK",
            MemberLinkMode::AllMemberLink => "ALL_MEMBER_LINK",
        };
        Ok(self
            .mex_update_group_property(jid, GroupPropertyUpdate::MemberLinkMode(value))
            .await?)
    }

    /// Set who can share message history with new members (via MEX).
    pub async fn set_member_share_history_mode(
        &self,
        jid: &Jid,
        mode: MemberShareHistoryMode,
    ) -> Result<(), GroupError> {
        let value = match mode {
            MemberShareHistoryMode::AdminShare => "ADMIN_SHARE",
            MemberShareHistoryMode::AllMemberShare => "ALL_MEMBER_SHARE",
        };
        Ok(self
            .mex_update_group_property(jid, GroupPropertyUpdate::MemberShareGroupHistoryMode(value))
            .await?)
    }

    /// Enable or disable limit sharing in the group (via MEX).
    pub async fn set_limit_sharing(&self, jid: &Jid, enabled: bool) -> Result<(), GroupError> {
        Ok(self
            .mex_update_group_property(
                jid,
                GroupPropertyUpdate::LimitSharing(LimitSharingUpdate {
                    limit_sharing_enabled: enabled,
                    limit_sharing_trigger: "CHAT_SETTING",
                }),
            )
            .await?)
    }

    /// Cancel pending membership requests (from the requesting user's side).
    pub async fn cancel_membership_requests(
        &self,
        jid: impl Into<Jid>,
        participants: &[Jid],
    ) -> Result<Vec<ParticipantChangeResponse>, GroupError> {
        let jid = &jid.into();
        Ok(self
            .client
            .execute(CancelMembershipRequestsIq::new(jid, participants))
            .await?)
    }

    /// Revoke invitation codes from specific participants (admin operation).
    pub async fn revoke_request_code(
        &self,
        jid: impl Into<Jid>,
        participants: &[Jid],
    ) -> Result<Vec<ParticipantChangeResponse>, GroupError> {
        let jid = &jid.into();
        Ok(self
            .client
            .execute(RevokeRequestCodeIq::new(jid, participants))
            .await?)
    }

    /// Acknowledge a group notification.
    pub async fn acknowledge(&self, jid: impl Into<Jid>) -> Result<(), GroupError> {
        let jid = &jid.into();
        Ok(self.client.execute(AcknowledgeGroupIq::new(jid)).await?)
    }

    /// Batch fetch full, user-facing metadata for multiple groups at once
    /// (max 10,000). Always hits the network; no LID/PN backfill — call
    /// [`Groups::resolve_participant_addresses`] per result when PN-keyed
    /// display data is needed.
    ///
    /// An empty `jids` answers an empty list without a round trip: the wire
    /// request requires at least one `<group>` child (`repeatMin: 1`), so an
    /// empty query would be malformed.
    pub async fn fetch_metadata_batch(
        &self,
        jids: &[Jid],
    ) -> Result<Vec<GroupMetadataResult>, GroupError> {
        if jids.is_empty() {
            return Ok(Vec::new());
        }
        if jids.len() > wacore::iq::groups::BATCH_GROUP_INFO_LIMIT {
            return Err(GroupError::InvalidRequest(format!(
                "fetch_metadata_batch: {} groups exceeds limit of {}",
                jids.len(),
                wacore::iq::groups::BATCH_GROUP_INFO_LIMIT,
            )));
        }
        let raw = self.client.execute(BatchGetGroupInfoIq::new(jids)).await?;
        Ok(raw
            .into_iter()
            .map(|r| match r {
                RawBatchResult::Full(info) => {
                    GroupMetadataResult::Found(Box::new(GroupMetadata::from(*info)))
                }
                RawBatchResult::Truncated { id, size, .. } => GroupMetadataResult::Truncated {
                    id,
                    participant_count: size,
                },
                RawBatchResult::Forbidden(id) => GroupMetadataResult::Forbidden(id),
                RawBatchResult::NotFound(id) => GroupMetadataResult::NotFound(id),
            })
            .collect())
    }

    /// Batch fetch slim overviews for a chosen subset of groups (max 10,000).
    ///
    /// Same wire shape as [`fetch_metadata_batch`](Groups::fetch_metadata_batch)
    /// (the batch request carries no overview projection flags) but each
    /// `<group>` node is parsed with the slim overview parser — id, subject,
    /// hierarchy flags, size only; participants are never collected. Always
    /// hits the network; never backfills LID/PN mappings.
    ///
    /// An empty `jids` answers an empty list without a round trip, for the
    /// same reason as [`fetch_metadata_batch`](Groups::fetch_metadata_batch).
    pub async fn fetch_overviews(
        &self,
        jids: &[Jid],
    ) -> Result<Vec<GroupOverviewResult>, GroupError> {
        if jids.is_empty() {
            return Ok(Vec::new());
        }
        if jids.len() > wacore::iq::groups::BATCH_GROUP_INFO_LIMIT {
            return Err(GroupError::InvalidRequest(format!(
                "fetch_overviews: {} groups exceeds limit of {}",
                jids.len(),
                wacore::iq::groups::BATCH_GROUP_INFO_LIMIT,
            )));
        }
        let raw = self
            .client
            .execute(BatchGetGroupOverviewIq::new(jids))
            .await?;
        Ok(raw
            .into_iter()
            .map(|r| match r {
                RawOverviewBatchResult::Full(info) => {
                    GroupOverviewResult::Found(GroupOverview::from_overview_data(&info))
                }
                RawOverviewBatchResult::Truncated { id, size } => GroupOverviewResult::Truncated {
                    id,
                    participant_count: size,
                },
                RawOverviewBatchResult::Forbidden(id) => GroupOverviewResult::Forbidden(id),
                RawOverviewBatchResult::NotFound(id) => GroupOverviewResult::NotFound(id),
            })
            .collect())
    }

    /// Batch fetch group profile pictures (max 1,000) in one `w:g2` IQ.
    ///
    /// This has per-entry batch outcomes and a distinct cost from individual
    /// `pictures().lookup()` requests with Group or Community targets.
    pub async fn get_profile_pictures(
        &self,
        group_jids: Vec<Jid>,
        picture_type: PictureType,
    ) -> Result<Vec<GroupProfilePicture>, GroupError> {
        if group_jids.len() > wacore::iq::groups::BATCH_PROFILE_PICTURES_LIMIT {
            return Err(GroupError::InvalidRequest(format!(
                "get_profile_pictures: {} groups exceeds limit of {}",
                group_jids.len(),
                wacore::iq::groups::BATCH_PROFILE_PICTURES_LIMIT,
            )));
        }
        let groups: Vec<(Jid, PictureType)> = group_jids
            .into_iter()
            .map(|jid| (jid, picture_type))
            .collect();
        Ok(self
            .client
            .execute(GetGroupProfilePicturesIq::with_type(&groups))
            .await?)
    }

    /// Set a group's profile picture (admin operation).
    ///
    /// Sends a JPEG; the caller should size/crop it (WhatsApp uses 640x640).
    /// Empty data returns [`GroupError::EmptyPicture`] before sending anything.
    /// Use [`Groups::remove_profile_picture`] to remove the picture explicitly.
    /// Only non-emptiness is checked; JPEG contents are not validated or transformed.
    ///
    /// ## Wire Format
    /// ```xml
    /// <iq type="set" xmlns="w:profile:picture" to="{group}@g.us">
    ///   <picture type="image">{jpeg bytes}</picture>
    /// </iq>
    /// ```
    pub async fn set_profile_picture(
        &self,
        group_jid: impl Into<Jid>,
        image_data: wacore::types::byte_roles::ProfilePictureBytes,
    ) -> Result<SetProfilePictureResponse, GroupError> {
        if image_data.is_empty() {
            return Err(GroupError::EmptyPicture);
        }
        let group_jid = &group_jid.into();
        Ok(self
            .client
            .execute(SetProfilePictureSpec::set_group(group_jid, image_data))
            .await?)
    }

    /// Remove a group's profile picture (admin operation).
    pub async fn remove_profile_picture(
        &self,
        group_jid: impl Into<Jid>,
    ) -> Result<SetProfilePictureResponse, GroupError> {
        let group_jid = &group_jid.into();
        Ok(self
            .client
            .execute(SetProfilePictureSpec::remove_group(group_jid))
            .await?)
    }

    async fn mex_update_group_property(
        &self,
        jid: &Jid,
        update: GroupPropertyUpdate,
    ) -> Result<(), MexError> {
        let resp = self
            .client
            .mex()
            .execute(mex_request!(
                update_group_property,
                UpdateGroupPropertyVars {
                    group_id: jid.to_string(),
                    update,
                }
            ))
            .await?;

        let state = resp
            .data
            .as_ref()
            .and_then(|d| d.get("xwa2_group_update_property"))
            .and_then(|r| r.get("state"))
            .and_then(|s| s.as_str());

        if state != Some("ACTIVE") {
            return Err(MexError::PayloadParsing(format!(
                "group property update failed, state: {state:?}"
            )));
        }

        Ok(())
    }

    /// Set or clear the bot's per-group member label. Empty clears.
    ///
    /// WA Web sends this as a `ProtocolMessage` over the normal message path,
    /// not as an IQ.
    pub async fn update_member_label(
        &self,
        group_jid: impl Into<Jid>,
        label: impl Into<String>,
    ) -> Result<(), GroupError> {
        self.update_member_label_with_id(group_jid, label)
            .await
            .map(|_| ())
    }

    /// Set or clear the member label and return the sent message ID.
    pub async fn update_member_label_with_id(
        &self,
        group_jid: impl Into<Jid>,
        label: impl Into<String>,
    ) -> Result<String, GroupError> {
        let group_jid = &group_jid.into();
        if !group_jid.is_group() {
            return Err(GroupError::InvalidRequest(format!(
                "update_member_label requires a group JID, got {group_jid}"
            )));
        }
        let msg = wacore::send::build_member_label_message(
            label.into(),
            self.client.runtime.wall_time_secs(),
        );
        // This low-level send bypasses send_message_with_options (no reporting
        // token for a protocol message), so compute the <meta> here and pass it
        // as an extra node — otherwise the member_label appdata/tag_reason attrs
        // never reach the wire.
        let (_edit, meta) = crate::send::infer_stanza_metadata(&msg);
        let message_id = self
            .client
            .generate_message_id_at(self.client.runtime.wall_time_secs_u64());
        self.client
            .send_message_impl(
                group_jid.clone(),
                &msg,
                crate::send::SendPipelineOptions {
                    request_id: Some(&message_id),
                    extra_stanza_nodes: meta.into_iter().collect(),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| GroupError::Internal(Box::new(e)))?;
        Ok(message_id)
    }

    async fn resolve_participant_tokens(&self, jids: &[Jid]) -> Vec<GroupParticipantOptions> {
        if jids.is_empty() {
            return Vec::new();
        }
        let only_lid = self.only_check_lid().await;
        let futs = jids.iter().map(|jid| async move {
            let mut opt = GroupParticipantOptions::new(jid.clone());
            if let Some(token_key) = self.resolve_token_key(jid, only_lid).await
                && let Some(token) = self.lookup_valid_token(&token_key).await
            {
                opt = opt.with_privacy(token);
            }
            opt
        });
        futures::future::join_all(futs).await
    }

    /// Skips participants that already have a token set by the caller.
    async fn attach_tokens_to_participants(&self, participants: &mut [GroupParticipantOptions]) {
        if participants.is_empty() {
            return;
        }
        let only_lid = self.only_check_lid().await;
        let futs = participants.iter().enumerate().map(|(i, p)| async move {
            if p.privacy.is_some() {
                return (i, None);
            }
            let Some(token_key) = self.resolve_token_key(&p.jid, only_lid).await else {
                log::debug!(
                    target: "Client/Groups",
                    "No LID mapping for participant {}, skipping privacy attachment",
                    p.jid
                );
                return (i, None);
            };
            let token = self.lookup_valid_token(&token_key).await;
            if token.is_none() {
                log::debug!(
                    target: "Client/Groups",
                    "No valid tc_token for participant {} (key={}), skipping privacy attachment",
                    p.jid, token_key
                );
            }
            (i, token)
        });
        for (i, token) in futures::future::join_all(futs).await {
            if token.is_some() {
                participants[i].privacy = token;
            }
        }
    }

    async fn only_check_lid(&self) -> bool {
        self.client
            .ab_props()
            .is_enabled(wacore::iq::props::stale::PRIVACY_TOKEN_ONLY_CHECK_LID)
            .await
    }

    /// Resolve JID to tc_token store key. When `only_lid`, PN JIDs without a
    /// LID mapping return `None` instead of falling back to the PN user.
    async fn resolve_token_key(
        &self,
        jid: &Jid,
        only_lid: bool,
    ) -> Option<wacore_binary::CompactString> {
        if jid.is_lid() {
            Some(jid.user.clone())
        } else {
            let lid = self.client.lid_pn_cache.get_current_lid(&jid.user).await;
            if only_lid {
                lid
            } else {
                Some(lid.unwrap_or_else(|| jid.user.clone()))
            }
        }
    }

    /// Returns the tc_token if present and not expired.
    async fn lookup_valid_token(
        &self,
        token_key: &str,
    ) -> Option<wacore::types::byte_roles::TcToken> {
        use wacore::iq::tctoken::is_tc_token_expired_with_at;
        let tc_config = self.client.tc_token_config().await;
        let backend = self.client.persistence_manager.backend();
        match backend.get_tc_token(token_key).await {
            Ok(Some(entry))
                if !entry.token.is_empty()
                    && !is_tc_token_expired_with_at(
                        entry.token_timestamp,
                        &tc_config,
                        self.client.runtime.wall_time_secs(),
                    ) =>
            {
                Some(entry.token)
            }
            Ok(_) => None,
            Err(e) => {
                log::warn!(
                    target: "Client/Groups",
                    "Failed to get tc_token for {}: {e}",
                    token_key
                );
                None
            }
        }
    }
}

impl Client {
    pub fn groups(&self) -> Groups<'_> {
        Groups::new(self)
    }

    #[inline(never)]
    pub(crate) async fn lock_group_metadata<'a>(&'a self, jid: &'a Jid) -> GroupMetadataGuard<'a> {
        GroupMetadataGuard {
            client: self,
            jid,
            _guard: publication::acquire(self, jid).await,
        }
    }

    /// Returns whether the receipt can skip the unknown-device rotation.
    /// A recorded duty takes precedence over optional membership evidence.
    pub(crate) async fn finish_pending_retry_retirement(
        self: &Arc<Self>,
        jid: &Jid,
        deadline: impl Future<Output = ()> + Unpin,
        permit: &Arc<async_lock::SemaphoreGuardArc>,
        member: impl Future<Output = bool>,
    ) -> bool {
        use futures::future::{Either, select};
        let mut guard = self.lock_group_metadata(jid).await;
        let pending = if recovery_state::rotation_contains(self, jid) {
            Some(true)
        } else {
            match select(std::pin::pin!(guard.retirement_intent_pending()), deadline).await {
                Either::Left((pending, _)) => pending,
                Either::Right(_) => None,
            }
        };
        match pending {
            Some(true) => {}
            Some(false) => {
                drop(guard);
                return member.await;
            }
            None => {
                // A read failure alone cannot justify rotation. If the roster
                // independently excludes the device, replace any unreadable
                // intent and clear the matching token with the reset.
                let checkpoint = guard._guard.checkpoint();
                drop(guard);
                if member.await {
                    return true;
                }
                guard = self.lock_group_metadata(jid).await;
                if !checkpoint.unchanged() || !self.groups().retry_needs_confirmation(jid) {
                    return true;
                }
            }
        }
        let held = guard._guard;
        let client = Arc::clone(self);
        let group = jid.clone();
        let permit = Arc::clone(permit);
        let write = Box::pin(async move {
            let _permit = permit;
            let guard = GroupMetadataGuard {
                client: &client,
                jid: &group,
                _guard: held,
            };
            if let Err(error) = guard.force_retire_sender_key_on_remove().await {
                log::warn!(
                    "Pending sender-key retirement failed for {}: {}",
                    group.observe(),
                    sender_key_failure_reason(&error)
                );
            }
        });
        RetryRetirement {
            client: self,
            pending: Some(write),
        }
        .await;
        true
    }

    /// Lane plus admission journal entry for a membership change, recorded
    /// inside the lock acquisition before any snapshot read. Voluntary
    /// calls pass no scope (the successful IQ is the admission); notification
    /// calls pass theirs and record only for membership-changing actions.
    pub(crate) async fn lock_group_membership_change<'a>(
        &'a self,
        jid: &'a Jid,
        scope: Option<crate::client::NotificationScope<'_>>,
        record: bool,
    ) -> GroupMetadataGuard<'a> {
        let metadata = self.lock_group_metadata(jid).await;
        if record {
            metadata.note_membership_mutation(scope);
        }
        metadata
    }
}

/// Extract the invite code from any supported invite URL format.
///
/// Handles all WA Web patterns:
/// - `https://chat.whatsapp.com/CODE?query`
/// - `https://chat.whatsapp.com/invite/CODE?query`
/// - `https://web.whatsapp.com/.../accept/?code=CODE&...`
/// - `whatsapp://chat/?code=CODE`
/// - bare code string
fn extract_invite_code(input: &str) -> Option<&str> {
    let input = input.trim();

    let code = if let Some((scheme, rest)) = input.split_once("://") {
        // URL schemes and hosts are case-insensitive; invite codes are not.
        // A fragment is never part of the invite.
        let rest = rest.split_once('#').map_or(rest, |(url, _)| url);
        let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (host, tail) = rest.split_at(authority_end);
        let (path, query) = tail
            .split_once('?')
            .map_or((tail, None), |(path, query)| (path, Some(query)));
        let http = scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http");

        if http && host.eq_ignore_ascii_case("chat.whatsapp.com") {
            // The path identifies the group; query parameters do not replace it.
            let path = path.strip_prefix('/').unwrap_or(path);
            let path = path.strip_prefix("invite/").unwrap_or(path);
            path.trim_end_matches('/')
        } else if (http && host.eq_ignore_ascii_case("web.whatsapp.com"))
            || (scheme.eq_ignore_ascii_case("whatsapp")
                && host.eq_ignore_ascii_case("chat")
                && (path.is_empty() || path == "/"))
        {
            extract_code_param(query?)?
        } else {
            // Unrecognized URLs must not supply an invite through a query parameter.
            return None;
        }
    } else if input.contains('?') {
        // Preserve support for query-based invite links copied without a scheme.
        let (host, _) = input.split_once(['/', '?'])?;
        if !host.eq_ignore_ascii_case("web.whatsapp.com") {
            return None;
        }
        let input = input.split_once('#').map_or(input, |(url, _)| url);
        extract_code_param(input.split_once('?')?.1)?
    } else {
        input.trim_end_matches('/')
    };

    if code.is_empty() { None } else { Some(code) }
}

fn extract_code_param(query: &str) -> Option<&str> {
    for pair in query.split('&') {
        if let Some(val) = pair.strip_prefix("code=") {
            let val = val.trim_end_matches('/');
            if !val.is_empty() {
                return Some(val);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{pending_group_query, routing_full_result};
    use wacore::socket::noise_socket::SendObserver as _;

    #[test]
    fn group_history_upload_reference_uses_receiver_validated_mime_and_lengths() {
        let upload = crate::upload::UploadResponse {
            url: "https://example.invalid/group-history".into(),
            direct_path: "/mms/group-history/synthetic".into(),
            media_key: MediaKey::from_bytes([0x5a; 32]),
            file_enc_sha256: FileEncSha256::from_bytes([0xa5; 32]),
            file_sha256: FileSha256::from_bytes([0x42; 32]),
            file_length: 12,
            media_key_timestamp: 1000,
            streaming_sidecar: None,
        };
        let metadata = {
            let mut proto = wa::message::MessageHistoryMetadata::default();
            proto.history_receivers = vec!["10001@s.whatsapp.net".into()];
            proto.message_count = Some(1);
            proto.oldest_message_timestamp_in_window = Some(900);
            proto
        };
        let message = group_history_bundle_message(&upload, &metadata);
        let bundle = message.message_history_bundle.as_option().expect("bundle");
        assert_eq!(bundle.mimetype.as_deref(), Some("application/protobuf"));
        assert_ne!(bundle.mimetype.as_deref(), Some("application/x-protobuf"));
        assert_eq!(
            bundle.media_key.as_deref(),
            Some(upload.media_key.as_bytes().as_slice())
        );
        assert_eq!(
            bundle.file_sha256.as_deref(),
            Some(upload.file_sha256.as_bytes().as_slice())
        );
        assert_eq!(bundle.message_history_metadata.as_option(), Some(&metadata));
    }

    #[test]
    fn history_rejections_only_retain_retries_for_transient_codes() {
        for code in ["429", "500", "503", "599"] {
            assert!(retryable_history_rejection(code));
        }
        for code in ["", "400", "401", "403", "404", "600", "not-a-code"] {
            assert!(!retryable_history_rejection(code));
        }
    }

    #[test]
    fn group_history_bundle_is_zlib_wrapped_group_history_protobuf() {
        use std::io::Read as _;
        use waproto::whatsapp as wa;

        let source = {
            let mut proto = wa::WebMessageInfo::default();
            proto.key = waproto::protobuf::MessageField::some({
                let mut proto = wa::MessageKey::default();
                proto.remote_jid = Some("120363000000000001@g.us".into());
                proto.id = Some("SYNTHETIC-HISTORY-ID".into());
                proto
            });
            proto.message = waproto::protobuf::MessageField::some({
                let mut proto = wa::Message::default();
                proto.conversation = Some("synthetic history payload".into());
                proto
            });
            proto.message_timestamp = Some(1_700_000_000);
            proto.status = Some(wa::web_message_info::Status::SERVER_ACK);
            proto.starred = Some(true);
            proto.message_add_ons = vec![wa::MessageAddOn::default()];
            proto
        };
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let mut newest = source.clone();
        newest.key.as_option_mut().unwrap().id = Some("SYNTHETIC-NEWEST-ID".into());
        newest.message_timestamp = Some(1_700_000_005);
        let selected = select_group_history_messages(
            &group,
            &[source, newest],
            1_700_000_010,
            GroupHistoryLimits {
                max_messages: 2,
                time_window_seconds: 60,
            },
        )
        .unwrap();
        assert_eq!(selected.oldest_timestamp, 1_700_000_000);
        let compressed = compress_group_history(selected.messages).expect("compress history");
        let mut decoder = flate2::read::ZlibDecoder::new(compressed.as_slice());
        let mut protobuf = Vec::new();
        decoder
            .read_to_end(&mut protobuf)
            .expect("decompress history");
        let decoded = waproto::codec::group_history_decode(&protobuf).expect("decode protobuf");

        assert_eq!(decoded.messages.len(), 2);
        assert_eq!(decoded.messages[0].message_timestamp, Some(1_700_000_005));
        assert_eq!(decoded.messages[1].message_timestamp, Some(1_700_000_000));
        // Web reverses the bundle before inserting history into the chat.
        let receiver_timestamps: Vec<_> = decoded
            .messages
            .iter()
            .rev()
            .map(|message| message.message_timestamp.unwrap())
            .collect();
        assert_eq!(receiver_timestamps, [1_700_000_000, 1_700_000_005]);
        assert_eq!(decoded.messages[0].starred, None);
        assert!(decoded.messages[0].message_add_ons.is_empty());
        assert_eq!(
            decoded.messages[0]
                .key
                .as_option()
                .and_then(|key| key.id.as_deref()),
            Some("SYNTHETIC-NEWEST-ID")
        );
    }

    #[test]
    fn prepared_share_debug_redacts_the_media_key() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let prepared = PreparedGroupHistoryShare {
            participants: Vec::new(),
            group,
            recipients: Vec::new(),
            upload: crate::upload::UploadResponse {
                url: "https://cdn.example.invalid/x".into(),
                direct_path: "/v/synthetic.enc".into(),
                media_key: MediaKey::from_bytes([0x5A; 32]),
                file_enc_sha256: FileEncSha256::from_bytes([0x51; 32]),
                file_sha256: FileSha256::from_bytes([0x52; 32]),
                file_length: 7,
                media_key_timestamp: 1_700_000_000,
                streaming_sidecar: None,
            },
            notice_message: Arc::new(wa::Message::default()),
            bundle_message_id: "SYNTHETIC-BUNDLE-ID".into(),
            notice_message_id: "SYNTHETIC-NOTICE-ID".into(),
            message_count: 1,
            kind: GroupHistoryShareKind::DirectAdd,
            owner_pn: None,
            owner_lid: None,
            delivery: Default::default(),
        };
        let debug = format!("{prepared:?}");
        // `[u8; 32]` debugs as decimal bytes: `[90, 90, ...]`.
        assert!(!debug.contains("90, 90"), "media key bytes leaked: {debug}");
        assert!(
            debug.contains("<redacted>"),
            "redaction marker missing: {debug}"
        );
        // The wrapping preparation result must not leak it either.
        let wrapped = HistorySharePreparation::Ready(prepared);
        assert!(!format!("{wrapped:?}").contains("90, 90"));
    }

    #[test]
    fn group_history_publication_rejects_removed_recipients() {
        let pn = Jid::pn("10001");
        let lid = Jid::new("20001", wacore_binary::Server::Lid);
        for primary in [pn.clone(), lid.clone()] {
            let mut members = vec![GroupParticipant {
                jid: primary,
                phone_number: Some(pn.clone()),
                lid: Some(lid.clone()),
                username: None,
                participant_type: ParticipantType::Member,
                details: None,
            }];
            for recipient in [pn.clone(), lid.clone()] {
                assert!(group_history_audience_is_current(
                    &members,
                    std::slice::from_ref(&recipient)
                ));
                assert!(!group_history_audience_is_current(
                    &members,
                    &[recipient, Jid::pn("10002")]
                ));
            }
            assert!(!group_history_audience_is_current(&members, &[]));
            members.clear();
            for recipient in [pn.clone(), lid.clone()] {
                assert!(!group_history_audience_is_current(&members, &[recipient]));
            }
        }
    }

    #[test]
    fn group_history_audience_requires_opt_in_success_and_unshared_membership() {
        use wacore::protocol::ProtocolNode;
        use wacore_binary::builder::NodeBuilder;

        let mut members: Vec<_> = [
            ("111111111111", None),
            ("222222222222", None),
            ("333333333333", None),
            ("444444444444", Some(true)),
        ]
        .into_iter()
        .map(|(user, already_shared)| {
            let mut details = GroupParticipantDetails::default();
            details.group_history_sent = already_shared;
            GroupParticipant {
                jid: Jid::pn(user),
                phone_number: None,
                lid: None,
                username: None,
                participant_type: ParticipantType::Member,
                details: already_shared.map(|_| Box::new(details)),
            }
        })
        .collect();
        members[0].jid = Jid::new("111111111111", wacore_binary::Server::Lid);
        members[0].phone_number = Some(Jid::pn("111111111111"));
        let add_results: Vec<_> = [
            ("111111111111", None),
            ("222222222222", None),
            ("333333333333", Some("403")),
            ("444444444444", None),
        ]
        .into_iter()
        .map(|(user, error)| {
            let mut builder = NodeBuilder::new("participant").attr("jid", Jid::pn(user));
            if let Some(error) = error {
                builder = builder.attr("error", error);
            }
            let node = builder.build();
            ParticipantChangeResponse::try_from_node_ref(&node.as_node_ref())
                .expect("synthetic participant result")
        })
        .collect();
        let opted_in = [
            Jid::pn("111111111111"),
            Jid::pn("333333333333"),
            Jid::pn("444444444444"),
        ];

        let (added, share) = select_group_history_recipients(&members, &add_results, &opted_in);
        assert_eq!(added.len(), 3, "failed additions are not eligible");
        assert_eq!(
            share.len(),
            1,
            "only explicit, successful, unshared opt-ins"
        );
        assert_eq!(share[0].jid.user.as_str(), "111111111111");
        assert!(share[0].jid.is_lid());
    }

    mod restricted_chat;

    #[test]
    fn test_group_metadata_struct() {
        let jid: Jid = "123456789@g.us"
            .parse()
            .expect("test group JID should be valid");
        let participant_jid: Jid = "1234567890@s.whatsapp.net"
            .parse()
            .expect("test participant JID should be valid");

        let metadata = GroupMetadata {
            id: jid.clone(),
            subject: Some("Test Group".to_string()),
            participants: vec![GroupParticipant {
                jid: participant_jid,
                phone_number: None,
                lid: None,
                username: None,
                participant_type: ParticipantType::Admin,
                details: None,
            }],
            ..GroupMetadata::new(jid)
        };

        assert_eq!(metadata.subject.as_deref(), Some("Test Group"));
        assert_eq!(metadata.participants.len(), 1);
        assert!(metadata.participants[0].is_admin());
        assert!(!metadata.participants[0].is_super_admin());
    }

    #[tokio::test]
    async fn fill_participant_pns_backfills_from_cache() {
        use crate::lid_pn_cache::{LearningSource, LidPnEntry};
        use wacore_binary::jid::{Jid, Server};

        let client = crate::test_utils::create_test_client().await;
        // Warm the LID-PN cache with a mapping the server didn't echo on the
        // participant stanza.
        let entry = LidPnEntry::new(
            "26263000000099".to_string(),
            "5521900000099".to_string(),
            LearningSource::Usync,
        );
        client.lid_pn_cache.add(&entry).await;

        let mut meta = GroupMetadata {
            id: "120399@g.us".parse().unwrap(),
            participants: vec![GroupParticipant {
                jid: Jid::new("26263000000099", Server::Lid),
                phone_number: None,
                lid: None,
                username: None,
                participant_type: ParticipantType::Member,
                details: None,
            }],
            addressing_mode: AddressingMode::Lid,
            ..GroupMetadata::new("120399@g.us".parse().unwrap())
        };
        client.groups().fill_participant_pns(&mut meta).await;
        assert_eq!(
            meta.participants[0].phone_number,
            Some(Jid::pn("5521900000099")),
            "LID participant should receive its PN from the warm cache"
        );
    }

    #[tokio::test]
    async fn fill_participant_pns_noop_in_pn_group() {
        use wacore_binary::jid::{Jid, Server};

        let client = crate::test_utils::create_test_client().await;
        // PN-addressed group: untouched (jid already is the PN).
        let mut meta = GroupMetadata {
            id: "120398@g.us".parse().unwrap(),
            participants: vec![GroupParticipant {
                jid: Jid::new("5521900000098", Server::Pn),
                phone_number: None,
                lid: None,
                username: None,
                participant_type: ParticipantType::Member,
                details: None,
            }],
            addressing_mode: AddressingMode::Pn,
            ..GroupMetadata::new("120398@g.us".parse().unwrap())
        };
        client.groups().fill_participant_pns(&mut meta).await;
        assert_eq!(meta.participants[0].phone_number, None);
    }

    #[tokio::test]
    async fn routing_info_backfills_known_pns_without_overriding_response() {
        use crate::lid_pn_cache::{LearningSource, LidPnEntry};
        use wacore::store::traits::LidPnMappingEntry;
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group = description_test_group();
        let participants: Vec<Jid> = (1..=4)
            .map(|i| Jid::lid(format!("10000000000010{i}")))
            .collect();
        for i in [1, 3] {
            client
                .lid_pn_cache
                .add(&LidPnEntry::new(
                    format!("10000000000010{i}"),
                    format!("1555555010{i}"),
                    LearningSource::Usync,
                ))
                .await;
        }
        client
            .persistence_manager
            .backend()
            .put_lid_mapping(&LidPnMappingEntry {
                lid: participants[1].user.to_string(),
                phone_number: "15555550102".into(),
                created_at: 1,
                updated_at: 1,
                learning_source: "usync".into(),
            })
            .await
            .unwrap();

        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().routing_info(&group).await })
        };
        let id = pending_group_query(&transport, 0).await;
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", &id)
            .attr("from", &group)
            .children([NodeBuilder::new("group")
                .attr("id", group.to_string())
                .attr("subject", "Alias test")
                .attr("addressing_mode", "lid")
                .children(participants.iter().enumerate().map(|(i, jid)| {
                    let node = NodeBuilder::new("participant").attr("jid", jid);
                    if i == 2 {
                        node.attr("phone_number", Jid::pn("15555550199")).build()
                    } else {
                        node.build()
                    }
                }))
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &id, &response).await;
        let info = query.await.unwrap().unwrap();
        assert_eq!(info.participants, participants);
        for (i, pn) in [(0, "15555550101"), (1, "15555550102"), (2, "15555550199")] {
            assert_eq!(
                info.phone_jid_for_lid_user(&participants[i].user),
                Some(&Jid::pn(pn))
            );
            assert_eq!(
                info.lid_user_for_phone_user(pn),
                Some(&participants[i].user)
            );
        }
        assert!(info.phone_jid_for_lid_user(&participants[3].user).is_none());
        let persisted: GroupRoutingInfo = serde_json::from_slice(
            &client
                .persistence_manager
                .backend()
                .get_group_metadata(&group.to_string())
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&persisted).unwrap(),
            serde_json::to_value(info.as_ref()).unwrap()
        );
        assert!(Arc::ptr_eq(
            &info,
            &client.groups().routing_info(&group).await.unwrap()
        ));
        let reconcile = crate::test_utils::decode_sent_iq(&transport, 1).await;
        let reconcile_node = reconcile.get();
        assert_eq!(
            reconcile_node.attrs().optional_string("xmlns").as_deref(),
            Some("usync")
        );
        let usync = reconcile_node.get_optional_child("usync").unwrap();
        assert_eq!(
            usync.attrs().optional_string("context").as_deref(),
            Some("background")
        );
        let protocols = usync.get_optional_child("query").unwrap();
        assert_eq!(protocols.children().unwrap().len(), 1);
        assert!(protocols.get_optional_child("lid").is_some());
        let users = usync.get_optional_child("list").unwrap();
        assert_eq!(users.children().unwrap().len(), 1);
        assert_eq!(
            users.children().unwrap()[0].attrs().optional_jid("jid"),
            Some(Jid::pn("15555550199"))
        );
        let reconcile_id = reconcile_node.attrs().optional_string("id").unwrap();
        crate::test_utils::answer_iq(
            &client,
            &reconcile_id,
            &iq_error(&reconcile_id, &Jid::pn(""), "500", "internal-server-error"),
        )
        .await;

        let devices = {
            let client = client.clone();
            let info = info.clone();
            tokio::spawn(async move {
                client
                    .resolve_group_devices_uncached(
                        &info,
                        &info.participants[0],
                        crate::cache::Freshness::CachePreferred,
                    )
                    .await
            })
        };
        let request = crate::test_utils::decode_sent_iq(&transport, 2).await;
        let request_node = request.get();
        assert_eq!(
            request_node.attrs().optional_string("xmlns").as_deref(),
            Some("usync")
        );
        let usync = request_node.get_optional_child("usync").unwrap();
        assert!(
            usync
                .get_optional_child("query")
                .unwrap()
                .get_optional_child("devices")
                .is_some()
        );
        let mut requested: Vec<Jid> = usync
            .get_optional_child("list")
            .unwrap()
            .children()
            .unwrap()
            .iter()
            .map(|user| user.attrs().optional_jid("jid").unwrap())
            .collect();
        let mut expected = vec![
            Jid::pn("15555550101"),
            participants[1].clone(),
            participants[2].clone(),
            participants[3].clone(),
        ];
        requested.sort_by(|a, b| a.user.cmp(&b.user));
        expected.sort_by(|a, b| a.user.cmp(&b.user));
        assert_eq!(requested, expected);
        let request_id = request_node.attrs().optional_string("id").unwrap();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", request_id.as_ref())
            .attr("from", Jid::pn(""))
            .children([NodeBuilder::new("usync")
                .children([NodeBuilder::new("list")
                    .children(requested.iter().map(|jid| {
                        NodeBuilder::new("user")
                            .attr("jid", jid)
                            .children([NodeBuilder::new("devices")
                                .children([NodeBuilder::new("device-list")
                                    .children([NodeBuilder::new("device").attr("id", "0").build()])
                                    .build()])
                                .build()])
                            .build()
                    }))
                    .build()])
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &request_id, &response).await;
        let mut devices = devices.await.unwrap().unwrap().devices().to_vec();
        devices.sort_by(|a, b| a.user.cmp(&b.user));
        let mut expected_devices = participants.clone();
        expected_devices.sort_by(|a, b| a.user.cmp(&b.user));
        assert_eq!(devices, expected_devices);
        let mut group_queries = 0;
        for index in 0..transport.sent().len() {
            let frame = crate::test_utils::decode_sent_iq(&transport, index).await;
            let node = frame.get();
            match node.attrs().optional_string("xmlns").as_deref() {
                Some("w:g2") => group_queries += 1,
                Some("usync") => assert!(index == 1 || index == 2, "unexpected usync: {node:?}"),
                _ => panic!("unexpected outbound frame: {node:?}"),
            }
        }
        assert_eq!(group_queries, 1);
    }

    #[tokio::test]
    async fn fill_group_info_pns_future_is_send() {
        fn assert_send(_: impl Send) {}

        let client = crate::test_utils::create_test_client().await;
        let groups = client.groups();
        let mut info =
            GroupRoutingInfo::new(vec![Jid::lid("100000000000101")], AddressingMode::Lid);
        assert_send(groups.fill_routing_pns(&description_test_group(), &mut info, None));
    }

    #[tokio::test]
    async fn routing_info_not_modified_backfills_persisted_pns() {
        use crate::lid_pn_cache::{LearningSource, LidPnEntry};

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group = description_test_group();
        let participants = vec![
            Jid::lid("100000000000101"),
            Jid::lid("100000000000102"),
            Jid::lid("100000000000103"),
        ];
        let mut persisted = GroupRoutingInfo::with_lid_to_pn_map(
            participants.clone(),
            AddressingMode::Lid,
            HashMap::from([(participants[1].user.clone(), Jid::pn("15555550199"))]),
        );
        persisted.is_community_announce = Some(true);
        client
            .persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&persisted).unwrap())
            .await
            .unwrap();
        for i in [1, 2] {
            client
                .lid_pn_cache
                .add(&LidPnEntry::new(
                    format!("10000000000010{i}"),
                    format!("1555555010{i}"),
                    LearningSource::Usync,
                ))
                .await;
        }
        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().routing_info(&group).await })
        };
        let id = pending_group_query(&transport, 0).await;
        let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
        assert_eq!(
            sent.get()
                .get_optional_child("query")
                .unwrap()
                .attrs()
                .optional_string("phash")
                .as_deref(),
            Some(
                wacore::messages::MessageUtils::participant_list_hash(&participants)
                    .unwrap()
                    .as_str()
            )
        );
        crate::test_utils::answer_iq(&client, &id, &iq_result(&id, &group)).await;
        let info = query.await.unwrap().unwrap();
        assert_eq!(info.participants, participants);
        assert_eq!(info.is_community_announce, Some(true));
        assert_eq!(
            info.phone_jid_for_lid_user(&participants[0].user),
            Some(&Jid::pn("15555550101"))
        );
        assert_eq!(
            info.lid_user_for_phone_user("15555550101"),
            Some(&participants[0].user)
        );
        assert_eq!(
            info.phone_jid_for_lid_user(&participants[1].user),
            Some(&Jid::pn("15555550199"))
        );
        assert!(info.phone_jid_for_lid_user(&participants[2].user).is_none());
        assert!(Arc::ptr_eq(
            &info,
            &client.groups().routing_info(&group).await.unwrap()
        ));
        assert_eq!(transport.sent().len(), 1);
    }

    /// A failed delete leaves the blob behind; its phash must not go out, or a
    /// not-modified answer brings back the snapshot the invalidation dropped.
    #[tokio::test]
    async fn an_undeleted_blob_does_not_feed_the_phash() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group: Jid = "120363000000000977@g.us".parse().unwrap();
        let persisted =
            GroupRoutingInfo::new(vec![Jid::lid("100000000000101")], AddressingMode::Pn);
        client
            .persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&persisted).unwrap())
            .await
            .unwrap();
        recovery_state::blob_remember(&client, &group);

        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().routing_info(&group).await })
        };
        let id = pending_group_query(&transport, 0).await;
        let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
        assert!(
            sent.get()
                .get_optional_child("query")
                .unwrap()
                .attrs()
                .optional_string("phash")
                .is_none(),
            "the surviving blob's phash must not be sent"
        );
        crate::test_utils::answer_iq(
            &client,
            &id,
            &group_result_with_description(&id, &group, None),
        )
        .await;
        query.await.unwrap().unwrap();
        assert!(
            !recovery_state::blob_contains(&client, &group),
            "publishing the full answer overwrites the blob"
        );
    }

    /// Patchers read through `current_or_persisted`; patching the surviving
    /// blob and publishing it would resurrect it and clear the mark.
    #[tokio::test]
    async fn a_marked_blob_is_not_served_to_patchers() {
        let client = crate::test_utils::create_test_client().await;
        let group: Jid = "120363000000000979@g.us".parse().unwrap();
        let persisted =
            GroupRoutingInfo::new(vec![Jid::lid("100000000000101")], AddressingMode::Pn);
        client
            .persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&persisted).unwrap())
            .await
            .unwrap();
        let metadata = client.lock_group_metadata(&group).await;
        assert!(metadata.current_or_persisted().await.unwrap().is_some());
        recovery_state::blob_remember(&client, &group);
        assert!(metadata.current_or_persisted().await.unwrap().is_none());
        // A warm entry that survived a failed eviction is suppressed the
        // same way: patching it and publishing would resurrect the roster
        // recovery meant to drop and clear the mark.
        client
            .get_group_cache()
            .insert(group.clone(), Arc::new(persisted))
            .await;
        recovery_state::warm_rejected_remember(&client, &group);
        assert!(metadata.current().await.is_none());
        assert!(metadata.current_or_persisted().await.unwrap().is_none());
        recovery_state::blob_forget(&client, &group);
        assert!(
            metadata.current().await.is_none(),
            "clearing the blob mark alone must not revive the warm entry"
        );
        recovery_state::warm_rejected_forget(&client, &group);
        assert!(metadata.current().await.is_some());
    }

    /// A warm entry left behind by a failed eviction must not be served to
    /// routing: the read goes to the network with no phash and returns the
    /// server roster, not the rejected warm one.
    #[tokio::test]
    async fn a_rejected_warm_roster_is_not_served_to_routing() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group: Jid = "120363000000000976@g.us".parse().unwrap();
        let warm_participants = vec![Jid::lid("100000000000101"), Jid::lid("100000000000102")];
        let warm = Arc::new(GroupRoutingInfo::new(
            warm_participants.clone(),
            AddressingMode::Lid,
        ));
        client
            .persistence_manager
            .backend()
            .put_group_metadata(
                &group.to_string(),
                &serde_json::to_vec(warm.as_ref()).unwrap(),
            )
            .await
            .unwrap();
        client.get_group_cache().insert(group.clone(), warm).await;
        recovery_state::blob_remember(&client, &group);
        recovery_state::warm_rejected_remember(&client, &group);

        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().routing_info(&group).await })
        };
        let id = pending_group_query(&transport, 0).await;
        let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
        assert!(
            sent.get()
                .get_optional_child("query")
                .unwrap()
                .attrs()
                .optional_string("phash")
                .is_none(),
            "the rejected warm roster must not feed the phash"
        );
        crate::test_utils::answer_iq(
            &client,
            &id,
            &group_result_with_description(&id, &group, None),
        )
        .await;
        let info = query.await.unwrap().unwrap();
        assert_ne!(
            info.participants, warm_participants,
            "routing must not return the rejected warm roster"
        );
        assert!(
            !recovery_state::blob_contains(&client, &group),
            "publishing the full answer overwrites the blob and clears the mark"
        );
    }

    /// Two clients sharing one backend have separate warm caches: warm
    /// rejection recorded or cleared through one client's cache must not
    /// suppress or revive the other client's entry. Blob and rotation
    /// marks stay backend-wide.
    #[tokio::test]
    async fn warm_rejection_is_scoped_to_one_cache_instance() {
        use crate::store::release::tests::ProbeBackend;

        let (probe, _) = ProbeBackend::new();
        let raw = probe.backend.clone();
        let client_a = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        let (mut probe_b, _) = ProbeBackend::new();
        probe_b.backend = raw;
        let client_b = crate::test_utils::create_test_client_with_backend(Arc::new(probe_b)).await;

        let group: Jid = "120363000000000974@g.us".parse().unwrap();
        let warm = Arc::new(GroupRoutingInfo::new(
            vec![Jid::lid("100000000000101")],
            AddressingMode::Lid,
        ));
        client_a
            .get_group_cache()
            .insert(group.clone(), Arc::clone(&warm))
            .await;
        client_b.get_group_cache().insert(group.clone(), warm).await;
        let guard_a = client_a.lock_group_metadata(&group).await;
        let guard_b = client_b.lock_group_metadata(&group).await;
        assert!(guard_a.current().await.is_some());
        assert!(guard_b.current().await.is_some());

        recovery_state::warm_rejected_remember(&client_b, &group);
        assert!(
            guard_b.current().await.is_none(),
            "client B's rejected warm entry is suppressed"
        );
        assert!(
            guard_a.current().await.is_some(),
            "client A's entry is not suppressed by B's mark"
        );

        recovery_state::warm_rejected_forget(&client_a, &group);
        assert!(
            guard_b.current().await.is_none(),
            "client A's clear must not revive client B's rejected entry"
        );
        assert!(guard_a.current().await.is_some());

        recovery_state::warm_rejected_forget(&client_b, &group);
        assert!(guard_b.current().await.is_some());
    }

    /// A failed blob read before a refresh publish cannot prove the blob
    /// absent, so the publish is blocked and the rejected blob survives
    /// intact instead of being overwritten.
    #[tokio::test]
    async fn a_failed_blob_read_blocks_publish_and_keeps_the_rejected_blob() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};

        let (mut probe, _) = ProbeBackend::new();
        let raw = probe.backend.clone();
        let failing = Arc::new(AtomicBool::new(true));
        probe.fail_before_method = Some(("get_group_metadata", failing.clone()));
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        let group: Jid = "120363000000000975@g.us".parse().unwrap();
        let rejected =
            GroupRoutingInfo::new(vec![Jid::lid("100000000000101")], AddressingMode::Lid);
        raw.put_group_metadata(&group.to_string(), &serde_json::to_vec(&rejected).unwrap())
            .await
            .unwrap();
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![Jid::lid("100000000000101")],
                    AddressingMode::Lid,
                )),
            )
            .await;

        let fresh = Arc::new(GroupRoutingInfo::new(
            vec![Jid::pn("15555550101")],
            AddressingMode::Pn,
        ));
        let guard = client.lock_group_metadata(&group).await;
        guard.publish(Arc::clone(&fresh)).await;
        drop(guard);

        let blob = raw
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .unwrap();
        let persisted: GroupRoutingInfo = serde_json::from_slice(&blob).unwrap();
        assert_eq!(
            persisted.participants,
            vec![Jid::lid("100000000000101")],
            "the rejected blob must survive a blocked publish"
        );
        assert_eq!(persisted.addressing_mode, AddressingMode::Lid);
        assert!(
            client.get_group_cache().get(&group).await.is_none(),
            "a blocked publish must evict the superseded warm roster"
        );

        failing.store(false, Ordering::Relaxed);
        let guard = client.lock_group_metadata(&group).await;
        guard.publish(fresh).await;
        drop(guard);
        let blob = raw
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .unwrap();
        let persisted: GroupRoutingInfo = serde_json::from_slice(&blob).unwrap();
        assert_eq!(persisted.participants, vec![Jid::pn("15555550101")]);
        assert!(
            !recovery_state::blob_contains(&client, &group),
            "the healed publish overwrites the blob and clears the mark"
        );
    }

    #[test]
    fn intent_unsupported_only_matches_unsupported_io() {
        use wacore::store::error::StoreError;

        assert!(intent_unsupported(&StoreError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "synthetic unsupported secret 12025550111",
        ))));
        assert!(!intent_unsupported(&StoreError::Io(std::io::Error::other(
            "synthetic backend secret 12025550111",
        ))));
        assert!(!intent_unsupported(&StoreError::Validation(
            "synthetic backend secret 12025550111".into()
        )));
    }

    #[test]
    fn notification_failure_reasons_keep_categories_without_raw_text() {
        use crate::client::SenderKeyResetError;
        use wacore::store::error::StoreError;

        let jid: Jid = "12025550111@s.whatsapp.net".parse().unwrap();
        let secret = "synthetic backend secret 12025550111";
        let validation = GroupMetadataStoreError::Persist {
            jid: jid.clone(),
            source: StoreError::Validation(secret.into()),
        };
        let reason = publish_failure_reason(&validation);
        assert_eq!(reason, "validation");
        assert!(!reason.contains("12025550111"), "{reason}");
        assert!(!reason.contains("synthetic backend secret"), "{reason}");

        let io = GroupMetadataStoreError::Store(StoreError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            secret,
        )));
        let reason = publish_failure_reason(&io);
        assert!(reason.contains("PermissionDenied"), "{reason}");
        assert!(!reason.contains("synthetic backend secret"), "{reason}");

        let database = GroupMetadataStoreError::Persist {
            jid: jid.clone(),
            source: StoreError::Database(Box::new(std::io::Error::other(secret))),
        };
        assert_eq!(publish_failure_reason(&database), "database");

        let corrupt = GroupMetadataStoreError::Corrupt {
            jid: jid.clone(),
            source: serde_json::from_slice::<serde_json::Value>(b"not json").unwrap_err(),
        };
        assert_eq!(publish_failure_reason(&corrupt), "corrupt");
        assert_eq!(
            publish_failure_reason(&GroupMetadataStoreError::StaleScope),
            "stale scope"
        );

        let store = sender_key_failure_reason(&SenderKeyResetError::Store(StoreError::Validation(
            secret.into(),
        )));
        assert_eq!(store, "validation");
        let fallback_read = sender_key_failure_reason(&SenderKeyResetError::FallbackRead {
            clear: StoreError::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, secret)),
            fallback: StoreError::Validation(secret.into()),
        });
        assert_eq!(fallback_read, "fallback read");
        assert!(!fallback_read.contains(secret), "{fallback_read}");
        let fallback_write = sender_key_failure_reason(&SenderKeyResetError::FallbackWrite {
            clear: StoreError::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, secret)),
            fallback: StoreError::Validation(secret.into()),
        });
        assert_eq!(fallback_write, "fallback write");
        assert_ne!(fallback_read, fallback_write);
    }

    #[derive(Clone, Copy)]
    enum ParticipantChangeAction {
        Add,
        Remove,
    }

    impl ParticipantChangeAction {
        fn tag(self) -> &'static str {
            match self {
                ParticipantChangeAction::Add => "add",
                ParticipantChangeAction::Remove => "remove",
            }
        }
    }

    #[derive(Clone, Copy)]
    enum VoluntaryAddSeed {
        Cold,
        Warm,
        Absent,
        Tombstone,
        Corrupt,
        FailedRead,
        FailedWrite,
        WarmFailedWrite,
    }

    #[derive(Clone, Copy)]
    enum VoluntaryAddExpect {
        Patched,
        NoSnapshot,
        KeptInitial,
        FailedWrite,
    }

    /// `(seed, mode, expect, initial, requested, responded override)`. A
    /// `None` override answers every requested participant successfully and
    /// without a phone mapping.
    type VoluntaryAddCase = (
        VoluntaryAddSeed,
        AddressingMode,
        VoluntaryAddExpect,
        Vec<Jid>,
        Vec<Jid>,
        Option<Vec<(Jid, Option<Jid>, Option<&'static str>)>>,
    );

    struct VoluntaryAddOutcome {
        client: Arc<Client>,
        transport: Arc<crate::transport::mock::CapturingMockTransport>,
        result: Vec<ParticipantChangeResponse>,
        persisted: Option<GroupRoutingInfo>,
        cached: Option<GroupRoutingInfo>,
        tombstoned: bool,
    }

    fn voluntary_responded(
        case: &VoluntaryAddCase,
    ) -> Vec<(Jid, Option<Jid>, Option<&'static str>)> {
        match &case.5 {
            Some(responded) => responded.clone(),
            None => case.4.iter().map(|jid| (jid.clone(), None, None)).collect(),
        }
    }

    /// Answer the participant-change IQ at `frame_index` with
    /// `(jid, phone_number, error)` entries and return the public API result.
    async fn participant_change_roundtrip(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        group: &Jid,
        requested: &[Jid],
        responded: &[(Jid, Option<Jid>, Option<&str>)],
        action: ParticipantChangeAction,
        frame_index: usize,
    ) -> Vec<ParticipantChangeResponse> {
        use wacore_binary::builder::NodeBuilder;

        let tag = action.tag();
        let adding = tokio::spawn({
            let client = Arc::clone(client);
            let group = group.clone();
            let requested = requested.to_vec();
            async move {
                match action {
                    ParticipantChangeAction::Add => {
                        client.groups().add_participants(group, &requested).await
                    }
                    ParticipantChangeAction::Remove => {
                        client.groups().remove_participants(group, &requested).await
                    }
                }
            }
        });
        let sent_frame = crate::test_utils::decode_sent_iq(transport, frame_index).await;
        let sent_frame = sent_frame.get();
        assert_eq!(
            sent_frame.attrs().optional_string("xmlns").as_deref(),
            Some("w:g2"),
            "frame {frame_index} should be the {tag}-participants IQ"
        );
        assert!(sent_frame.get_optional_child(tag).is_some());
        let id = sent_frame
            .attrs()
            .optional_string("id")
            .expect("iq id")
            .into_owned();
        let entries = responded
            .iter()
            .map(|(jid, phone_number, error)| {
                let mut node = NodeBuilder::new("participant").attr("jid", jid);
                if let Some(phone_number) = phone_number {
                    node = node.attr("phone_number", phone_number);
                }
                if let Some(error) = error {
                    node = node.attr("error", *error);
                }
                node.build()
            })
            .collect::<Vec<_>>();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", &id)
            .attr("from", group)
            .children([NodeBuilder::new(tag).children(entries).build()])
            .build();
        crate::test_utils::answer_iq(client, &id, &response).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), adding)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    }

    async fn add_participants_roundtrip(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        group: &Jid,
        requested: &[Jid],
        responded: &[(Jid, Option<Jid>, Option<&str>)],
        frame_index: usize,
    ) -> Vec<ParticipantChangeResponse> {
        participant_change_roundtrip(
            client,
            transport,
            group,
            requested,
            responded,
            ParticipantChangeAction::Add,
            frame_index,
        )
        .await
    }

    async fn remove_participants_roundtrip(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        group: &Jid,
        requested: &[Jid],
        responded: &[(Jid, Option<Jid>, Option<&str>)],
        frame_index: usize,
    ) -> Vec<ParticipantChangeResponse> {
        participant_change_roundtrip(
            client,
            transport,
            group,
            requested,
            responded,
            ParticipantChangeAction::Remove,
            frame_index,
        )
        .await
    }

    /// Seed one group per the case, run the public add over the mock IQ
    /// transport, and capture the result with both snapshots.
    async fn run_voluntary_add(case: &VoluntaryAddCase, group: &Jid) -> VoluntaryAddOutcome {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};

        let (seed, mode, _, initial, requested, _) = case;
        let responded = voluntary_responded(case);
        let probing = matches!(
            *seed,
            VoluntaryAddSeed::FailedRead
                | VoluntaryAddSeed::FailedWrite
                | VoluntaryAddSeed::WarmFailedWrite
        );
        let failing = Arc::new(AtomicBool::new(matches!(
            *seed,
            VoluntaryAddSeed::FailedRead
        )));
        let (client, transport) = if probing {
            let (mut probe, _) = ProbeBackend::new();
            probe.fail_before_method = Some((
                if matches!(*seed, VoluntaryAddSeed::FailedRead) {
                    "get_group_metadata"
                } else {
                    "put_group_metadata"
                },
                failing.clone(),
            ));
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await
        } else {
            crate::test_utils::create_iq_test_client().await
        };
        let backend = client.persistence_manager.backend();
        let blob = match *seed {
            VoluntaryAddSeed::Absent => None,
            VoluntaryAddSeed::Corrupt => Some(b"not-json".to_vec()),
            _ => Some(serde_json::to_vec(&GroupRoutingInfo::new(initial.clone(), *mode)).unwrap()),
        };
        if let Some(blob) = blob {
            backend
                .put_group_metadata(&group.to_string(), &blob)
                .await
                .unwrap();
        }
        if matches!(
            *seed,
            VoluntaryAddSeed::Warm | VoluntaryAddSeed::WarmFailedWrite
        ) {
            client
                .get_group_cache()
                .insert(
                    group.clone(),
                    Arc::new(GroupRoutingInfo::new(initial.clone(), *mode)),
                )
                .await;
        }
        if matches!(*seed, VoluntaryAddSeed::Tombstone) {
            recovery_state::blob_remember(&client, group);
        }
        if matches!(
            *seed,
            VoluntaryAddSeed::FailedWrite | VoluntaryAddSeed::WarmFailedWrite
        ) {
            failing.store(true, Ordering::Relaxed);
        }

        let result =
            add_participants_roundtrip(&client, &transport, group, requested, &responded, 0).await;

        if probing {
            failing.store(false, Ordering::Relaxed);
        }
        let persisted_raw = backend
            .get_group_metadata(&group.to_string())
            .await
            .unwrap();
        let persisted = persisted_raw
            .as_deref()
            .map(|blob| serde_json::from_slice(blob).expect("persisted blob must parse after add"));
        let tombstoned = recovery_state::blob_contains(&client, group);
        if matches!(*seed, VoluntaryAddSeed::Tombstone) {
            recovery_state::blob_forget(&client, group);
        }
        let cached = client
            .get_group_cache()
            .get(group)
            .await
            .map(|info| (*info).clone());
        VoluntaryAddOutcome {
            client,
            transport,
            result,
            persisted,
            cached,
            tombstoned,
        }
    }

    fn assert_voluntary_case(case: &VoluntaryAddCase, outcome: &VoluntaryAddOutcome) {
        let (seed, _, expect, initial, _, _) = case;
        let responded = voluntary_responded(case);
        assert_eq!(outcome.result.len(), responded.len());
        for (result, (jid, _, error)) in outcome.result.iter().zip(&responded) {
            assert_eq!(result.jid, *jid);
            assert_eq!(result.is_ok(), error.is_none());
            assert_eq!(result.error.as_deref(), *error);
        }
        let mut patched = initial.clone();
        for (jid, _, error) in &responded {
            if error.is_none() && !patched.contains(jid) {
                patched.push(jid.clone());
            }
        }
        // Only a warm source publishes to L1. A cold source patches disk
        // only, so the next routing read validates before trusting it.
        let warm_source = matches!(
            *seed,
            VoluntaryAddSeed::Warm | VoluntaryAddSeed::WarmFailedWrite
        );
        let cached_patched = warm_source.then_some(patched.clone());
        let (persisted, cached) = match *expect {
            VoluntaryAddExpect::Patched => (Some(patched), cached_patched),
            VoluntaryAddExpect::NoSnapshot => (None, None),
            VoluntaryAddExpect::KeptInitial => (Some(initial.clone()), None),
            VoluntaryAddExpect::FailedWrite => (Some(initial.clone()), cached_patched),
        };
        if matches!(
            *seed,
            VoluntaryAddSeed::Tombstone
                | VoluntaryAddSeed::FailedWrite
                | VoluntaryAddSeed::WarmFailedWrite
        ) {
            assert!(outcome.tombstoned);
        }
        assert_eq!(
            outcome.persisted.as_ref().map(|info| &info.participants),
            persisted.as_ref()
        );
        assert_eq!(
            outcome.cached.as_ref().map(|info| &info.participants),
            cached.as_ref()
        );
        assert_eq!(outcome.transport.sent().len(), 1);
        if let Some(persisted) = &outcome.persisted {
            for (jid, phone_number, error) in &responded {
                if let Some(phone_number) = phone_number {
                    let expected = (error.is_none()
                        && persisted.participants.contains(jid)
                        && persisted.addressing_mode == AddressingMode::Lid)
                        .then_some(phone_number);
                    assert_eq!(persisted.phone_jid_for_lid_user(&jid.user), expected);
                }
            }
        }
    }

    #[tokio::test]
    async fn voluntary_add_on_cold_cache_validates_on_first_routing_read() {
        use wacore_binary::builder::NodeBuilder;

        let p1 = Jid::pn("15555550101");
        let p2 = Jid::pn("15555550102");
        let departed = Jid::pn("15555550109");
        // The persisted roster lags the server in both rows. The first still
        // lists a departed user, so the conditional answer is a full group.
        // The second only lacks the new participant, so it answers
        // not-modified against the patched phash.
        let scenarios: Vec<(Vec<Jid>, Option<Vec<Jid>>)> = vec![
            (
                vec![p1.clone(), departed],
                Some(vec![p1.clone(), p2.clone()]),
            ),
            (vec![p1.clone()], None),
        ];
        for (index, (initial, full_answer)) in scenarios.into_iter().enumerate() {
            let group: Jid = format!("120363000000000{:03}@g.us", 981 + index)
                .parse()
                .unwrap();
            let mut patched = initial.clone();
            patched.push(p2.clone());
            let case: VoluntaryAddCase = (
                VoluntaryAddSeed::Cold,
                AddressingMode::Pn,
                VoluntaryAddExpect::Patched,
                initial,
                vec![p2.clone()],
                None,
            );
            let outcome = run_voluntary_add(&case, &group).await;
            assert_voluntary_case(&case, &outcome);

            // No L1 eviction: the first routing read after the cold add must
            // validate the patched persisted roster with a conditional query
            // carrying the patched phash before any roster is trusted.
            let query = {
                let client = Arc::clone(&outcome.client);
                let group = group.clone();
                tokio::spawn(async move { client.groups().routing_info(&group).await })
            };
            let id = pending_group_query(&outcome.transport, 1).await;
            let sent = crate::test_utils::decode_sent_iq(&outcome.transport, 1).await;
            assert_eq!(
                sent.get()
                    .get_optional_child("query")
                    .unwrap()
                    .attrs()
                    .optional_string("phash")
                    .as_deref(),
                Some(
                    wacore::messages::MessageUtils::participant_list_hash(&patched)
                        .unwrap()
                        .as_str()
                ),
                "the first routing read must send the patched roster phash"
            );
            let expected = if let Some(roster) = &full_answer {
                let response = NodeBuilder::new("iq")
                    .attr("type", "result")
                    .attr("id", &id)
                    .attr("from", &group)
                    .children([NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("subject", "Test Group")
                        .attr("addressing_mode", "pn")
                        .children(
                            roster
                                .iter()
                                .map(|jid| NodeBuilder::new("participant").attr("jid", jid).build())
                                .collect::<Vec<_>>(),
                        )
                        .build()])
                    .build();
                crate::test_utils::answer_iq(&outcome.client, &id, &response).await;
                roster.clone()
            } else {
                crate::test_utils::answer_iq(&outcome.client, &id, &iq_result(&id, &group)).await;
                patched.clone()
            };
            let info = query.await.unwrap().unwrap();
            assert_eq!(info.participants, expected);
            let blob = outcome
                .client
                .persistence_manager
                .backend()
                .get_group_metadata(&group.to_string())
                .await
                .unwrap()
                .unwrap();
            let persisted: GroupRoutingInfo = serde_json::from_slice(&blob).unwrap();
            assert_eq!(persisted.participants, expected);
            assert_eq!(outcome.transport.sent().len(), 2);

            let warm = outcome.client.groups().routing_info(&group).await.unwrap();
            assert_eq!(warm.participants, expected);
            assert_eq!(
                outcome.transport.sent().len(),
                2,
                "the validated roster is warm and sends no further query"
            );
        }
    }

    #[tokio::test]
    async fn voluntary_remove_after_cold_add_stays_disk_only_until_routing_validates() {
        use wacore_binary::builder::NodeBuilder;

        let group: Jid = "120363000000000984@g.us".parse().unwrap();
        let a = Jid::pn("15555550401");
        let departed = Jid::pn("15555550409");
        let b = Jid::pn("15555550402");
        let case: VoluntaryAddCase = (
            VoluntaryAddSeed::Cold,
            AddressingMode::Pn,
            VoluntaryAddExpect::Patched,
            vec![a.clone(), departed.clone()],
            vec![b.clone()],
            None,
        );
        let outcome = run_voluntary_add(&case, &group).await;
        assert_voluntary_case(&case, &outcome);

        let removed = remove_participants_roundtrip(
            &outcome.client,
            &outcome.transport,
            &group,
            std::slice::from_ref(&b),
            &[(b.clone(), None, None)],
            1,
        )
        .await;
        assert!(removed.iter().all(|result| result.is_ok()));
        let blob = outcome
            .client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .unwrap();
        let persisted: GroupRoutingInfo = serde_json::from_slice(&blob).unwrap();
        assert_eq!(persisted.participants, vec![a.clone(), departed.clone()]);
        assert!(outcome.client.get_group_cache().get(&group).await.is_none());
        assert_eq!(outcome.transport.sent().len(), 2);

        let query = {
            let client = Arc::clone(&outcome.client);
            let group = group.clone();
            tokio::spawn(async move { client.groups().routing_info(&group).await })
        };
        let id = pending_group_query(&outcome.transport, 2).await;
        let sent = crate::test_utils::decode_sent_iq(&outcome.transport, 2).await;
        assert_eq!(
            sent.get()
                .get_optional_child("query")
                .unwrap()
                .attrs()
                .optional_string("phash")
                .as_deref(),
            Some(
                wacore::messages::MessageUtils::participant_list_hash(&[
                    a.clone(),
                    departed.clone()
                ])
                .unwrap()
                .as_str()
            ),
            "the first routing read must send the disk roster phash"
        );
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", &id)
            .attr("from", &group)
            .children([NodeBuilder::new("group")
                .attr("id", group.to_string())
                .attr("subject", "Test Group")
                .attr("addressing_mode", "pn")
                .children([NodeBuilder::new("participant").attr("jid", &a).build()])
                .build()])
            .build();
        crate::test_utils::answer_iq(&outcome.client, &id, &response).await;
        let info = query.await.unwrap().unwrap();
        assert_eq!(info.participants, vec![a.clone()]);
        let blob = outcome
            .client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .unwrap();
        let persisted: GroupRoutingInfo = serde_json::from_slice(&blob).unwrap();
        assert_eq!(persisted.participants, vec![a.clone()]);
        assert_eq!(outcome.transport.sent().len(), 3);

        let warm = outcome.client.groups().routing_info(&group).await.unwrap();
        assert_eq!(warm.participants, vec![a]);
        assert_eq!(outcome.transport.sent().len(), 3);
    }

    #[tokio::test]
    async fn notification_add_after_cold_add_stays_disk_only_until_routing_validates() {
        use wacore_binary::builder::NodeBuilder;

        let group: Jid = "120363000000000985@g.us".parse().unwrap();
        let a = Jid::pn("15555550501");
        let departed = Jid::pn("15555550509");
        let b = Jid::pn("15555550502");
        let c = Jid::pn("15555550503");
        let case: VoluntaryAddCase = (
            VoluntaryAddSeed::Cold,
            AddressingMode::Pn,
            VoluntaryAddExpect::Patched,
            vec![a.clone(), departed.clone()],
            vec![b.clone()],
            None,
        );
        let outcome = run_voluntary_add(&case, &group).await;
        assert_voluntary_case(&case, &outcome);

        let notification = Arc::try_unwrap(crate::test_utils::node_to_owned_ref(
            &NodeBuilder::new("notification")
                .attr("type", "w:gp2")
                .attr("from", group.to_string())
                .attr("id", "cold-add-then-notify-add")
                .attr("offline", "1")
                .children([NodeBuilder::new("add")
                    .children([NodeBuilder::new("participant").attr("jid", &c).build()])
                    .build()])
                .build(),
        ))
        .unwrap();
        outcome.client.process_node(Arc::new(notification)).await;

        let blob = outcome
            .client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .unwrap();
        let persisted: GroupRoutingInfo = serde_json::from_slice(&blob).unwrap();
        assert_eq!(
            persisted.participants,
            vec![a.clone(), departed.clone(), b.clone(), c.clone()]
        );
        assert!(outcome.client.get_group_cache().get(&group).await.is_none());
        // The notification ACK leaves through a worker, so frame 1 is not
        // guaranteed to have reached the transport yet. Wait for that exact
        // frame and identify it before counting frames.
        let ack = crate::test_utils::decode_sent_iq(&outcome.transport, 1).await;
        let ack = ack.get();
        assert!(ack.tag == "ack");
        assert_eq!(
            ack.attrs().optional_string("id").as_deref(),
            Some("cold-add-then-notify-add")
        );
        assert_eq!(
            ack.attrs().optional_string("class").as_deref(),
            Some("notification")
        );
        assert_eq!(outcome.transport.sent().len(), 2);

        let query = {
            let client = Arc::clone(&outcome.client);
            let group = group.clone();
            tokio::spawn(async move { client.groups().routing_info(&group).await })
        };
        let id = pending_group_query(&outcome.transport, 2).await;
        let sent = crate::test_utils::decode_sent_iq(&outcome.transport, 2).await;
        assert_eq!(
            sent.get()
                .get_optional_child("query")
                .unwrap()
                .attrs()
                .optional_string("phash")
                .as_deref(),
            Some(
                wacore::messages::MessageUtils::participant_list_hash(&[
                    a.clone(),
                    departed.clone(),
                    b.clone(),
                    c.clone()
                ])
                .unwrap()
                .as_str()
            ),
            "the first routing read must send the disk roster phash"
        );
        let roster = vec![a.clone(), b.clone(), c.clone()];
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", &id)
            .attr("from", &group)
            .children([NodeBuilder::new("group")
                .attr("id", group.to_string())
                .attr("subject", "Test Group")
                .attr("addressing_mode", "pn")
                .children(
                    roster
                        .iter()
                        .map(|jid| NodeBuilder::new("participant").attr("jid", jid).build())
                        .collect::<Vec<_>>(),
                )
                .build()])
            .build();
        crate::test_utils::answer_iq(&outcome.client, &id, &response).await;
        let info = query.await.unwrap().unwrap();
        assert_eq!(info.participants, roster);
        let blob = outcome
            .client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .unwrap();
        let persisted: GroupRoutingInfo = serde_json::from_slice(&blob).unwrap();
        assert_eq!(persisted.participants, roster);
        assert_eq!(outcome.transport.sent().len(), 3);

        let warm = outcome.client.groups().routing_info(&group).await.unwrap();
        assert_eq!(warm.participants, roster);
        assert_eq!(outcome.transport.sent().len(), 3);
    }

    #[tokio::test]
    async fn voluntary_add_persistence_outcomes_by_seed() {
        use AddressingMode::{Lid, Pn};
        use VoluntaryAddExpect::{FailedWrite, KeptInitial, NoSnapshot, Patched};
        use VoluntaryAddSeed::{Absent, Cold, Corrupt, FailedRead, Tombstone, Warm};

        let p1 = Jid::pn("15555550101");
        let p2 = Jid::pn("15555550102");
        // One PN add against every seed. A failed write keeps the old blob,
        // marks it unusable, and leaves a cold source cold while a warm
        // source retains its patched roster. Expectations derive in assert.
        let seeds = [
            (Warm, Patched),
            (Absent, NoSnapshot),
            (Tombstone, KeptInitial),
            (Corrupt, NoSnapshot),
            (FailedRead, NoSnapshot),
            (VoluntaryAddSeed::FailedWrite, FailedWrite),
            (VoluntaryAddSeed::WarmFailedWrite, FailedWrite),
        ];
        for (index, (seed, expect)) in seeds.into_iter().enumerate() {
            let initial = if matches!(seed, Absent) {
                vec![]
            } else {
                vec![p1.clone()]
            };
            let case: VoluntaryAddCase = (seed, Pn, expect, initial, vec![p2.clone()], None);
            let group: Jid = format!("120363000000000{:03}@g.us", 960 + index)
                .parse()
                .unwrap();
            let outcome = run_voluntary_add(&case, &group).await;
            assert_voluntary_case(&case, &outcome);
            if matches!(seed, Warm | VoluntaryAddSeed::WarmFailedWrite) {
                let info = outcome.client.groups().routing_info(&group).await.unwrap();
                assert_eq!(info.participants, vec![p1.clone(), p2.clone()]);
                assert_eq!(
                    outcome.transport.sent().len(),
                    1,
                    "the warm routing read sends no query"
                );
            }
            if matches!(
                seed,
                VoluntaryAddSeed::FailedWrite | VoluntaryAddSeed::WarmFailedWrite
            ) {
                recovery_state::blob_forget(&outcome.client, &group);
            }
        }

        let l1 = Jid::lid("100000000000201");
        let l2 = Jid::lid("100000000000202");
        let l3 = Jid::lid("100000000000203");
        let partial: VoluntaryAddCase = (
            Cold,
            Lid,
            Patched,
            vec![l1],
            vec![l2.clone(), l3.clone()],
            Some(vec![
                (l2, Some(Jid::pn("15555550202")), None),
                (l3, Some(Jid::pn("15555550203")), Some("403")),
            ]),
        );
        let group: Jid = "120363000000000967@g.us".parse().unwrap();
        assert_voluntary_case(&partial, &run_voluntary_add(&partial, &group).await);

        let rejected: VoluntaryAddCase = (
            Cold,
            Pn,
            KeptInitial,
            vec![p1],
            vec![p2.clone()],
            Some(vec![(p2, None, Some("403"))]),
        );
        let group: Jid = "120363000000000968@g.us".parse().unwrap();
        assert_voluntary_case(&rejected, &run_voluntary_add(&rejected, &group).await);
    }

    #[tokio::test]
    async fn voluntary_add_failed_write_marks_blob_until_routing_replaces_it() {
        use wacore_binary::builder::NodeBuilder;

        let group: Jid = "120363000000000983@g.us".parse().unwrap();
        let a = Jid::pn("15555550301");
        let b = Jid::pn("15555550302");
        let c = Jid::pn("15555550303");
        let first: VoluntaryAddCase = (
            VoluntaryAddSeed::WarmFailedWrite,
            AddressingMode::Pn,
            VoluntaryAddExpect::FailedWrite,
            vec![a.clone()],
            vec![b.clone()],
            None,
        );
        let outcome = run_voluntary_add(&first, &group).await;
        assert_voluntary_case(&first, &outcome);
        assert!(outcome.tombstoned);

        // Evict L1 only. The failed write disabled in the runner, so the
        // next accepted add runs against a marked stale blob and must not
        // patch it.
        outcome.client.get_group_cache().invalidate(&group).await;
        let second = add_participants_roundtrip(
            &outcome.client,
            &outcome.transport,
            &group,
            std::slice::from_ref(&c),
            &[(c.clone(), None, None)],
            1,
        )
        .await;
        assert!(second.iter().all(|result| result.is_ok()));
        let blob = outcome
            .client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .unwrap();
        let persisted: GroupRoutingInfo = serde_json::from_slice(&blob).unwrap();
        assert_eq!(persisted.participants, vec![a.clone()]);
        assert!(outcome.client.get_group_cache().get(&group).await.is_none());
        assert!(recovery_state::blob_contains(&outcome.client, &group));

        // The next routing read sends no phash from the marked blob. The
        // authoritative reply holding both added participants replaces the
        // persisted roster and clears the mark on durable replacement.
        let query = {
            let client = Arc::clone(&outcome.client);
            let group = group.clone();
            tokio::spawn(async move { client.groups().routing_info(&group).await })
        };
        let id = pending_group_query(&outcome.transport, 2).await;
        let sent = crate::test_utils::decode_sent_iq(&outcome.transport, 2).await;
        assert!(
            sent.get()
                .get_optional_child("query")
                .unwrap()
                .attrs()
                .optional_string("phash")
                .is_none(),
            "a marked stale blob must not supply the routing phash"
        );
        let roster = vec![a.clone(), b.clone(), c.clone()];
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", &id)
            .attr("from", &group)
            .children([NodeBuilder::new("group")
                .attr("id", group.to_string())
                .attr("subject", "Test Group")
                .attr("addressing_mode", "pn")
                .children(
                    roster
                        .iter()
                        .map(|jid| NodeBuilder::new("participant").attr("jid", jid).build())
                        .collect::<Vec<_>>(),
                )
                .build()])
            .build();
        crate::test_utils::answer_iq(&outcome.client, &id, &response).await;
        let info = query.await.unwrap().unwrap();
        assert_eq!(info.participants, roster);
        let blob = outcome
            .client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .unwrap();
        let persisted: GroupRoutingInfo = serde_json::from_slice(&blob).unwrap();
        assert_eq!(persisted.participants, roster);
        assert!(
            !recovery_state::blob_contains(&outcome.client, &group),
            "the durable replacement clears the mark"
        );
        assert_eq!(outcome.transport.sent().len(), 3);

        let warm = outcome.client.groups().routing_info(&group).await.unwrap();
        assert_eq!(warm.participants, roster);
        assert_eq!(outcome.transport.sent().len(), 3);
    }

    #[tokio::test]
    async fn voluntary_add_invalidates_on_addressing_mode_mismatch() {
        use AddressingMode::{Lid, Pn};
        use VoluntaryAddExpect::{NoSnapshot, Patched};
        use VoluntaryAddSeed::Cold;

        let p1 = Jid::pn("15555550101");
        let p2 = Jid::pn("15555550102");
        let l1 = Jid::lid("100000000000201");
        let l2 = Jid::lid("100000000000202");
        let l3 = Jid::lid("100000000000203");
        // A mismatched accepted entry invalidates instead of publishing a
        // mixed roster, while the caller still sees its successful result.
        // Rows are `(mode, initial, requested, responded override)`.
        let mismatched = [
            (
                Pn,
                vec![p1.clone()],
                vec![l2.clone()],
                Some(vec![(l2.clone(), Some(p2.clone()), None)]),
            ),
            (Lid, vec![l1.clone()], vec![p2.clone()], None),
            (
                Lid,
                vec![l1.clone()],
                vec![l2.clone()],
                Some(vec![(l2.clone(), Some(l3.clone()), None)]),
            ),
        ];
        for (index, (mode, initial, requested, responded)) in mismatched.into_iter().enumerate() {
            let case: VoluntaryAddCase = (Cold, mode, NoSnapshot, initial, requested, responded);
            let group: Jid = format!("120363000000000{:03}@g.us", 970 + index)
                .parse()
                .unwrap();
            assert_voluntary_case(&case, &run_voluntary_add(&case, &group).await);
        }

        // A rejected mismatched entry alone does not block a compatible patch.
        let compatible: VoluntaryAddCase = (
            Cold,
            Pn,
            Patched,
            vec![p1],
            vec![p2.clone(), l3.clone()],
            Some(vec![
                (p2, None, None),
                (l3, Some(Jid::pn("15555550203")), Some("403")),
            ]),
        );
        let group: Jid = "120363000000000973@g.us".parse().unwrap();
        assert_voluntary_case(&compatible, &run_voluntary_add(&compatible, &group).await);
    }

    /// Clients in one process can have separate stores: one's successful write
    /// must not clear another's mark.
    #[tokio::test]
    async fn the_mark_belongs_to_one_store() {
        let a = crate::test_utils::create_test_client().await;
        let b = crate::test_utils::create_test_client().await;
        let group: Jid = "120363000000000980@g.us".parse().unwrap();
        recovery_state::blob_remember(&a, &group);
        assert!(!recovery_state::blob_contains(&b, &group));
        recovery_state::blob_forget(&b, &group);
        assert!(recovery_state::blob_contains(&a, &group));
        recovery_state::blob_forget(&a, &group);
    }

    #[tokio::test]
    async fn recovery_duty_does_not_transfer_to_a_recreated_backend() {
        let group: Jid = "120363000000000981@g.us".parse().unwrap();
        {
            let client = crate::test_utils::create_test_client().await;
            recovery_state::rotation_remember(&client, &group);
            recovery_state::blob_remember(&client, &group);
            assert!(recovery_state::rotation_contains(&client, &group));
            assert!(recovery_state::blob_contains(&client, &group));
        }
        let client = crate::test_utils::create_test_client().await;
        assert!(!recovery_state::rotation_contains(&client, &group));
        assert!(!recovery_state::blob_contains(&client, &group));
    }

    #[test]
    fn groups_dirty_proofs_never_reuse_a_sequence_and_name_the_snapshot() {
        let registry = Arc::new(GroupMetadataRegistry::default());
        let group: Jid = "120363000000000981@g.us".parse().unwrap();
        let snapshot = Arc::new(GroupRoutingInfo::new(
            vec![Jid::pn("15555550101")],
            AddressingMode::Pn,
        ));
        let other = Arc::new(GroupRoutingInfo::new(
            vec![Jid::pn("15555550102")],
            AddressingMode::Pn,
        ));

        // A proof for one snapshot allocation cannot spare another one, and
        // the failed confirm consumes it.
        let first = registry.note_groups_dirty();
        registry.record_group_server_refresh(&group, first, Arc::downgrade(&snapshot));
        let peeked = registry
            .peek_group_server_refresh(&group, first)
            .expect("the recorded proof covers its notice");
        assert!(!registry.confirm_group_server_refresh(&group, &peeked, &other));
        assert!(registry.peek_group_server_refresh(&group, first).is_none());
        registry.finish_groups_dirty(first);
        assert!(
            registry.lock_inner().is_none(),
            "the inner state is released with the last notice"
        );

        // A query that captured the finished notice publishes after a later
        // notice starts. Its capture must not register against the later
        // notice, whose sequence is higher even though the tracker dropped.
        let second = registry.note_groups_dirty();
        assert!(second > first, "sequences never reset with the tracker");
        registry.record_group_server_refresh(&group, first, Arc::downgrade(&snapshot));
        assert!(registry.peek_group_server_refresh(&group, second).is_none());
        registry.finish_groups_dirty(second);
        assert!(registry.lock_inner().is_none());

        // The same allocation with a capture at the notice confirms twice,
        // for duplicate drain turns of one notice, until finish releases it.
        let third = registry.note_groups_dirty();
        registry.record_group_server_refresh(&group, third, Arc::downgrade(&snapshot));
        for _ in 0..2 {
            let peeked = registry
                .peek_group_server_refresh(&group, third)
                .expect("the proof stays valid until the notice finishes");
            assert!(registry.confirm_group_server_refresh(&group, &peeked, &snapshot));
        }
        registry.finish_groups_dirty(third);
        assert!(registry.lock_inner().is_none());
    }

    #[test]
    fn groups_dirty_sequence_waits_for_registration_lock() {
        let registry = Arc::new(GroupMetadataRegistry::default());
        let group: Jid = "120363000000000981@g.us".parse().unwrap();
        let snapshot = Arc::new(GroupRoutingInfo::new(
            vec![Jid::pn("15555550101")],
            AddressingMode::Pn,
        ));
        let locked = registry.lock_inner();
        assert!(
            locked
                .as_ref()
                .and_then(|inner| inner.groups_dirty.as_ref())
                .is_none(),
            "a fresh registry holds no notice yet"
        );
        // The note thread signals before it calls in. Registration then
        // cannot land in this registry while the guard above is held, on
        // any schedule, so this registry tracker is the observable to
        // watch. The process-wide sequence is not an observable here.
        // Independent clients advance it in parallel. Watching it made
        // the outcome depend on their timing, and waiting fixed
        // durations for the note thread to run made it depend on the
        // scheduler as well.
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let note_registry = Arc::clone(&registry);
        let note = std::thread::spawn(move || {
            let _ = started_tx.send(());
            note_registry.note_groups_dirty()
        });
        started_rx.recv().expect("the note thread starts");
        assert!(
            locked
                .as_ref()
                .and_then(|inner| inner.groups_dirty.as_ref())
                .is_none(),
            "registration waits for the registry lock this test holds"
        );
        drop(locked);
        let seq = note.join().unwrap();
        assert_ne!(seq, 0, "registration issues a real sequence");
        // Registration completed before the call returned its sequence.
        // A capture that learned this sequence while registration was
        // pending records through the same lock, so it finds the
        // tracker when it records its proof.
        registry.record_group_server_refresh(&group, seq, Arc::downgrade(&snapshot));
        let peeked = registry
            .peek_group_server_refresh(&group, seq)
            .expect("a capture of the new sequence records its proof after registration");
        assert!(registry.confirm_group_server_refresh(&group, &peeked, &snapshot));
        registry.finish_groups_dirty(seq);
    }

    #[test]
    fn groups_dirty_proof_confirms_reread_of_same_publication_only() {
        let registry = Arc::new(GroupMetadataRegistry::default());
        let group: Jid = "120363000000000981@g.us".parse().unwrap();
        let members = vec![Jid::pn("15555550101")];
        let snapshot = Arc::new(GroupRoutingInfo::new(members.clone(), AddressingMode::Pn));

        let notice = registry.note_groups_dirty();
        registry.record_group_server_refresh(&group, notice, Arc::downgrade(&snapshot));

        // A custom cache deserializes a fresh value on every read. That
        // reread still carries the publication, so the proof confirms it.
        let reread_bytes = serde_json::to_vec(&*snapshot).unwrap();
        let reread: GroupRoutingInfo = serde_json::from_slice(&reread_bytes).unwrap();
        let reread = Arc::new(reread);
        let peeked = registry
            .peek_group_server_refresh(&group, notice)
            .expect("the recorded proof covers its notice");
        assert!(
            registry.confirm_group_server_refresh(&group, &peeked, &reread),
            "a serialized reread of the same publication must confirm"
        );

        // The original Arc leaving scope must not take the proof with it.
        // A custom cache holds only bytes, so confirmation cannot depend
        // on upgrading the published Arc.
        drop(snapshot);
        let peeked = registry
            .peek_group_server_refresh(&group, notice)
            .expect("the confirmed proof stays for duplicate drain turns");
        assert!(
            registry.confirm_group_server_refresh(&group, &peeked, &reread),
            "a serialized reread must confirm after the original Arc is gone"
        );

        // A distinct publication with identical roster content is a local
        // replacement, not the publication the proof recorded.
        let replacement = Arc::new(GroupRoutingInfo::new(members, AddressingMode::Pn));
        let peeked = registry
            .peek_group_server_refresh(&group, notice)
            .expect("the confirmed proof stays for duplicate drain turns");
        assert!(
            !registry.confirm_group_server_refresh(&group, &peeked, &replacement),
            "identical content from a new publication must not confirm"
        );
        assert!(registry.peek_group_server_refresh(&group, notice).is_none());
        registry.finish_groups_dirty(notice);
    }

    /// Two processes sharing one cache each mint small counters, so the
    /// counter alone cannot name a publication across processes. A proof
    /// whose original Arc is gone must reject a reread from another
    /// namespace, and must reject a legacy counter-only reread, while a
    /// reread carrying the same namespace and counter still confirms.
    #[test]
    fn groups_dirty_proof_rejects_counter_collision_without_live_snapshot() {
        fn crafted(user: &str, namespace: u64, counter: u64) -> Arc<GroupRoutingInfo> {
            let base = GroupRoutingInfo::new(vec![Jid::pn(user)], AddressingMode::Pn);
            let mut value: serde_json::Value = serde_json::to_value(&base).unwrap();
            value["publication_token"] = serde_json::json!(counter);
            value["publication_namespace"] = serde_json::json!(namespace);
            let bytes = serde_json::to_string(&value).unwrap();
            Arc::new(serde_json::from_str::<GroupRoutingInfo>(&bytes).unwrap())
        }

        let run_case = |proof_namespace: u64, other_namespace: u64, other_user: &str| -> bool {
            let registry = Arc::new(GroupMetadataRegistry::default());
            let group: Jid = "120363000000000981@g.us".parse().unwrap();
            let notice = registry.note_groups_dirty();
            let proof_snapshot = crafted("15555550101", proof_namespace, 77);
            registry.record_group_server_refresh(&group, notice, Arc::downgrade(&proof_snapshot));
            // The published Arc is gone, as with a bytes-only custom cache.
            drop(proof_snapshot);
            let peeked = registry
                .peek_group_server_refresh(&group, notice)
                .expect("the recorded proof covers its notice");
            assert!(
                peeked.upgrade().is_none(),
                "the scenario needs the live snapshot gone"
            );
            let other = crafted(other_user, other_namespace, 77);
            let confirmed = registry.confirm_group_server_refresh(&group, &peeked, &other);
            registry.finish_groups_dirty(notice);
            confirmed
        };

        assert!(
            run_case(111, 111, "15555550101"),
            "a reread of the same namespace and counter must confirm"
        );
        assert!(
            !run_case(111, 222, "15555550102"),
            "the same counter from another process namespace must not confirm"
        );
        assert!(
            !run_case(0, 0, "15555550102"),
            "a legacy counter-only reread must not confirm without the live snapshot"
        );
    }

    #[test]
    fn publish_failure_reason_keeps_categories_without_raw_text() {
        use wacore::store::error::StoreError;

        let jid: Jid = "15550009999@s.whatsapp.net".parse().unwrap();
        let validation = GroupMetadataStoreError::Persist {
            jid: jid.clone(),
            source: StoreError::Validation("synthetic backend secret 15550009999".into()),
        };
        let reason = publish_failure_reason(&validation);
        assert_eq!(reason, "validation");
        assert!(!reason.contains("15550009999"), "{reason}");
        assert!(!reason.contains("synthetic backend secret"), "{reason}");

        let io = GroupMetadataStoreError::Persist {
            jid: jid.clone(),
            source: StoreError::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "synthetic backend secret",
            )),
        };
        let reason = publish_failure_reason(&io);
        assert!(reason.contains("PermissionDenied"), "{reason}");
        assert!(!reason.contains("synthetic backend secret"), "{reason}");

        let database = GroupMetadataStoreError::Persist {
            jid: jid.clone(),
            source: StoreError::Database(Box::new(std::io::Error::other(
                "synthetic backend secret",
            ))),
        };
        let reason = publish_failure_reason(&database);
        assert_eq!(reason, "database");
        assert!(!reason.contains("synthetic backend secret"), "{reason}");

        let serialize_source =
            serde_json::from_slice::<serde_json::Value>(b"not json").unwrap_err();
        let serialize = GroupMetadataStoreError::Serialize {
            jid: jid.clone(),
            source: serialize_source,
        };
        let reason = publish_failure_reason(&serialize);
        assert_eq!(reason, "serialization");
        assert!(!reason.contains("15550009999"), "{reason}");
    }

    #[test]
    fn groups_dirty_proofs_are_bounded_while_a_notice_is_outstanding() {
        let registry = Arc::new(GroupMetadataRegistry::default());
        let snapshot = Arc::new(GroupRoutingInfo::new(
            vec![Jid::pn("15555550101")],
            AddressingMode::Pn,
        ));
        let notice = registry.note_groups_dirty();

        // A drain held open by one group must not let refreshes for many
        // unrelated groups grow the proof map without bound.
        for i in 0..96 {
            let jid: Jid = format!("120363000000002{i:03}@g.us").parse().unwrap();
            registry.record_group_server_refresh(&jid, notice, Arc::downgrade(&snapshot));
        }
        let tracked = {
            let inner = registry.lock_inner();
            inner
                .as_ref()
                .and_then(|inner| inner.groups_dirty.as_ref())
                .expect("the outstanding notice keeps its tracker")
                .refreshed
                .len()
        };
        assert!(tracked <= 64, "proofs must stay bounded, grew to {tracked}");

        // Replacement of a tracked key still works at the bound, and an
        // untracked group has no proof to spare it.
        let first: Jid = "120363000000002000@g.us".parse().unwrap();
        let replacement = Arc::new(GroupRoutingInfo::new(
            vec![Jid::pn("15555550102")],
            AddressingMode::Pn,
        ));
        registry.record_group_server_refresh(&first, notice, Arc::downgrade(&replacement));
        let peeked = registry
            .peek_group_server_refresh(&first, notice)
            .expect("a tracked key can still replace its proof");
        assert!(
            peeked
                .upgrade()
                .is_some_and(|live| Arc::ptr_eq(&live, &replacement))
        );
        let untracked: Jid = "120363000000002095@g.us".parse().unwrap();
        assert!(
            registry
                .peek_group_server_refresh(&untracked, notice)
                .is_none()
        );

        registry.finish_groups_dirty(notice);
        assert!(registry.lock_inner().is_none());
    }

    #[test]
    fn registry_inner_releases_only_when_flights_bulk_and_notices_retire() {
        assert!(
            size_of::<GroupMetadataRegistry>()
                <= size_of::<std::sync::Mutex<HashMap<Jid, Arc<MetadataFlight>>>>(),
            "the lazy registry must not exceed the original inline layout"
        );
        let registry = Arc::new(GroupMetadataRegistry::default());
        let group: Jid = "120363000000000982@g.us".parse().unwrap();
        assert_eq!(registry.len(), 0);
        assert!(registry.peek_group_server_refresh(&group, 1).is_none());
        assert!(
            registry.lock_inner().is_none(),
            "read-only probes must not allocate the inner state"
        );

        // Flights retire first, the bulk tenant second, the notice last.
        let MetadataClaim::Leader(lease) = registry.claim(&group) else {
            panic!("the first caller leads");
        };
        let bulk = registry.begin_bulk_refresh();
        let notice = registry.note_groups_dirty();
        drop(lease);
        assert!(
            registry.lock_inner().is_some(),
            "bulk and notice tenancy keep the inner state"
        );
        drop(bulk);
        assert!(
            registry.lock_inner().is_some(),
            "the outstanding notice keeps the inner state"
        );
        registry.finish_groups_dirty(notice);
        assert!(
            registry.lock_inner().is_none(),
            "all retired, state released"
        );

        // The notice retires first, the bulk tenant second, the flight last.
        let MetadataClaim::Leader(lease) = registry.claim(&group) else {
            panic!("the first caller leads again");
        };
        let bulk = registry.begin_bulk_refresh();
        let notice = registry.note_groups_dirty();
        registry.finish_groups_dirty(notice);
        assert!(
            registry.lock_inner().is_some(),
            "flight and bulk tenancy keep the inner state"
        );
        drop(bulk);
        assert!(
            registry.lock_inner().is_some(),
            "the in-flight claim keeps the inner state"
        );
        drop(lease);
        assert!(
            registry.lock_inner().is_none(),
            "all retired, state released"
        );
    }

    #[tokio::test]
    async fn a_failed_invalidation_delete_is_remembered_until_one_succeeds() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};

        let (mut probe, _) = ProbeBackend::new();
        let failing = Arc::new(AtomicBool::new(true));
        probe.fail_before_method = Some(("delete_group_metadata", failing.clone()));
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        let group: Jid = "120363000000000978@g.us".parse().unwrap();

        client.lock_group_metadata(&group).await.invalidate().await;
        assert!(recovery_state::blob_contains(&client, &group));

        failing.store(false, Ordering::Relaxed);
        client.lock_group_metadata(&group).await.invalidate().await;
        assert!(!recovery_state::blob_contains(&client, &group));
    }

    /// A warm snapshot can predate mappings learned since it was published.
    /// A Refresh that the server answers with not-modified must enrich its
    /// copy from the mapping cache rather than serve stale LIDs.
    #[tokio::test]
    async fn routing_info_not_modified_enriches_warm_snapshot() {
        use crate::lid_pn_cache::{LearningSource, LidPnEntry};

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group = description_test_group();
        let participants = vec![Jid::lid("100000000000101"), Jid::lid("100000000000102")];
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    participants.clone(),
                    AddressingMode::Lid,
                )),
            )
            .await;
        // Learned after the snapshot was published, e.g. from an inbound
        // message carrying both identifiers.
        client
            .lid_pn_cache
            .add(&LidPnEntry::new(
                participants[0].user.to_string(),
                "15555550101",
                LearningSource::Usync,
            ))
            .await;
        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .routing_info_with_freshness(&group, crate::cache::Freshness::Refresh)
                    .await
            })
        };
        let id = pending_group_query(&transport, 0).await;
        crate::test_utils::answer_iq(&client, &id, &iq_result(&id, &group)).await;
        let info = query.await.unwrap().unwrap();
        assert_eq!(
            info.phone_jid_for_lid_user(&participants[0].user),
            Some(&Jid::pn("15555550101")),
            "the warm snapshot must gain the mapping learned since it was cached"
        );
        assert!(info.phone_jid_for_lid_user(&participants[1].user).is_none());
        assert!(Arc::ptr_eq(
            &info,
            &client.groups().routing_info(&group).await.unwrap()
        ));
    }

    #[tokio::test]
    async fn routing_info_pn_group_does_not_backfill_lid_aliases() {
        use crate::lid_pn_cache::{LearningSource, LidPnEntry};
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group = description_test_group();
        let lid = Jid::lid("100000000000101");
        client
            .lid_pn_cache
            .add(&LidPnEntry::new(
                lid.user.to_string(),
                "15555550101",
                LearningSource::Usync,
            ))
            .await;
        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().routing_info(&group).await })
        };
        let id = pending_group_query(&transport, 0).await;
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", &id)
            .attr("from", &group)
            .children([NodeBuilder::new("group")
                .attr("id", group.to_string())
                .attr("subject", "PN group")
                .attr("addressing_mode", "pn")
                .children([NodeBuilder::new("participant").attr("jid", &lid).build()])
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &id, &response).await;
        let info = query.await.unwrap().unwrap();
        assert_eq!(info.addressing_mode, AddressingMode::Pn);
        assert_eq!(info.participants, vec![lid.clone()]);
        assert!(info.phone_jid_for_lid_user(&lid.user).is_none());
        assert_eq!(transport.sent().len(), 1);
    }

    #[test]
    fn test_extract_invite_code() {
        // Pattern 3: most common
        assert_eq!(
            extract_invite_code("https://chat.whatsapp.com/AbCdEfGh").unwrap(),
            "AbCdEfGh"
        );
        assert_eq!(
            extract_invite_code("http://chat.whatsapp.com/AbCdEfGh").unwrap(),
            "AbCdEfGh"
        );

        // With query params
        assert_eq!(
            extract_invite_code("https://chat.whatsapp.com/AbCdEfGh?fbclid=123&utm_source=x")
                .unwrap(),
            "AbCdEfGh"
        );

        // Trailing slash
        assert_eq!(
            extract_invite_code("https://chat.whatsapp.com/AbCdEfGh/").unwrap(),
            "AbCdEfGh"
        );

        // Pattern 2: /invite/ prefix
        assert_eq!(
            extract_invite_code("https://chat.whatsapp.com/invite/AbCdEfGh").unwrap(),
            "AbCdEfGh"
        );
        assert_eq!(
            extract_invite_code("https://chat.whatsapp.com/invite/AbCdEfGh?utm=test").unwrap(),
            "AbCdEfGh"
        );

        // Pattern 1: web.whatsapp.com/accept?code=
        assert_eq!(
            extract_invite_code("https://web.whatsapp.com/accept?code=AbCdEfGh").unwrap(),
            "AbCdEfGh"
        );
        assert_eq!(
            extract_invite_code("https://web.whatsapp.com/accept/?code=AbCdEfGh&other=1").unwrap(),
            "AbCdEfGh"
        );

        // Pattern 4: deep link
        assert_eq!(
            extract_invite_code("whatsapp://chat/?code=AbCdEfGh").unwrap(),
            "AbCdEfGh"
        );
        assert_eq!(
            extract_invite_code("whatsapp://chat?code=AbCdEfGh&extra=y").unwrap(),
            "AbCdEfGh"
        );

        // Bare code
        assert_eq!(extract_invite_code("AbCdEfGh").unwrap(), "AbCdEfGh");
        assert_eq!(extract_invite_code("AbCdEfGh/").unwrap(), "AbCdEfGh");

        // Whitespace
        assert_eq!(extract_invite_code("  AbCdEfGh  ").unwrap(), "AbCdEfGh");

        // Empty / malformed inputs return None
        assert!(extract_invite_code("").is_none());
        assert!(extract_invite_code("   ").is_none());
        assert!(extract_invite_code("https://chat.whatsapp.com/").is_none());
        assert!(extract_invite_code("https://chat.whatsapp.com/invite/").is_none());
        assert!(extract_invite_code("whatsapp://chat/?code=").is_none());
        assert!(extract_invite_code("whatsapp://chat/?code=&other=1").is_none());
    }

    #[test]
    fn invite_links_use_the_code_from_the_supported_url() {
        for (input, expected) in [
            ("HTTPS://CHAT.WHATSAPP.COM/AbCdEfGh", "AbCdEfGh"),
            ("Http://Chat.WhatsApp.Com/invite/AbCdEfGh/", "AbCdEfGh"),
            ("https://chat.whatsapp.com/AbCdEfGh#section", "AbCdEfGh"),
            (
                "https://chat.whatsapp.com/AbCdEfGh/?utm=test#section",
                "AbCdEfGh",
            ),
            ("https://chat.whatsapp.com/AbCdEfGh?code=Other", "AbCdEfGh"),
            (
                "https://chat.whatsapp.com/AbCdEfGh#section?code=Other",
                "AbCdEfGh",
            ),
            (
                "HTTPS://WEB.WHATSAPP.COM/accept/?code=AbCdEfGh#section",
                "AbCdEfGh",
            ),
            ("WHATSAPP://CHAT/?code=AbCdEfGh&other=1", "AbCdEfGh"),
            ("web.whatsapp.com/accept?code=AbCdEfGh", "AbCdEfGh"),
        ] {
            assert_eq!(extract_invite_code(input), Some(expected), "{input}");
        }
    }

    #[test]
    fn invite_links_reject_unrecognized_or_empty_urls() {
        for input in [
            "https://example.com/accept?code=AbCdEfGh",
            "https://web.whatsapp.com.example.com/accept?code=AbCdEfGh",
            "https://chat.whatsapp.com@example.com/AbCdEfGh?code=Other",
            "ftp://chat.whatsapp.com/AbCdEfGh",
            "whatsapp://send/?code=AbCdEfGh",
            "https://chat.whatsapp.com/#section",
            "https://chat.whatsapp.com/?code=AbCdEfGh",
            "https://web.whatsapp.com/accept#section?code=AbCdEfGh",
            "https://web.whatsapp.com/accept#section",
        ] {
            assert_eq!(extract_invite_code(input), None, "{input}");
        }
    }

    #[tokio::test]
    async fn warm_group_cache_hit_shares_arc_not_deep_clone() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let client = crate::test_utils::create_test_client().await;
        let group_jid: Jid = "123456789@g.us".parse().unwrap();

        let info = GroupRoutingInfo::new(
            vec![
                "111111111111@s.whatsapp.net".parse().unwrap(),
                "222222222222@s.whatsapp.net".parse().unwrap(),
            ],
            AddressingMode::Pn,
        );
        let cache = client.get_group_cache();
        cache.insert(group_jid.clone(), Arc::new(info)).await;

        let a = cache.get(&group_jid).await.expect("warm hit");
        let b = cache.get(&group_jid).await.expect("warm hit");

        // A warm group-cache hit returns a refcount bump of the same allocation,
        // not a deep copy of the participant list and LID/PN maps.
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(a.participants.len(), 2);
    }

    #[tokio::test]
    async fn refresh_keeps_the_previous_group_snapshot_on_source_failure() {
        let client = crate::test_utils::create_test_client().await;
        let group: Jid = "120363000000000099@g.us".parse().unwrap();
        let previous = Arc::new(GroupRoutingInfo::new(
            vec!["12025550101@s.whatsapp.net".parse().unwrap()],
            AddressingMode::Pn,
        ));
        let cache = client.get_group_cache();
        cache.insert(group.clone(), Arc::clone(&previous)).await;

        let result = client
            .groups()
            .routing_info_with_freshness(&group, crate::cache::Freshness::Refresh)
            .await;
        assert!(
            result.is_err(),
            "the offline fixture proves refresh consulted the source"
        );

        let preserved = cache
            .get(&group)
            .await
            .expect("refresh failure must not clear the current snapshot");
        assert!(Arc::ptr_eq(&previous, &preserved));
    }

    #[tokio::test]
    async fn linked_removal_preserves_unrelated_group_cache_entries() {
        use wacore::protocol::ProtocolNode;
        use wacore_binary::builder::NodeBuilder;

        let client = crate::test_utils::create_test_client().await;
        let parent: Jid = "120363000000000001@g.us".parse().unwrap();
        let unrelated: Jid = "120363000000000002@g.us".parse().unwrap();
        let removed: Jid = "12025550103@s.whatsapp.net".parse().unwrap();
        let cache = client.get_group_cache();
        for jid in [&parent, &unrelated] {
            cache
                .insert(
                    jid.clone(),
                    Arc::new(GroupRoutingInfo::new(
                        vec![removed.clone()],
                        AddressingMode::Pn,
                    )),
                )
                .await;
        }
        let response = ParticipantChangeResponse::try_from_node(
            &NodeBuilder::new("participant")
                .attr("jid", &removed)
                .build(),
        )
        .expect("participant response should parse");

        client
            .groups()
            .apply_participant_removals(&parent, &[response], ParticipantRemovalScope::LinkedGroups)
            .await;

        assert!(cache.get(&parent).await.is_none());
        assert!(cache.get(&unrelated).await.is_some());
    }

    #[tokio::test]
    async fn invalidate_persisted_group_metadata_drops_blob() {
        // The cache-miss branch of add/remove/leave relies on this to drop a now-stale
        // persisted blob so the next query re-fetches fresh instead of sending a stale phash.
        let client = crate::test_utils::create_test_client().await;
        let backend = client.persistence_manager.backend();
        let group_jid: Jid = "123456789@g.us".parse().unwrap();

        backend
            .put_group_metadata(&group_jid.to_string(), b"stale-blob")
            .await
            .unwrap();
        assert!(
            backend
                .get_group_metadata(&group_jid.to_string())
                .await
                .unwrap()
                .is_some()
        );

        client
            .lock_group_metadata(&group_jid)
            .await
            .invalidate()
            .await;

        assert!(
            backend
                .get_group_metadata(&group_jid.to_string())
                .await
                .unwrap()
                .is_none(),
            "invalidation must delete the persisted blob"
        );
    }

    #[tokio::test]
    async fn invalidate_reports_failed_cache_eviction() {
        use std::collections::HashMap;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct ToggleStore {
            entries: Mutex<HashMap<(String, String), Vec<u8>>>,
            fail_delete: Arc<AtomicBool>,
        }
        #[async_trait::async_trait]
        impl crate::cache_store::CacheStore for ToggleStore {
            async fn get(
                &self,
                namespace: &str,
                key: &str,
            ) -> crate::cache_store::CacheResult<Option<Vec<u8>>> {
                Ok(self
                    .entries
                    .lock()
                    .unwrap()
                    .get(&(namespace.to_owned(), key.to_owned()))
                    .cloned())
            }
            async fn set(
                &self,
                namespace: &str,
                key: &str,
                value: &[u8],
                _ttl: Option<std::time::Duration>,
            ) -> crate::cache_store::CacheResult<()> {
                self.entries
                    .lock()
                    .unwrap()
                    .insert((namespace.to_owned(), key.to_owned()), value.to_vec());
                Ok(())
            }
            async fn delete(
                &self,
                namespace: &str,
                key: &str,
            ) -> crate::cache_store::CacheResult<()> {
                if self.fail_delete.load(Ordering::Relaxed) {
                    return Err(wacore::store::cache::CacheError::new(
                        std::io::Error::other("synthetic cache delete failure"),
                    ));
                }
                self.entries
                    .lock()
                    .unwrap()
                    .remove(&(namespace.to_owned(), key.to_owned()));
                Ok(())
            }
            async fn clear(&self, namespace: &str) -> crate::cache_store::CacheResult<()> {
                self.entries
                    .lock()
                    .unwrap()
                    .retain(|(ns, _), _| ns != namespace);
                Ok(())
            }
        }

        let fail_delete = Arc::new(AtomicBool::new(true));
        let store = ToggleStore {
            entries: Mutex::new(HashMap::new()),
            fail_delete: Arc::clone(&fail_delete),
        };
        let config = crate::cache_config::CacheConfig {
            cache_stores: crate::cache_config::CacheStores {
                group_cache: Some(Arc::new(store)),
                ..Default::default()
            },
            ..Default::default()
        };
        let client = crate::test_utils::create_test_client_with_config(
            "group_metadata_eviction",
            Arc::new(crate::test_utils::MockHttpClient),
            config,
        )
        .await;
        let group_jid: Jid = "123456789@g.us".parse().unwrap();
        let participant: Jid = "5511000000010@s.whatsapp.net".parse().unwrap();
        client
            .get_group_cache()
            .insert(
                group_jid.clone(),
                Arc::new(GroupRoutingInfo::new(vec![participant], AddressingMode::Pn)),
            )
            .await;
        let guard = client.lock_group_metadata(&group_jid).await;
        assert!(
            !guard.invalidate().await,
            "a failed cache eviction cannot qualify as confirmed invalidation"
        );
        assert!(
            client.get_group_cache().get(&group_jid).await.is_some(),
            "the stale cache entry survives a failed eviction"
        );

        fail_delete.store(false, Ordering::Relaxed);
        assert!(guard.invalidate().await);
        assert!(client.get_group_cache().get(&group_jid).await.is_none());
    }

    #[tokio::test]
    async fn verified_invalidation_quarantines_a_surviving_blob() {
        use crate::store::release::tests::ProbeBackend;

        let (mut probe, _dropped) = ProbeBackend::new();
        probe.noop_group_delete = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        let group: Jid = "120363000000000978@g.us".parse().unwrap();
        let persisted =
            GroupRoutingInfo::new(vec![Jid::lid("100000000000101")], AddressingMode::Pn);
        client
            .persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&persisted).unwrap())
            .await
            .unwrap();

        let guard = client.lock_group_metadata(&group).await;
        assert!(
            guard.invalidate_verified().await,
            "quarantine for unconditional reload qualifies as confirmed"
        );
        assert!(
            recovery_state::blob_contains(&client, &group),
            "the surviving blob is quarantined"
        );
        assert!(
            guard.current_or_persisted().await.unwrap().is_none(),
            "the surviving blob is not served"
        );
        assert!(
            client
                .persistence_manager
                .backend()
                .get_group_metadata(&group.to_string())
                .await
                .unwrap()
                .is_some(),
            "the no-op delete left the blob behind"
        );
        recovery_state::blob_forget(&client, &group);
    }

    /// A blob quarantined by a verified no-op delete stays quarantined
    /// across ordinary invalidations. The ordinary path verifies marked
    /// blobs too, so a later no-op delete cannot clear the mark and
    /// resurrect the stale addressing mode. Only a verified absence
    /// clears it. A readback timeout and a read failure both keep it.
    #[tokio::test]
    async fn quarantined_blob_survives_ordinary_invalidation_until_verified_gone() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let (mut probe, _dropped) = ProbeBackend::new();
        let noop_delete = Arc::new(AtomicBool::new(true));
        let read_fail = Arc::new(AtomicBool::new(false));
        let (unpark, parked) = async_channel::bounded(1);
        let (entered_tx, entered) = async_channel::bounded(1);
        let gate_toggle = Arc::new(AtomicBool::new(false));
        probe.noop_group_delete = Arc::clone(&noop_delete);
        probe.fail_before_method = Some(("get_group_metadata", Arc::clone(&read_fail)));
        probe.gate_method = "get_group_metadata";
        probe.gate_once = true;
        probe.gate_enabled = Some(Arc::clone(&gate_toggle));
        probe.gate = Some(parked);
        probe.entered = Some(entered_tx);
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        let group: Jid = "120363000000000979@g.us".parse().unwrap();
        let persisted =
            GroupRoutingInfo::new(vec![Jid::lid("100000000000102")], AddressingMode::Pn);
        client
            .persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&persisted).unwrap())
            .await
            .unwrap();

        let guard = client.lock_group_metadata(&group).await;
        assert!(
            guard.invalidate_verified().await,
            "the surviving blob quarantines on the verified path"
        );
        assert!(recovery_state::blob_contains(&client, &group));
        assert!(guard.invalidate().await, "cache eviction still lands");
        assert!(
            recovery_state::blob_contains(&client, &group),
            "an ordinary no-op delete must not clear the quarantine"
        );
        assert!(
            guard.current_or_persisted().await.unwrap().is_none(),
            "the stale addressing mode is never served again"
        );

        read_fail.store(true, Ordering::Relaxed);
        assert!(guard.invalidate().await);
        assert!(
            recovery_state::blob_contains(&client, &group),
            "a readback failure keeps the quarantine"
        );
        read_fail.store(false, Ordering::Relaxed);
        drop(guard);

        tokio::time::pause();
        gate_toggle.store(true, Ordering::Relaxed);
        let task = tokio::spawn({
            let client = Arc::clone(&client);
            let group = group.clone();
            async move {
                let guard = client.lock_group_metadata(&group).await;
                guard.invalidate().await
            }
        });
        let mut reached_gate = false;
        for _ in 0..50 {
            if matches!(entered.try_recv(), Ok(())) {
                reached_gate = true;
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(reached_gate, "the marked readback must reach the gate");
        for _ in 0..12 {
            if task.is_finished() {
                break;
            }
            tokio::time::advance(Duration::from_secs(5)).await;
            tokio::task::yield_now().await;
        }
        assert!(
            task.is_finished(),
            "the lane must progress on the bounded readback despite the stalled read"
        );
        assert!(task.await.expect("invalidation task must not panic"));
        assert!(
            recovery_state::blob_contains(&client, &group),
            "a timed-out readback keeps the quarantine"
        );
        tokio::time::resume();
        let _ = unpark.try_send(());

        noop_delete.store(false, Ordering::Relaxed);
        let guard = client.lock_group_metadata(&group).await;
        assert!(guard.invalidate().await);
        assert!(
            !recovery_state::blob_contains(&client, &group),
            "verified absence clears the quarantine"
        );
        assert!(
            client
                .persistence_manager
                .backend()
                .get_group_metadata(&group.to_string())
                .await
                .unwrap()
                .is_none(),
            "the real delete removed the blob"
        );
    }

    /// A verification readback that stalls after a successful delete must
    /// not hold the metadata lane forever. The read alone is bounded: on
    /// expiry the blob is quarantined like any other read failure, the
    /// lane frees, and the deleted blob does not come back.
    #[tokio::test]
    async fn verified_invalidation_bounds_the_readback_and_quarantines() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let (mut probe, _dropped) = ProbeBackend::new();
        let (unpark, parked) = async_channel::bounded(1);
        let (entered_tx, entered) = async_channel::bounded(1);
        let gate_toggle = Arc::new(AtomicBool::new(false));
        probe.gate_method = "get_group_metadata";
        probe.gate_once = true;
        probe.gate_enabled = Some(gate_toggle.clone());
        probe.gate = Some(parked);
        probe.entered = Some(entered_tx);
        let client = crate::test_utils::create_test_client_with_backend(Arc::new(probe)).await;
        let group: Jid = "120363000000000978@g.us".parse().unwrap();
        let persisted =
            GroupRoutingInfo::new(vec![Jid::lid("100000000000101")], AddressingMode::Pn);
        client
            .persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&persisted).unwrap())
            .await
            .unwrap();
        client
            .get_group_cache()
            .insert(group.clone(), Arc::new(persisted))
            .await;

        tokio::time::pause();
        gate_toggle.store(true, Ordering::Relaxed);
        let task = tokio::spawn({
            let client = Arc::clone(&client);
            let group = group.clone();
            async move {
                let guard = client.lock_group_metadata(&group).await;
                guard.invalidate_verified().await
            }
        });
        let mut reached_gate = false;
        for _ in 0..50 {
            if matches!(entered.try_recv(), Ok(())) {
                reached_gate = true;
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(reached_gate, "the verification read must reach the gate");
        for _ in 0..12 {
            if task.is_finished() {
                break;
            }
            tokio::time::advance(Duration::from_secs(5)).await;
            tokio::task::yield_now().await;
        }
        assert!(
            task.is_finished(),
            "the lane must progress on the bounded readback despite the stalled read"
        );
        assert!(
            task.await.expect("invalidation task must not panic"),
            "eviction plus quarantine still qualifies as confirmed"
        );
        assert!(
            recovery_state::blob_contains(&client, &group),
            "a timed-out readback quarantines like a read failure"
        );
        assert!(
            client
                .persistence_manager
                .backend()
                .get_group_metadata(&group.to_string())
                .await
                .unwrap()
                .is_none(),
            "the successful delete stands; nothing resurrects the blob"
        );
        assert!(
            client
                .lock_group_metadata(&group)
                .await
                .current_or_persisted()
                .await
                .unwrap()
                .is_none(),
            "the quarantined blob is not served"
        );
        tokio::time::resume();
        let _ = unpark.try_send(());
        recovery_state::blob_forget(&client, &group);
    }

    /// Hot routing paths: a Refresh query whose lane acquisition after the
    /// IQ answer is bounded on send paths. Both the not-modified recheck
    /// and the full-response publish acquisition fail closed with the
    /// distribution-lock error, no second IQ goes out, and the same query
    /// succeeds once the lane frees.
    #[tokio::test]
    async fn bounded_routing_times_out_on_hot_metadata_acquisition() {
        use std::time::Duration;
        use wacore_binary::builder::NodeBuilder;

        for full in [false, true] {
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
            let group = description_test_group();
            let participants = vec![Jid::pn("15555550101"), Jid::pn("15555550102")];
            client
                .get_group_cache()
                .insert(
                    group.clone(),
                    Arc::new(GroupRoutingInfo::new(
                        participants.clone(),
                        AddressingMode::Pn,
                    )),
                )
                .await;
            let held = client.lock_group_metadata(&group).await;

            tokio::time::pause();
            let query = tokio::spawn({
                let client = Arc::clone(&client);
                let group = group.clone();
                async move {
                    client
                        .groups()
                        .routing_info_with_freshness_bounded(
                            &group,
                            crate::cache::Freshness::Refresh,
                        )
                        .await
                }
            });
            let full_answer = |id: &str| {
                NodeBuilder::new("iq")
                    .attr("type", "result")
                    .attr("id", id)
                    .attr("from", group.to_string())
                    .children([NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("subject", "Test Group")
                        .children(
                            participants
                                .iter()
                                .map(|participant| {
                                    NodeBuilder::new("participant")
                                        .attr("jid", participant.to_string())
                                        .build()
                                })
                                .collect::<Vec<_>>(),
                        )
                        .build()])
                    .build()
            };
            let id = pending_group_query(&transport, 0).await;
            let answer = if full {
                full_answer(&id)
            } else {
                iq_result(&id, &group)
            };
            crate::test_utils::answer_iq(&client, &id, &answer).await;
            for _ in 0..12 {
                if query.is_finished() {
                    break;
                }
                tokio::time::advance(Duration::from_secs(5)).await;
                tokio::task::yield_now().await;
            }
            assert!(
                query.is_finished(),
                "hot routing acquisition must fail on the bounded wait (full={full})"
            );
            match query.await.expect("routing task must not panic") {
                Err(GroupError::Internal(error)) => {
                    assert!(
                        error.to_string().contains("distribution lock"),
                        "unexpected hot routing error: {error}"
                    );
                }
                other => panic!("hot routing must fail closed, got: {other:?}"),
            }
            assert_eq!(
                transport.sent_count(),
                1,
                "a timed-out hot routing attempt sends no second query"
            );
            drop(held);
            tokio::time::resume();

            let query = tokio::spawn({
                let client = Arc::clone(&client);
                let group = group.clone();
                async move {
                    client
                        .groups()
                        .routing_info_with_freshness_bounded(
                            &group,
                            crate::cache::Freshness::Refresh,
                        )
                        .await
                }
            });
            let id = pending_group_query(&transport, 1).await;
            let answer = if full {
                full_answer(&id)
            } else {
                iq_result(&id, &group)
            };
            crate::test_utils::answer_iq(&client, &id, &answer).await;
            let info = tokio::time::timeout(Duration::from_secs(10), query)
                .await
                .expect("recovered routing query must finish")
                .expect("routing task must not panic")
                .expect("routing must succeed after the lane frees");
            assert_eq!(info.participants, participants);
        }
    }

    // Protocol-level tests (node building, parsing, validation) are in wacore/src/iq/groups.rs

    #[test]
    fn group_property_update_serializes_to_wire() {
        assert_eq!(
            serde_json::to_value(UpdateGroupPropertyVars {
                group_id: "123@g.us".to_string(),
                update: GroupPropertyUpdate::MemberLinkMode("ADMIN_LINK"),
            })
            .unwrap(),
            serde_json::json!({
                "group_id": "123@g.us",
                "update": { "member_link_mode": "ADMIN_LINK" }
            })
        );
        assert_eq!(
            serde_json::to_value(GroupPropertyUpdate::MemberShareGroupHistoryMode(
                "ALL_MEMBER_SHARE"
            ))
            .unwrap(),
            serde_json::json!({ "member_share_group_history_mode": "ALL_MEMBER_SHARE" })
        );
        assert_eq!(
            serde_json::to_value(GroupPropertyUpdate::LimitSharing(LimitSharingUpdate {
                limit_sharing_enabled: true,
                limit_sharing_trigger: "CHAT_SETTING",
            }))
            .unwrap(),
            serde_json::json!({
                "limit_sharing": {
                    "limit_sharing_enabled": true,
                    "limit_sharing_trigger": "CHAT_SETTING"
                }
            })
        );
    }

    /// Fictitious group used by the description round-trip tests.
    fn description_test_group() -> Jid {
        "120363000000000001@g.us"
            .parse()
            .expect("test group JID should be valid")
    }

    /// `<iq type="result">` carrying a `<group>` with (optionally) a current
    /// description, i.e. what the server answers a metadata query with.
    fn group_result_with_description(
        request_id: &str,
        group: &Jid,
        description_id: Option<&str>,
    ) -> wacore_binary::Node {
        use wacore_binary::builder::NodeBuilder;

        let mut group_node = NodeBuilder::new("group")
            .attr("id", group.to_string())
            .attr("subject", "Test Group");
        if let Some(description_id) = description_id {
            group_node = group_node.children([NodeBuilder::new("description")
                .attr("id", description_id)
                .children([NodeBuilder::new("body")
                    .string_content("current description")
                    .build()])
                .build()]);
        }

        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", request_id)
            .attr("from", group)
            .children([group_node.build()])
            .build()
    }

    fn iq_error(request_id: &str, group: &Jid, code: &str, text: &str) -> wacore_binary::Node {
        use wacore_binary::builder::NodeBuilder;

        NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("id", request_id)
            .attr("from", group)
            .children([NodeBuilder::new("error")
                .attr("code", code)
                .attr("text", text)
                .build()])
            .build()
    }

    fn iq_result(request_id: &str, group: &Jid) -> wacore_binary::Node {
        use wacore_binary::builder::NodeBuilder;

        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", request_id)
            .attr("from", group)
            .build()
    }

    /// A group that already has a description can only be updated by naming the
    /// id it replaces, so the update must carry both a fresh `id` and the
    /// current one as `prev`.
    #[tokio::test]
    async fn set_description_sends_the_current_description_id_as_prev() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group = description_test_group();

        let update = {
            let client = Arc::clone(&client);
            let group = group.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .set_description(
                        group,
                        Some(GroupDescription::new("new description").unwrap()),
                        PreviousDescription::Resolve,
                    )
                    .await
            })
        };

        let query = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let query = query.get();
        assert_eq!(query.tag.as_ref(), "iq");
        assert_eq!(
            query.attrs().optional_string("type").as_deref(),
            Some("get")
        );
        assert!(
            query.get_optional_child("query").is_some(),
            "the resolution step must be a group metadata query"
        );
        let query_id = query
            .attrs()
            .optional_string("id")
            .expect("query carries an id")
            .into_owned();
        crate::test_utils::answer_iq(
            &client,
            &query_id,
            &group_result_with_description(&query_id, &group, Some("D1D2D3D4")),
        )
        .await;

        let set = crate::test_utils::decode_sent_iq(&transport, 1).await;
        let set = set.get();
        assert_eq!(set.attrs().optional_string("type").as_deref(), Some("set"));
        let description = set
            .get_optional_child("description")
            .expect("the update carries a <description>");
        let id = description
            .attrs()
            .optional_string("id")
            .expect("a new id is minted");
        assert_eq!(id.len(), 8);
        assert_ne!(id, "D1D2D3D4", "the new id must not reuse prev");
        assert_eq!(
            description.attrs().optional_string("prev").as_deref(),
            Some("D1D2D3D4"),
            "the update must name the description it replaces"
        );
        let body = description
            .get_optional_child("body")
            .expect("a set carries a <body>");
        assert_eq!(body.content_as_string().as_deref(), Some("new description"));

        let set_id = set
            .attrs()
            .optional_string("id")
            .expect("the update carries an id")
            .into_owned();
        crate::test_utils::answer_iq(&client, &set_id, &iq_result(&set_id, &group)).await;
        update
            .await
            .expect("the update task should not panic")
            .expect("the update should succeed");
    }

    /// Deleting a description is the same optimistic-concurrency check, so the
    /// `delete` marker travels with the token it replaces.
    #[tokio::test]
    async fn delete_description_sends_prev_alongside_the_delete_marker() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group = description_test_group();

        let update = {
            let client = Arc::clone(&client);
            let group = group.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .set_description(group, None, PreviousDescription::Resolve)
                    .await
            })
        };

        let query = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let query_id = query
            .get()
            .attrs()
            .optional_string("id")
            .expect("query carries an id")
            .into_owned();
        crate::test_utils::answer_iq(
            &client,
            &query_id,
            &group_result_with_description(&query_id, &group, Some("AABBCCDD")),
        )
        .await;

        let set = crate::test_utils::decode_sent_iq(&transport, 1).await;
        let set = set.get();
        let description = set
            .get_optional_child("description")
            .expect("the delete carries a <description>");
        assert_eq!(
            description.attrs().optional_string("delete").as_deref(),
            Some("true")
        );
        assert_eq!(
            description.attrs().optional_string("prev").as_deref(),
            Some("AABBCCDD")
        );
        assert!(
            description.get_optional_child("body").is_none(),
            "a delete carries no body"
        );

        let set_id = set
            .attrs()
            .optional_string("id")
            .expect("the delete carries an id")
            .into_owned();
        crate::test_utils::answer_iq(&client, &set_id, &iq_result(&set_id, &group)).await;
        update
            .await
            .expect("the delete task should not panic")
            .expect("the delete should succeed");
    }

    /// The path that already worked: a group with no description expects no
    /// token, and sending one would be rejected.
    #[tokio::test]
    async fn set_description_on_a_group_without_one_omits_prev() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group = description_test_group();

        let update = {
            let client = Arc::clone(&client);
            let group = group.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .set_description(
                        group,
                        Some(GroupDescription::new("first description").unwrap()),
                        PreviousDescription::Resolve,
                    )
                    .await
            })
        };

        let query = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let query_id = query
            .get()
            .attrs()
            .optional_string("id")
            .expect("query carries an id")
            .into_owned();
        crate::test_utils::answer_iq(
            &client,
            &query_id,
            &group_result_with_description(&query_id, &group, None),
        )
        .await;

        let set = crate::test_utils::decode_sent_iq(&transport, 1).await;
        let set = set.get();
        let description = set
            .get_optional_child("description")
            .expect("the update carries a <description>");
        assert!(
            description.attrs().optional_string("prev").is_none(),
            "a group with no description must not carry a prev token"
        );
        assert!(description.attrs().optional_string("id").is_some());

        let set_id = set
            .attrs()
            .optional_string("id")
            .expect("the update carries an id")
            .into_owned();
        crate::test_utils::answer_iq(&client, &set_id, &iq_result(&set_id, &group)).await;
        update
            .await
            .expect("the update task should not panic")
            .expect("the update should succeed");
    }

    /// A caller that already holds the id (the community create path holds
    /// "none") skips the resolution query entirely.
    #[tokio::test]
    async fn set_description_with_a_known_token_skips_the_resolution_query() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group = description_test_group();

        let update = {
            let client = Arc::clone(&client);
            let group = group.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .set_description(
                        group,
                        Some(GroupDescription::new("known token").unwrap()),
                        PreviousDescription::Id("KNOWNID1"),
                    )
                    .await
            })
        };

        let set = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let set = set.get();
        assert_eq!(
            set.attrs().optional_string("type").as_deref(),
            Some("set"),
            "the first stanza must be the update itself, not a query"
        );
        let description = set
            .get_optional_child("description")
            .expect("the update carries a <description>");
        assert_eq!(
            description.attrs().optional_string("prev").as_deref(),
            Some("KNOWNID1")
        );

        let set_id = set
            .attrs()
            .optional_string("id")
            .expect("the update carries an id")
            .into_owned();
        crate::test_utils::answer_iq(&client, &set_id, &iq_result(&set_id, &group)).await;
        update
            .await
            .expect("the update task should not panic")
            .expect("the update should succeed");
        assert_eq!(transport.sent_count(), 1);
    }

    /// If the resolution query fails there is no token to send, and guessing
    /// one (or omitting it) would either be rejected or silently overwrite a
    /// description the caller never read.
    #[tokio::test]
    async fn a_failed_resolution_sends_no_update() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group = description_test_group();

        let update = {
            let client = Arc::clone(&client);
            let group = group.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .set_description(
                        group,
                        Some(GroupDescription::new("new description").unwrap()),
                        PreviousDescription::Resolve,
                    )
                    .await
            })
        };

        let query = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let query_id = query
            .get()
            .attrs()
            .optional_string("id")
            .expect("query carries an id")
            .into_owned();
        crate::test_utils::answer_iq(
            &client,
            &query_id,
            &iq_error(&query_id, &group, "403", "forbidden"),
        )
        .await;

        let error = update
            .await
            .expect("the update task should not panic")
            .expect_err("a failed resolution must fail the update");
        assert!(
            matches!(
                error,
                GroupError::Iq(IqError::ServerError { code: 403, .. })
            ),
            "the resolution failure must surface as-is, got {error:?}"
        );
        assert_eq!(
            transport.sent_count(),
            1,
            "no update may be sent once resolution failed"
        );
    }

    /// Another device changing the description between the read and the update
    /// is exactly what the token guards against; the server's `409 conflict`
    /// must stay distinguishable from a permission refusal.
    #[tokio::test]
    async fn a_concurrent_change_surfaces_as_a_description_conflict() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group = description_test_group();

        let update = {
            let client = Arc::clone(&client);
            let group = group.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .set_description(
                        group,
                        Some(GroupDescription::new("new description").unwrap()),
                        PreviousDescription::Resolve,
                    )
                    .await
            })
        };

        let query = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let query_id = query
            .get()
            .attrs()
            .optional_string("id")
            .expect("query carries an id")
            .into_owned();
        crate::test_utils::answer_iq(
            &client,
            &query_id,
            &group_result_with_description(&query_id, &group, Some("STALE001")),
        )
        .await;

        let set = crate::test_utils::decode_sent_iq(&transport, 1).await;
        let set_id = set
            .get()
            .attrs()
            .optional_string("id")
            .expect("the update carries an id")
            .into_owned();
        crate::test_utils::answer_iq(
            &client,
            &set_id,
            &iq_error(&set_id, &group, "409", "conflict"),
        )
        .await;

        let error = update
            .await
            .expect("the update task should not panic")
            .expect_err("a conflict must fail the update");
        assert!(
            matches!(error, GroupError::DescriptionConflict),
            "a 409 on a description update is a conflict, got {error:?}"
        );
    }

    /// A refusal that is not a conflict keeps its server code, so a caller can
    /// still tell "no permission" from "someone else changed it".
    #[tokio::test]
    async fn a_forbidden_update_is_not_reported_as_a_conflict() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group = description_test_group();

        let update = {
            let client = Arc::clone(&client);
            let group = group.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .set_description(
                        group,
                        Some(GroupDescription::new("new description").unwrap()),
                        PreviousDescription::Id("KNOWNID1"),
                    )
                    .await
            })
        };

        let set = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let set_id = set
            .get()
            .attrs()
            .optional_string("id")
            .expect("the update carries an id")
            .into_owned();
        crate::test_utils::answer_iq(
            &client,
            &set_id,
            &iq_error(&set_id, &group, "403", "forbidden"),
        )
        .await;

        let error = update
            .await
            .expect("the update task should not panic")
            .expect_err("a forbidden update must fail");
        assert!(
            matches!(
                error,
                GroupError::Iq(IqError::ServerError { code: 403, .. })
            ),
            "a non-conflict refusal must keep its code, got {error:?}"
        );
    }

    #[test]
    fn previous_description_from_optional_id() {
        assert_eq!(
            PreviousDescription::from(Some("ABCD1234")),
            PreviousDescription::Id("ABCD1234")
        );
        assert_eq!(
            PreviousDescription::from(None),
            PreviousDescription::Absent,
            "a group with no description resolves to no token, not to a query"
        );
    }

    #[tokio::test]
    async fn announcement_and_owned_metadata_share_one_query_in_either_order() {
        use wacore_binary::{NodeContent, builder::NodeBuilder};
        for flag_first in [true, false] {
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
            let group = description_test_group();
            let info = GroupRoutingInfo::new(vec![Jid::pn("1555000597")], AddressingMode::Pn);
            client
                .get_group_cache()
                .insert(group.clone(), Arc::new(info))
                .await;
            let groups = client.groups();
            let flag = client.is_community_announce_group(&group);
            let owned = groups.fetch_metadata(&group);
            let answer = async {
                let id = pending_group_query(&transport, 0).await;
                wait_for_joiners(&client, &group, 1).await;
                let mut reply = group_result_with_description(&id, &group, Some("shared"));
                let Some(NodeContent::Nodes(nodes)) = &mut reply.content else {
                    unreachable!()
                };
                let Some(NodeContent::Nodes(children)) = &mut nodes[0].content else {
                    unreachable!()
                };
                children.push(NodeBuilder::new("default_sub_group").build());
                crate::test_utils::answer_iq(&client, &id, &reply).await;
            };
            let (flag, owned, ()) = if flag_first {
                tokio::join!(biased; flag, owned, answer)
            } else {
                let (owned, flag, ()) = tokio::join!(biased; owned, flag, answer);
                (flag, owned, ())
            };
            assert!(flag.unwrap());
            let metadata = owned.unwrap();
            assert!(metadata.is_default_sub_group);
            assert_eq!(metadata.description_id.as_deref(), Some("shared"));
            assert_eq!(transport.sent_count(), 1);
        }
    }

    /// Concurrent `fetch_metadata` for one group must reach the server once.
    #[tokio::test]
    async fn concurrent_fetch_metadata_queries_the_group_once() {
        const CONCURRENT_CALLS: usize = 6;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group = description_test_group();

        let done = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut tasks = Vec::with_capacity(CONCURRENT_CALLS);
        for _ in 0..CONCURRENT_CALLS {
            let client = client.clone();
            let group = group.clone();
            let done = done.clone();
            tasks.push(tokio::spawn(async move {
                let result = client.groups().fetch_metadata(&group).await;
                done.fetch_add(1, std::sync::atomic::Ordering::Release);
                result
            }));
        }

        // Every other caller has to have joined before the response goes in:
        // one that had not yet claimed would become a leader and send its own
        // query, and the count below would be asserting the scheduler.
        pending_group_query(&transport, 0).await;
        wait_for_joiners(&client, &group, CONCURRENT_CALLS - 1).await;

        // Answer whatever reaches the wire until the callers are done, counting
        // the group queries. Frames are read by index because `decode_sent_iq`
        // decrypts each one under the counter its position implies.
        let mut next_frame = 0usize;
        let mut queried = 0usize;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut timed_out = false;
        while done.load(std::sync::atomic::Ordering::Acquire) < CONCURRENT_CALLS {
            if tokio::time::Instant::now() >= deadline {
                timed_out = true;
                break;
            }
            if transport.sent().len() <= next_frame {
                tokio::task::yield_now().await;
                continue;
            }
            let node = crate::test_utils::decode_sent_iq(&transport, next_frame).await;
            next_frame += 1;
            let node_ref = node.get();
            if node_ref.tag != "iq"
                || node_ref.attrs().optional_string("xmlns").as_deref() != Some("w:g2")
            {
                continue;
            }
            let request_id = node_ref
                .attrs()
                .optional_string("id")
                .expect("an IQ carries an id")
                .to_string();
            queried += 1;
            let response = group_result_with_description(&request_id, &group, None);
            crate::test_utils::answer_iq(&client, &request_id, &response).await;
        }

        // Reported before the results: a timeout would otherwise surface as a
        // query count of zero, which reads like coalescing rather than a hang.
        assert!(
            !timed_out,
            "the metadata callers did not finish in time; served {queried} query/queries"
        );

        for task in tasks {
            task.await
                .expect("metadata task should not panic")
                .expect("every caller must get the group's metadata");
        }

        assert_eq!(
            queried, 1,
            "concurrent metadata callers for one group must share a single query, \
             not send one each"
        );
    }

    /// A refusal is passed on, not re-asked.
    ///
    /// The server telling us to back off is exactly the moment not to send the
    /// same query again, so waiters report the refusal rather than each taking
    /// a turn at re-provoking it.
    #[tokio::test]
    async fn waiters_of_a_refused_metadata_query_do_not_ask_again() {
        const WAITERS: usize = 3;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group = description_test_group();

        let leader = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().fetch_metadata(&group).await })
        };
        let first_id = pending_group_query(&transport, 0).await;

        let mut waiters = Vec::with_capacity(WAITERS);
        for _ in 0..WAITERS {
            let client = client.clone();
            let group = group.clone();
            waiters.push(tokio::spawn(async move {
                client.groups().fetch_metadata(&group).await
            }));
        }
        wait_for_joiners(&client, &group, WAITERS).await;
        assert_eq!(
            transport.sent().len(),
            1,
            "the waiters must defer, not send their own queries"
        );

        let refusal = iq_error(&first_id, &group, "429", "rate-overlimit");
        crate::test_utils::answer_iq(&client, &first_id, &refusal).await;

        assert!(
            leader.await.expect("leader task").is_err(),
            "the leader reports the refusal"
        );
        for waiter in waiters {
            assert!(
                waiter.await.expect("waiter task").is_err(),
                "a waiter inherits the refusal instead of re-asking"
            );
        }
        assert_eq!(
            transport.sent().len(),
            1,
            "a refusal must not produce a second query for the same group"
        );
    }

    /// A leader that died without an answer says nothing about the group, so a
    /// waiter asks for itself — one at a time, by re-entering the registry.
    #[tokio::test]
    async fn waiters_of_a_cancelled_metadata_leader_retry_one_at_a_time() {
        const WAITERS: usize = 3;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group = description_test_group();

        let leader = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().fetch_metadata(&group).await })
        };
        pending_group_query(&transport, 0).await;

        let mut waiters = Vec::with_capacity(WAITERS);
        for _ in 0..WAITERS {
            let client = client.clone();
            let group = group.clone();
            waiters.push(tokio::spawn(async move {
                client.groups().fetch_metadata(&group).await
            }));
        }
        wait_for_joiners(&client, &group, WAITERS).await;
        assert_eq!(transport.sent().len(), 1, "the waiters must defer");

        leader.abort();
        let _ = leader.await;

        // Exactly one retry, not one per waiter: one of them took the lease and
        // the others joined it, which is what waiting for those joins proves.
        let retry_id = pending_group_query(&transport, 1).await;
        wait_for_joiners(&client, &group, WAITERS - 1).await;
        assert_eq!(
            transport.sent().len(),
            2,
            "a dead leader must leave one retry in flight, not one per waiter"
        );

        let response = group_result_with_description(&retry_id, &group, None);
        crate::test_utils::answer_iq(&client, &retry_id, &response).await;
        for waiter in waiters {
            waiter
                .await
                .expect("waiter task")
                .expect("the retry answers every waiter");
        }
    }

    /// A cancelled leader releases its claim, so the group is not locked out of
    /// every future query.
    #[tokio::test]
    async fn a_cancelled_metadata_leader_frees_the_group() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group = description_test_group();

        let leader = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().fetch_metadata(&group).await })
        };
        pending_group_query(&transport, 0).await;
        leader.abort();
        let _ = leader.await;

        let next = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().fetch_metadata(&group).await })
        };
        let next_id = pending_group_query(&transport, 1).await;
        let response = group_result_with_description(&next_id, &group, None);
        crate::test_utils::answer_iq(&client, &next_id, &response).await;
        next.await
            .expect("next task")
            .expect("a cancelled leader must not lock the group out");
    }

    /// Block until `count` callers have joined the group's in-flight query.
    ///
    /// Polls the registry rather than yielding a fixed number of times, so the
    /// test waits for the admission it depends on instead of assuming the
    /// scheduler got there.
    async fn wait_for_joiners(client: &Arc<Client>, group: &Jid, count: usize) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if client.group_metadata_inflight.waiters_for(group) >= Some(count) {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{count} caller(s) should join the flight"));
    }

    #[test]
    fn metadata_and_overview_share_hierarchy_and_optional_fields() {
        use wacore::iq::groups::GroupOverviewData;
        use wacore::protocol::ProtocolNode;
        use wacore_binary::builder::NodeBuilder;

        let parent: Jid = "120363000000000011@g.us".parse().unwrap();
        for (linked, community, announcement, general, expected) in [
            (false, false, false, false, GroupHierarchy::Standalone),
            (false, true, false, false, GroupHierarchy::Community),
            (
                true,
                false,
                false,
                false,
                GroupHierarchy::Subgroup {
                    parent: parent.clone(),
                    kind: SubgroupKind::Regular,
                },
            ),
            (
                true,
                false,
                true,
                false,
                GroupHierarchy::Subgroup {
                    parent: parent.clone(),
                    kind: SubgroupKind::Announcement,
                },
            ),
            (
                true,
                false,
                false,
                true,
                GroupHierarchy::Subgroup {
                    parent: parent.clone(),
                    kind: SubgroupKind::General,
                },
            ),
            // Preserve independent wire flags; normalization is an API policy.
            (
                true,
                true,
                true,
                true,
                GroupHierarchy::Subgroup {
                    parent: parent.clone(),
                    kind: SubgroupKind::Announcement,
                },
            ),
        ] {
            let mut children = Vec::new();
            if linked {
                children.push(
                    NodeBuilder::new("linked_parent")
                        .attr("jid", &parent)
                        .build(),
                );
            }
            if community {
                children.push(NodeBuilder::new("parent").build());
            }
            if announcement {
                children.push(NodeBuilder::new("default_sub_group").build());
            }
            if general {
                children.push(NodeBuilder::new("general_chat").build());
            }
            let node = NodeBuilder::new("group")
                .attr("id", "120363000000000012@g.us")
                .children(children)
                .build();
            let mut metadata =
                GroupMetadata::from(GroupMetadataResponse::try_from_node(&node).unwrap());
            let overview = GroupOverview::from_overview_data(
                &GroupOverviewData::try_from_node(&node).unwrap(),
            );
            assert_eq!(metadata.hierarchy(), expected);
            assert_eq!(overview.hierarchy, expected);
            assert_eq!(GroupOverview::from(&metadata), overview);
            assert_eq!(metadata.subject, None);
            assert_eq!(metadata.participant_count, None);
            assert_eq!(metadata.is_parent_group, community);
            assert_eq!(metadata.is_default_sub_group, announcement);
            assert_eq!(metadata.is_general_chat, general);
            assert_eq!(metadata.parent_group_jid.is_some(), linked);
            metadata.parent_group_jid = None;
            metadata.is_parent_group = false;
            assert_eq!(metadata.hierarchy(), GroupHierarchy::Standalone);
        }
    }

    #[tokio::test]
    async fn group_batch_lookups_share_outcomes_and_request_shape() {
        use wacore_binary::builder::NodeBuilder;

        let jids: Vec<Jid> = (21..=24)
            .map(|id| format!("1203630000000000{id}@g.us").parse().unwrap())
            .collect();
        let mut previous = None;
        for metadata in [true, false] {
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
            let query = {
                let client = client.clone();
                let jids = jids.clone();
                tokio::spawn(async move {
                    if metadata {
                        client
                            .groups()
                            .fetch_metadata_batch(&jids)
                            .await
                            .map(|results| {
                                results
                                    .into_iter()
                                    .map(|result| {
                                        result.map(|metadata| {
                                            assert_eq!(metadata.participants.len(), 1);
                                            assert!(metadata.is_locked);
                                            // Reported count is not inferred from the collected participants.
                                            assert_eq!(metadata.participant_count, Some(42));
                                            GroupOverview::from(metadata.as_ref())
                                        })
                                    })
                                    .collect::<Vec<_>>()
                            })
                    } else {
                        client.groups().fetch_overviews(&jids).await
                    }
                })
            };
            let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
            let sent = sent.get();
            assert_eq!(sent.attrs().optional_string("type").as_deref(), Some("get"));
            assert_eq!(
                sent.attrs().optional_string("xmlns").as_deref(),
                Some("w:g2")
            );
            assert_eq!(sent.attrs().optional_string("to").as_deref(), Some("g.us"));
            let request = sent.get_optional_child("query").unwrap();
            let requested: Vec<_> = request
                .get_children_by_tag("group")
                .map(|group| {
                    assert!(group.children().is_none_or(|children| children.is_empty()));
                    group.attrs().optional_string("jid").unwrap().to_string()
                })
                .collect();
            assert_eq!(
                requested,
                jids.iter().map(ToString::to_string).collect::<Vec<_>>()
            );
            let id = sent.attrs().optional_string("id").unwrap().to_string();
            let response = NodeBuilder::new("iq")
                .attr("type", "result")
                .attr("id", &id)
                .children([NodeBuilder::new("groups")
                    .children([
                        NodeBuilder::new("group")
                            .attr("id", &jids[0])
                            .attr("size", "42")
                            .children([
                                NodeBuilder::new("participant")
                                    .attr("jid", "15555550101@s.whatsapp.net")
                                    .build(),
                                NodeBuilder::new("locked").build(),
                            ])
                            .build(),
                        NodeBuilder::new("group")
                            .attr("id", &jids[1])
                            .attr("truncated", "true")
                            .attr("size", "900")
                            .build(),
                        NodeBuilder::new("group")
                            .attr("id", &jids[2])
                            .attr("error", "403")
                            .build(),
                        NodeBuilder::new("group")
                            .attr("id", &jids[3])
                            .attr("error", "404")
                            .build(),
                    ])
                    .build()])
                .build();
            crate::test_utils::answer_iq(&client, &id, &response).await;
            let results = query.await.unwrap().unwrap();
            assert_eq!(results.len(), 4);
            assert!(matches!(&results[0], GroupLookupResult::Found(overview)
                if overview.id == jids[0] && overview.subject.is_none() && overview.participant_count == Some(42)));
            assert_eq!(
                results[1],
                GroupLookupResult::Truncated {
                    id: jids[1].clone(),
                    participant_count: 900
                }
            );
            assert_eq!(results[2], GroupLookupResult::Forbidden(jids[2].clone()));
            assert_eq!(results[3], GroupLookupResult::NotFound(jids[3].clone()));
            if let Some(previous) = &previous {
                assert_eq!(&results, previous);
            }
            previous = Some(results);
            assert_eq!(
                transport.sent_count(),
                1,
                "neither lookup may enrich or query again"
            );
        }
    }

    #[tokio::test]
    async fn group_batch_operational_errors_keep_sources_and_rejection_stanzas() {
        use std::error::Error as _;
        use wacore_binary::builder::NodeBuilder;

        for metadata in [true, false] {
            for server_error in [true, false] {
                let (client, transport) = crate::test_utils::create_iq_test_client().await;
                let group = description_test_group();
                let query = {
                    let client = client.clone();
                    let group = group.clone();
                    tokio::spawn(async move {
                        if metadata {
                            client
                                .groups()
                                .fetch_metadata_batch(&[group])
                                .await
                                .map(|_| ())
                        } else {
                            client.groups().fetch_overviews(&[group]).await.map(|_| ())
                        }
                    })
                };
                let id = pending_group_query(&transport, 0).await;
                let payload = if server_error {
                    NodeBuilder::new("error")
                        .attr("code", "429")
                        .attr("text", "rate-overlimit")
                        .attr("type", "wait")
                        .attr("backoff", "60")
                        .build()
                } else {
                    // A partial count is required, not silently synthesized as zero.
                    NodeBuilder::new("groups")
                        .children([NodeBuilder::new("group")
                            .attr("id", &group)
                            .attr("truncated", "true")
                            .build()])
                        .build()
                };
                let response = NodeBuilder::new("iq")
                    .attr("type", if server_error { "error" } else { "result" })
                    .attr("id", &id)
                    .children([payload])
                    .build();
                crate::test_utils::answer_iq(&client, &id, &response).await;
                let error = query.await.unwrap().unwrap_err();
                assert!(error.source().unwrap().downcast_ref::<IqError>().is_some());
                if server_error {
                    let GroupError::Iq(IqError::ServerError {
                        code,
                        error_type,
                        backoff,
                        response,
                        ..
                    }) = error
                    else {
                        panic!("expected preserved server error");
                    };
                    assert_eq!(code, 429);
                    assert_eq!(error_type.as_deref(), Some("wait"));
                    assert_eq!(backoff, Some(60));
                    let rejection = response.get();
                    assert_eq!(
                        rejection.attrs().optional_string("id").as_deref(),
                        Some(id.as_str())
                    );
                    assert_eq!(
                        rejection.attrs().optional_string("type").as_deref(),
                        Some("error")
                    );
                    let error_node = rejection.get_optional_child("error").unwrap();
                    assert_eq!(
                        error_node.attrs().optional_string("text").as_deref(),
                        Some("rate-overlimit")
                    );
                } else {
                    let GroupError::Iq(IqError::ParseError(source)) = error else {
                        panic!("expected parse error, not a group lookup state");
                    };
                    assert!(
                        source
                            .to_string()
                            .contains("missing required attribute size")
                    );
                }
                assert_eq!(transport.sent_count(), 1);
            }
        }
    }

    #[test]
    fn group_overview_derives_hierarchy_from_community_flags() {
        use wacore::iq::groups::GroupMetadataResponse;
        use wacore::protocol::ProtocolNode;
        use wacore_binary::builder::NodeBuilder;

        // Standalone group: no community markers.
        let node = NodeBuilder::new("group")
            .attr("id", "120363000000000010@g.us")
            .attr("subject", "Standalone")
            .attr("size", "7")
            .build();
        let response = GroupMetadataResponse::try_from_node(&node).unwrap();
        let overview = GroupOverview::from_response_for_tests(&response);
        assert_eq!(overview.subject, Some("Standalone".to_string()));
        assert_eq!(overview.hierarchy, GroupHierarchy::Standalone);
        assert_eq!(overview.participant_count, Some(7));
        assert!(!overview.is_parent_group());
        assert_eq!(overview.parent_group_jid(), None);
        assert!(!overview.is_default_sub_group());
        assert!(!overview.is_general_chat());

        // Community parent: `<parent>`.
        let node = NodeBuilder::new("group")
            .attr("id", "120363000000000011@g.us")
            .attr("subject", "Community")
            .children([NodeBuilder::new("parent").build()])
            .build();
        let response = GroupMetadataResponse::try_from_node(&node).unwrap();
        let overview = GroupOverview::from_response_for_tests(&response);
        assert_eq!(overview.hierarchy, GroupHierarchy::Community);
        assert!(overview.is_parent_group());
        assert_eq!(overview.participant_count, None);

        // Announcement subgroup: linked parent + default marker.
        let parent: Jid = "120363000000000011@g.us".parse().unwrap();
        let node = NodeBuilder::new("group")
            .attr("id", "120363000000000012@g.us")
            .attr("subject", "Announcements")
            .attr("size", "150")
            .children([
                NodeBuilder::new("linked_parent")
                    .attr("jid", parent.to_string())
                    .build(),
                NodeBuilder::new("default_sub_group").build(),
            ])
            .build();
        let response = GroupMetadataResponse::try_from_node(&node).unwrap();
        let overview = GroupOverview::from_response_for_tests(&response);
        assert_eq!(
            overview.hierarchy,
            GroupHierarchy::Subgroup {
                parent: parent.clone(),
                kind: SubgroupKind::Announcement,
            }
        );
        assert_eq!(overview.parent_group_jid(), Some(&parent));
        assert!(overview.is_default_sub_group());
        assert!(!overview.is_general_chat());
        assert_eq!(overview.participant_count, Some(150));

        // General chat: linked parent + general marker.
        let node = NodeBuilder::new("group")
            .attr("id", "120363000000000013@g.us")
            .attr("subject", "General")
            .children([
                NodeBuilder::new("linked_parent")
                    .attr("jid", parent.to_string())
                    .build(),
                NodeBuilder::new("general_chat").build(),
            ])
            .build();
        let response = GroupMetadataResponse::try_from_node(&node).unwrap();
        let overview = GroupOverview::from_response_for_tests(&response);
        assert_eq!(
            overview.hierarchy,
            GroupHierarchy::Subgroup {
                parent: parent.clone(),
                kind: SubgroupKind::General,
            }
        );
        assert!(overview.is_general_chat());

        // Regular subgroup: linked parent, no role marker.
        let node = NodeBuilder::new("group")
            .attr("id", "120363000000000014@g.us")
            .attr("subject", "Off-topic")
            .children([NodeBuilder::new("linked_parent")
                .attr("jid", parent.to_string())
                .build()])
            .build();
        let response = GroupMetadataResponse::try_from_node(&node).unwrap();
        let overview = GroupOverview::from_response_for_tests(&response);
        assert_eq!(
            overview.hierarchy,
            GroupHierarchy::Subgroup {
                parent,
                kind: SubgroupKind::Regular,
            }
        );
    }

    #[test]
    fn group_overview_preserves_absent_subject_as_none() {
        use wacore::iq::groups::GroupOverviewData;
        use wacore::protocol::ProtocolNode;
        use wacore_binary::builder::NodeBuilder;

        // An omitted subject remains distinguishable from an empty subject.
        let node = NodeBuilder::new("group")
            .attr("id", "120363000000000015@g.us")
            .build();
        let data = GroupOverviewData::try_from_node(&node).unwrap();
        let overview = GroupOverview::from_overview_data(&data);
        assert_eq!(overview.subject, None);
    }

    #[test]
    #[allow(unused_qualifications)]
    fn renamed_overview_surface_is_reachable_from_the_crate_root() {
        // Rename coverage: the new public names resolve where downstream
        // callers import them from.
        fn assert_public<T>() {}
        assert_public::<crate::GroupOverview>();
        assert_public::<crate::GroupHierarchy>();
        assert_public::<crate::SubgroupKind>();
        assert_public::<crate::GroupOverviewResult>();
    }

    #[tokio::test]
    async fn fetch_metadata_returns_protocol_data_without_enrichment_by_default() {
        use crate::lid_pn_cache::{LearningSource, LidPnEntry};
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group = description_test_group();
        let lid: Jid = Jid::lid("100000000000109");
        // A known mapping the server does not echo: enrichment would fill it.
        client
            .lid_pn_cache
            .add(&LidPnEntry::new(
                "100000000000109".to_string(),
                "15555550109".to_string(),
                LearningSource::Usync,
            ))
            .await;

        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().fetch_metadata(&group).await })
        };
        let id = pending_group_query(&transport, 0).await;
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", &id)
            .attr("from", &group)
            .children([NodeBuilder::new("group")
                .attr("id", group.to_string())
                .attr("subject", "Enrichment probe")
                .attr("addressing_mode", "lid")
                .children([NodeBuilder::new("participant").attr("jid", &lid).build()])
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &id, &response).await;
        let mut meta = query.await.unwrap().unwrap();
        assert_eq!(
            meta.participants[0].phone_number, None,
            "fetch_metadata must not backfill LID/PN mappings by default"
        );

        // The opt-in path fills the same mapping on demand.
        client
            .groups()
            .resolve_participant_addresses(&mut meta)
            .await;
        assert_eq!(
            meta.participants[0].phone_number,
            Some(Jid::pn("15555550109")),
            "resolve_participant_addresses must backfill from the warm cache"
        );
    }

    #[tokio::test]
    async fn fetch_overviews_covers_found_truncated_forbidden_and_not_found() {
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let found: Jid = "120363000000000021@g.us".parse().unwrap();
        let truncated: Jid = "120363000000000022@g.us".parse().unwrap();
        let forbidden: Jid = "120363000000000023@g.us".parse().unwrap();
        let missing: Jid = "120363000000000024@g.us".parse().unwrap();
        let jids = vec![
            found.clone(),
            truncated.clone(),
            forbidden.clone(),
            missing.clone(),
        ];

        let query = {
            let client = client.clone();
            let jids = jids.clone();
            tokio::spawn(async move { client.groups().fetch_overviews(&jids).await })
        };
        let id = pending_group_query(&transport, 0).await;
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", &id)
            .children([NodeBuilder::new("groups")
                .children([
                    NodeBuilder::new("group")
                        .attr("id", found.to_string())
                        .attr("subject", "Found")
                        .attr("size", "42")
                        .build(),
                    NodeBuilder::new("group")
                        .attr("id", truncated.to_string())
                        .attr("truncated", "true")
                        .attr("size", "900")
                        .build(),
                    NodeBuilder::new("group")
                        .attr("id", forbidden.to_string())
                        .attr("error", "403")
                        .build(),
                    NodeBuilder::new("group")
                        .attr("id", missing.to_string())
                        .attr("error", "404")
                        .build(),
                ])
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &id, &response).await;
        let results = query.await.unwrap().unwrap();
        assert_eq!(results.len(), 4);
        match &results[0] {
            GroupOverviewResult::Found(overview) => {
                assert_eq!(overview.id, found);
                assert_eq!(overview.subject, Some("Found".to_string()));
                assert_eq!(overview.participant_count, Some(42));
                assert_eq!(overview.hierarchy, GroupHierarchy::Standalone);
            }
            other => panic!("expected Found, got {other:?}"),
        }
        match &results[1] {
            GroupOverviewResult::Truncated {
                id,
                participant_count,
            } => {
                assert_eq!(id, &truncated);
                assert_eq!(*participant_count, 900);
            }
            other => panic!("expected Truncated, got {other:?}"),
        }
        match &results[2] {
            GroupOverviewResult::Forbidden(id) => assert_eq!(id, &forbidden),
            other => panic!("expected Forbidden, got {other:?}"),
        }
        match &results[3] {
            GroupOverviewResult::NotFound(id) => assert_eq!(id, &missing),
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    #[test]
    fn truncated_refetch_batches_respect_participant_and_count_budgets() {
        let group = |n: u64| Jid::group(n.to_string());
        let entry = |n: u64, size: u32| TruncatedRefetch {
            id: group(n),
            size,
            is_parent_group: false,
        };
        // Three groups whose sizes cross the participant budget split after
        // the second: 30,000 + 20,000 fits exactly, the next starts a batch.
        let batches =
            truncated_refetch_batches(vec![entry(1, 30_000), entry(2, 20_000), entry(3, 1)]);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].len(), 2);
        assert_eq!(batches[1][0].id, group(3));

        // Sizes just under the per-group participant limit still split on
        // the cumulative budget, never inside one entry.
        let batches =
            truncated_refetch_batches(vec![entry(1, 19_999), entry(2, 19_999), entry(3, 19_999)]);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].len(), 2);
        assert_eq!(batches[1][0].id, group(3));

        // The count cap splits even when sizes are tiny.
        let many: Vec<TruncatedRefetch> = (0..wacore::iq::groups::BATCH_GROUP_INFO_LIMIT as u64
            + 1)
            .map(|n| entry(100 + n, 1))
            .collect();
        let batches = truncated_refetch_batches(many);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].len(), wacore::iq::groups::BATCH_GROUP_INFO_LIMIT);
        assert_eq!(batches[1].len(), 1);

        assert!(truncated_refetch_batches(vec![]).is_empty());
    }

    #[test]
    fn checked_bulk_rows_ignore_participant_order_but_not_parent_flag() {
        use wacore::iq::spec::IqSpec;
        use wacore_binary::builder::NodeBuilder;

        let parse = |containers: Vec<wacore_binary::Node>| {
            let response = NodeBuilder::new("iq").children(containers).build();
            GroupParticipatingRefreshIq::new()
                .parse_response(&response.as_node_ref())
                .unwrap()
        };
        let row = |tag: &'static str, participants: &[&str]| {
            NodeBuilder::new(tag)
                .attr("id", "120363000000000060@g.us")
                .attr("subject", "Synthetic")
                .children(
                    participants
                        .iter()
                        .map(|jid| NodeBuilder::new("participant").attr("jid", *jid).build())
                        .collect::<Vec<_>>(),
                )
                .build()
        };
        let container = |tag: &'static str, row: wacore_binary::Node| {
            NodeBuilder::new(tag).children([row]).build()
        };
        let participants = ["1555000061@s.whatsapp.net", "1555000062@s.whatsapp.net"];
        let reversed = ["1555000062@s.whatsapp.net", "1555000061@s.whatsapp.net"];

        // Same roster in another order is the same outcome, not a conflict.
        let rows = parse(vec![
            container("groups", row("group", &participants)),
            container("groups", row("group", &reversed)),
        ]);
        assert_eq!(checked_bulk_rows(rows, "conflict").unwrap().len(), 1);

        // The same row as a community disagrees on the parent-group bit
        // publication uses, so it stays a contradiction.
        let rows = parse(vec![
            container("groups", row("group", &participants)),
            container("communities", row("community", &participants)),
        ]);
        assert!(checked_bulk_rows(rows, "conflict").is_err());

        // One participant mapped to two phone numbers is contradicted
        // state: reversed duplicates must not dedupe into whichever phone
        // publication would keep last, and a lone row rejects too.
        let phone_row = |phones: [&str; 2]| {
            container(
                "groups",
                NodeBuilder::new("group")
                    .attr("id", "120363000000000060@g.us")
                    .attr("subject", "Synthetic")
                    .children(
                        phones
                            .iter()
                            .map(|phone| {
                                NodeBuilder::new("participant")
                                    .attr("jid", "100000000000061@lid")
                                    .attr("phone_number", *phone)
                                    .build()
                            })
                            .collect::<Vec<_>>(),
                    )
                    .build(),
            )
        };
        let rows = parse(vec![
            phone_row(["1555000061@s.whatsapp.net", "1555000062@s.whatsapp.net"]),
            phone_row(["1555000062@s.whatsapp.net", "1555000061@s.whatsapp.net"]),
        ]);
        assert!(checked_bulk_rows(rows, "conflict").is_err());
        let rows = parse(vec![phone_row([
            "1555000061@s.whatsapp.net",
            "1555000062@s.whatsapp.net",
        ])]);
        assert!(checked_bulk_rows(rows, "conflict").is_err());

        let unrelated = Jid::group("120363000000000061");
        let rows = parse(vec![
            container(
                "groups",
                bulk_full_group_node(&unrelated, &[Jid::pn("1555000063")]),
            ),
            container(
                "groups",
                bulk_full_group_node(&unrelated, &[Jid::pn("1555000064")]),
            ),
            phone_row(participants),
            phone_row(["1555000065@s.whatsapp.net", "1555000066@s.whatsapp.net"]),
        ]);
        assert!(matches!(
            checked_bulk_rows(rows, "conflict"),
            Err(BulkRowError::Phones(conflicts))
                if conflicts.len() == 1 && conflicts[0].1.phones.len() == 4
        ));

        // Truncated duplicates likewise: order-free size agreement, but a
        // community row and a group row for one id contradict.
        let truncated = |tag: &'static str, item: &'static str| {
            container(
                tag,
                NodeBuilder::new(item)
                    .attr("id", "120363000000000060@g.us")
                    .attr("truncated", "true")
                    .attr("size", "42")
                    .build(),
            )
        };
        let rows = parse(vec![
            truncated("communities", "community"),
            truncated("communities", "community"),
        ]);
        let deduped = checked_bulk_rows(rows, "conflict").unwrap();
        assert!(matches!(
            deduped.as_slice(),
            [RawBatchResult::Truncated {
                is_parent_group: true,
                ..
            }]
        ));
        let rows = parse(vec![
            truncated("groups", "group"),
            truncated("communities", "community"),
        ]);
        assert!(checked_bulk_rows(rows, "conflict").is_err());
    }

    fn bulk_full_group_node(group: &Jid, participants: &[Jid]) -> wacore_binary::Node {
        use wacore_binary::builder::NodeBuilder;
        NodeBuilder::new("group")
            .attr("id", group.to_string())
            .attr("subject", "Synthetic group")
            .children(
                participants
                    .iter()
                    .map(|participant| {
                        NodeBuilder::new("participant")
                            .attr("jid", participant.to_string())
                            .build()
                    })
                    .collect::<Vec<_>>(),
            )
            .build()
    }

    fn bulk_groups_result(id: &str, children: Vec<wacore_binary::Node>) -> wacore_binary::Node {
        use wacore_binary::builder::NodeBuilder;
        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", id)
            .attr(
                "from",
                Jid::new("", wacore_binary::Server::Group).to_string(),
            )
            .children([NodeBuilder::new("groups").children(children).build()])
            .build()
    }

    /// In-memory custom cache store. Every read returns stored bytes, so
    /// every get deserializes a fresh value, as a remote cache would.
    struct CountingMapCacheStore {
        pause_read:
            std::sync::Mutex<Option<(async_channel::Sender<()>, async_channel::Receiver<()>)>>,
        entries: std::sync::Mutex<HashMap<(String, String), Vec<u8>>>,
        sets: std::sync::atomic::AtomicUsize,
    }

    impl CountingMapCacheStore {
        fn new() -> Self {
            Self {
                pause_read: std::sync::Mutex::new(None),
                entries: std::sync::Mutex::new(HashMap::new()),
                sets: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn set_count(&self) -> usize {
            self.sets.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl wacore::store::cache::CacheStore for CountingMapCacheStore {
        async fn get(
            &self,
            namespace: &str,
            key: &str,
        ) -> wacore::store::cache::CacheResult<Option<Vec<u8>>> {
            let pause = self.pause_read.lock().unwrap().take();
            if let Some((entered, resume)) = pause {
                entered.send(()).await.unwrap();
                resume.recv().await.unwrap();
            }
            Ok(self
                .entries
                .lock()
                .unwrap()
                .get(&(namespace.to_string(), key.to_string()))
                .cloned())
        }

        async fn set(
            &self,
            namespace: &str,
            key: &str,
            value: &[u8],
            _ttl: Option<std::time::Duration>,
        ) -> wacore::store::cache::CacheResult<()> {
            self.sets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.entries
                .lock()
                .unwrap()
                .insert((namespace.to_string(), key.to_string()), value.to_vec());
            Ok(())
        }

        async fn delete(
            &self,
            namespace: &str,
            key: &str,
        ) -> wacore::store::cache::CacheResult<()> {
            self.entries
                .lock()
                .unwrap()
                .remove(&(namespace.to_string(), key.to_string()));
            Ok(())
        }

        async fn clear(&self, namespace: &str) -> wacore::store::cache::CacheResult<()> {
            self.entries
                .lock()
                .unwrap()
                .retain(|(ns, _), _| ns != namespace);
            Ok(())
        }
    }

    async fn iq_client_with_group_store(
        store: Arc<CountingMapCacheStore>,
    ) -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        let config = crate::cache_config::CacheConfig::default().with_cache_stores(
            crate::cache_config::CacheStores {
                group_cache: Some(store),
                ..Default::default()
            },
        );
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            crate::test_utils::create_test_backend().await,
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        (client, transport)
    }

    fn spawn_bulk_refresh(
        client: &Arc<Client>,
    ) -> tokio::task::JoinHandle<Result<(), GroupRefreshError>> {
        crate::test_utils::authenticate_iq_test_client(client);
        let scope = client.sync_scope(None);
        let shutdown = client.connection_shutdown_signal();
        let client = Arc::clone(client);
        tokio::spawn(async move {
            client
                .groups()
                .refresh_participating_groups(scope, &shutdown)
                .await
        })
    }

    async fn bulk_sent_frame(
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
    ) -> (String, Arc<wacore_binary::OwnedNodeRef>) {
        let node = crate::test_utils::decode_sent_iq(transport, index).await;
        assert_eq!(
            node.get().attrs().optional_string("xmlns").as_deref(),
            Some("w:g2"),
            "frame {index} should be a group IQ"
        );
        let id = node
            .get()
            .attrs()
            .optional_string("id")
            .expect("an IQ carries an id")
            .into_owned();
        (id, node)
    }

    async fn bulk_cached_participants(client: &Arc<Client>, group: &Jid) -> Option<Vec<Jid>> {
        client
            .get_group_cache()
            .get(group)
            .await
            .map(|info| info.participants.clone())
    }

    #[tokio::test]
    async fn bulk_refresh_publishes_full_and_batch_fetched_truncated_groups() {
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let full_group: Jid = "120363000000000211@g.us".parse().unwrap();
        let truncated_group: Jid = "120363000000000212@g.us".parse().unwrap();
        let full_members = vec![Jid::pn("1555000271")];
        let truncated_members = vec![Jid::pn("1555000272"), Jid::pn("1555000273")];

        let refresh = spawn_bulk_refresh(&client);
        let (id, frame) = bulk_sent_frame(&transport, 0).await;
        assert!(
            frame.get().get_optional_child("participating").is_some(),
            "the first frame is the bulk participating query"
        );
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![
                    bulk_full_group_node(&full_group, &full_members),
                    NodeBuilder::new("group")
                        .attr("id", truncated_group.to_string())
                        .attr("truncated", "true")
                        .attr("size", "2")
                        .build(),
                ],
            ),
        )
        .await;

        let (batch_id, batch_frame) = bulk_sent_frame(&transport, 1).await;
        let query = batch_frame
            .get()
            .get_optional_child("query")
            .expect("the refetch carries <query>");
        let asked: Vec<String> = query
            .children()
            .expect("batch group children")
            .iter()
            .map(|child| {
                child
                    .attrs()
                    .optional_string("jid")
                    .expect("batch child jid")
                    .into_owned()
            })
            .collect();
        assert_eq!(
            asked,
            vec![truncated_group.to_string()],
            "only the truncated group is refetched, in one batch IQ"
        );
        crate::test_utils::answer_iq(
            &client,
            &batch_id,
            &bulk_groups_result(
                &batch_id,
                vec![bulk_full_group_node(&truncated_group, &truncated_members)],
            ),
        )
        .await;

        refresh.await.unwrap().unwrap();
        assert_eq!(
            bulk_cached_participants(&client, &full_group).await,
            Some(full_members)
        );
        assert_eq!(
            bulk_cached_participants(&client, &truncated_group).await,
            Some(truncated_members),
            "the truncated group publishes from the batch answer, never as an empty roster"
        );
        assert_eq!(transport.sent_count(), 2);
        client.signal_shutdown_sync();
    }

    async fn bulk_persisted_participants(client: &Arc<Client>, group: &Jid) -> Option<Vec<Jid>> {
        let blob = client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()?;
        let info: GroupRoutingInfo = serde_json::from_slice(&blob).unwrap();
        Some(info.participants)
    }

    #[tokio::test]
    async fn bulk_full_refresh_survives_an_older_groups_dirty_drain() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000214@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000274"), Jid::pn("1555000275")];

        let notice = client.note_groups_dirty();
        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(&id, vec![bulk_full_group_node(&group, &members)]),
        )
        .await;
        refresh.await.unwrap().unwrap();
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(members.clone())
        );

        client
            .lock_group_metadata(&group)
            .await
            .invalidate_for_groups_dirty(notice)
            .await;
        client.group_metadata_inflight.finish_groups_dirty(notice);

        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(members.clone()),
            "the bulk publish answered a query begun after the notice"
        );
        assert_eq!(
            bulk_persisted_participants(&client, &group).await,
            Some(members)
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refetch_covers_a_notice_recorded_after_the_bulk_answer() {
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let full_group: Jid = "120363000000000215@g.us".parse().unwrap();
        let truncated_group: Jid = "120363000000000216@g.us".parse().unwrap();
        let full_members = vec![Jid::pn("1555000276")];
        let truncated_members = vec![Jid::pn("1555000277"), Jid::pn("1555000278")];

        // Holding the full group's lane keeps its publish, and therefore
        // the refetch capture, from starting until the second notice lands.
        let lane_guard = client.lock_group_metadata(&full_group).await;
        let first = client.note_groups_dirty();
        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![
                    bulk_full_group_node(&full_group, &full_members),
                    NodeBuilder::new("group")
                        .attr("id", truncated_group.to_string())
                        .attr("truncated", "true")
                        .attr("size", "2")
                        .build(),
                ],
            ),
        )
        .await;
        let second = client.note_groups_dirty();
        drop(lane_guard);

        let (batch_id, _batch_frame) = bulk_sent_frame(&transport, 1).await;
        let third = client.note_groups_dirty();
        crate::test_utils::answer_iq(
            &client,
            &batch_id,
            &bulk_groups_result(
                &batch_id,
                vec![bulk_full_group_node(&truncated_group, &truncated_members)],
            ),
        )
        .await;
        refresh.await.unwrap().unwrap();
        assert_eq!(
            bulk_cached_participants(&client, &full_group).await,
            Some(full_members.clone())
        );
        assert_eq!(
            bulk_cached_participants(&client, &truncated_group).await,
            Some(truncated_members.clone())
        );

        for (group, notice) in [
            (&full_group, first),
            (&full_group, second),
            (&truncated_group, first),
            (&truncated_group, second),
        ] {
            client
                .lock_group_metadata(group)
                .await
                .invalidate_for_groups_dirty(notice)
                .await;
        }
        assert_eq!(
            bulk_cached_participants(&client, &full_group).await,
            None,
            "the bulk answer predates the second notice"
        );
        assert_eq!(
            bulk_cached_participants(&client, &truncated_group).await,
            Some(truncated_members.clone()),
            "the refetch query began after both notices"
        );
        assert_eq!(
            bulk_persisted_participants(&client, &truncated_group).await,
            Some(truncated_members)
        );

        client
            .lock_group_metadata(&truncated_group)
            .await
            .invalidate_for_groups_dirty(third)
            .await;
        assert_eq!(
            bulk_cached_participants(&client, &truncated_group).await,
            None,
            "the third notice landed during the refetch flight"
        );
        for notice in [first, second, third] {
            client.group_metadata_inflight.finish_groups_dirty(notice);
        }
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn routing_refresh_survives_groups_dirty_through_custom_cache() {
        let (client, transport) =
            iq_client_with_group_store(Arc::new(CountingMapCacheStore::new())).await;
        let group: Jid = "120363000000000238@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000574"), Jid::pn("1555000575")];

        let notice = client.note_groups_dirty();
        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().routing_info(&group).await })
        };
        let id = pending_group_query(&transport, 0).await;
        crate::test_utils::answer_iq(&client, &id, &routing_full_result(&id, &group, &members))
            .await;
        let info = query.await.unwrap().unwrap();
        assert_eq!(info.participants, members);
        drop(info);

        client
            .lock_group_metadata(&group)
            .await
            .invalidate_for_groups_dirty(notice)
            .await;
        client.group_metadata_inflight.finish_groups_dirty(notice);

        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(members.clone()),
            "a custom cache reread of the published roster must survive the drain"
        );
        assert_eq!(
            bulk_persisted_participants(&client, &group).await,
            Some(members)
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refresh_survives_groups_dirty_through_custom_cache() {
        let (client, transport) =
            iq_client_with_group_store(Arc::new(CountingMapCacheStore::new())).await;
        let group: Jid = "120363000000000239@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000576")];

        let notice = client.note_groups_dirty();
        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(&id, vec![bulk_full_group_node(&group, &members)]),
        )
        .await;
        refresh.await.unwrap().unwrap();

        client
            .lock_group_metadata(&group)
            .await
            .invalidate_for_groups_dirty(notice)
            .await;
        client.group_metadata_inflight.finish_groups_dirty(notice);

        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(members.clone()),
            "the bulk publish must survive through a custom cache reread"
        );
        assert_eq!(
            bulk_persisted_participants(&client, &group).await,
            Some(members)
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refetch_survives_groups_dirty_through_custom_cache() {
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) =
            iq_client_with_group_store(Arc::new(CountingMapCacheStore::new())).await;
        let full_group: Jid = "120363000000000240@g.us".parse().unwrap();
        let truncated_group: Jid = "120363000000000241@g.us".parse().unwrap();
        let truncated_members = vec![Jid::pn("1555000577"), Jid::pn("1555000578")];

        let notice = client.note_groups_dirty();
        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![
                    bulk_full_group_node(&full_group, &[Jid::pn("1555000579")]),
                    NodeBuilder::new("group")
                        .attr("id", truncated_group.to_string())
                        .attr("truncated", "true")
                        .attr("size", "2")
                        .build(),
                ],
            ),
        )
        .await;
        let (batch_id, _batch_frame) = bulk_sent_frame(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &batch_id,
            &bulk_groups_result(
                &batch_id,
                vec![bulk_full_group_node(&truncated_group, &truncated_members)],
            ),
        )
        .await;
        refresh.await.unwrap().unwrap();

        client
            .lock_group_metadata(&truncated_group)
            .await
            .invalidate_for_groups_dirty(notice)
            .await;
        client.group_metadata_inflight.finish_groups_dirty(notice);

        assert_eq!(
            bulk_cached_participants(&client, &truncated_group).await,
            Some(truncated_members.clone()),
            "the refetch publish must survive through a custom cache reread"
        );
        assert_eq!(
            bulk_persisted_participants(&client, &truncated_group).await,
            Some(truncated_members)
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn routing_capture_includes_notice_during_persisted_read() {
        use crate::store::release::tests::ProbeBackend;

        let (mut probe, _) = ProbeBackend::new();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        probe.gate_method = "get_group_metadata";
        probe.gate_once = true;
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            crate::cache_config::CacheConfig::default(),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000242@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000580")];

        // The cold query parks on its persisted read, holding the lane.
        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().routing_info(&group).await })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("the persisted read parks the cold query")
            .unwrap();
        let notice = client.note_groups_dirty();
        release_tx.send(()).await.unwrap();

        let id = pending_group_query(&transport, 0).await;
        crate::test_utils::answer_iq(&client, &id, &routing_full_result(&id, &group, &members))
            .await;
        let info = query.await.unwrap().unwrap();
        assert_eq!(info.participants, members);

        client
            .lock_group_metadata(&group)
            .await
            .invalidate_for_groups_dirty(notice)
            .await;
        client.group_metadata_inflight.finish_groups_dirty(notice);
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(members.clone()),
            "the IQ started after the notice, so its answer covers the notice"
        );

        // A notice that lands while the IQ itself is in flight still
        // predates no capture and must invalidate the answer.
        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .routing_info_with_freshness(&group, crate::cache::Freshness::Refresh)
                    .await
            })
        };
        let id = pending_group_query(&transport, 1).await;
        let notice = client.note_groups_dirty();
        crate::test_utils::answer_iq(&client, &id, &routing_full_result(&id, &group, &members))
            .await;
        query.await.unwrap().unwrap();
        client
            .lock_group_metadata(&group)
            .await
            .invalidate_for_groups_dirty(notice)
            .await;
        client.group_metadata_inflight.finish_groups_dirty(notice);
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            None,
            "the notice landed during the IQ flight, after the capture"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn routing_refresh_without_durable_blob_records_no_groups_dirty_proof() {
        use crate::store::release::tests::ProbeBackend;

        let (mut probe, _) = ProbeBackend::new();
        probe.noop_group_metadata_put = true;
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            crate::cache_config::CacheConfig::default(),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000243@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000581")];

        let notice = client.note_groups_dirty();
        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().routing_info(&group).await })
        };
        let id = pending_group_query(&transport, 0).await;
        crate::test_utils::answer_iq(&client, &id, &routing_full_result(&id, &group, &members))
            .await;
        let info = query.await.unwrap().unwrap();
        assert_eq!(info.participants, members);
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(members),
            "cache-only publication still serves the routing caller"
        );

        client
            .lock_group_metadata(&group)
            .await
            .invalidate_for_groups_dirty(notice)
            .await;
        client.group_metadata_inflight.finish_groups_dirty(notice);
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            None,
            "a noop durable put leaves no blob, so no proof may protect the copy"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refresh_without_durable_blob_records_no_groups_dirty_proof() {
        use crate::store::release::tests::ProbeBackend;

        let (mut probe, _) = ProbeBackend::new();
        probe.noop_group_metadata_put = true;
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            crate::cache_config::CacheConfig::default(),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000244@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000582")];

        let notice = client.note_groups_dirty();
        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(&id, vec![bulk_full_group_node(&group, &members)]),
        )
        .await;
        refresh.await.unwrap().unwrap();
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(members),
            "cache-only retention still lets the refresh complete"
        );

        client
            .lock_group_metadata(&group)
            .await
            .invalidate_for_groups_dirty(notice)
            .await;
        client.group_metadata_inflight.finish_groups_dirty(notice);
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            None,
            "a noop durable put leaves no blob, so no proof may protect the copy"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refetch_without_durable_blob_records_no_groups_dirty_proof() {
        use crate::store::release::tests::ProbeBackend;
        use wacore_binary::builder::NodeBuilder;

        let (mut probe, _) = ProbeBackend::new();
        probe.noop_group_metadata_put = true;
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            crate::cache_config::CacheConfig::default(),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let full_group: Jid = "120363000000000245@g.us".parse().unwrap();
        let truncated_group: Jid = "120363000000000246@g.us".parse().unwrap();
        let truncated_members = vec![Jid::pn("1555000583")];

        let notice = client.note_groups_dirty();
        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![
                    bulk_full_group_node(&full_group, &[Jid::pn("1555000584")]),
                    NodeBuilder::new("group")
                        .attr("id", truncated_group.to_string())
                        .attr("truncated", "true")
                        .attr("size", "1")
                        .build(),
                ],
            ),
        )
        .await;
        let (batch_id, _batch_frame) = bulk_sent_frame(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &batch_id,
            &bulk_groups_result(
                &batch_id,
                vec![bulk_full_group_node(&truncated_group, &truncated_members)],
            ),
        )
        .await;
        refresh.await.unwrap().unwrap();
        assert_eq!(
            bulk_cached_participants(&client, &truncated_group).await,
            Some(truncated_members),
            "cache-only retention still lets the refresh complete"
        );

        client
            .lock_group_metadata(&truncated_group)
            .await
            .invalidate_for_groups_dirty(notice)
            .await;
        client.group_metadata_inflight.finish_groups_dirty(notice);
        assert_eq!(
            bulk_cached_participants(&client, &truncated_group).await,
            None,
            "a noop durable put leaves no blob, so no proof may protect the copy"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn final_retention_does_not_resurrect_promoted_roster_for_groups_dirty() {
        let (client, _transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        crate::test_utils::authenticate_iq_test_client(&client);
        let group: Jid = "120363000000000247@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000585")];

        let notice = client.note_groups_dirty();
        let published = Arc::new(GroupRoutingInfo::new(members.clone(), AddressingMode::Pn));
        {
            let metadata = client.lock_group_metadata(&group).await;
            assert!(metadata.publish(Arc::clone(&published)).await);
        }
        client.group_metadata_inflight.record_group_server_refresh(
            &group,
            notice,
            Arc::downgrade(&published),
        );

        // A cache-only promotion lands the same roster as a new entry.
        let promoted = Arc::new(GroupRoutingInfo::new(members, AddressingMode::Pn));
        {
            let metadata = client.lock_group_metadata(&group).await;
            metadata
                .cache(
                    Arc::clone(&promoted),
                    CacheSource::Promotion(BlobId::new(
                        &serde_json::to_vec(&published).unwrap(),
                        published.addressing_mode,
                    )),
                )
                .await;
        }

        let scope = client.sync_scope(None);
        let shutdown = client.connection_shutdown_signal();
        client
            .groups()
            .verify_final_retention(&[(group.clone(), Arc::clone(&published))], scope, &shutdown)
            .await
            .unwrap();
        let current = client
            .get_group_cache()
            .get(&group)
            .await
            .expect("final retention keeps the promoted entry cached");
        assert!(
            Arc::ptr_eq(&current, &promoted),
            "final retention must reinsert the current entry, not the earlier publication"
        );

        client
            .lock_group_metadata(&group)
            .await
            .invalidate_for_groups_dirty(notice)
            .await;
        client.group_metadata_inflight.finish_groups_dirty(notice);
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            None,
            "the promoted entry must not regain the earlier publication proof"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn final_retention_renews_current_custom_entry_and_keeps_proof() {
        let store = Arc::new(CountingMapCacheStore::new());
        let (client, _transport) = iq_client_with_group_store(Arc::clone(&store)).await;
        crate::test_utils::authenticate_iq_test_client(&client);
        let group: Jid = "120363000000000248@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000586")];

        let notice = client.note_groups_dirty();
        let published = Arc::new(GroupRoutingInfo::new(members.clone(), AddressingMode::Pn));
        {
            let metadata = client.lock_group_metadata(&group).await;
            assert!(metadata.publish(Arc::clone(&published)).await);
        }
        client.group_metadata_inflight.record_group_server_refresh(
            &group,
            notice,
            Arc::downgrade(&published),
        );

        let scope = client.sync_scope(None);
        let shutdown = client.connection_shutdown_signal();
        let sets_before = store.set_count();
        client
            .groups()
            .verify_final_retention(&[(group.clone(), Arc::clone(&published))], scope, &shutdown)
            .await
            .unwrap();
        assert_eq!(
            store.set_count(),
            sets_before + 1,
            "final retention reinserts the current entry so its TTL restarts"
        );

        client
            .lock_group_metadata(&group)
            .await
            .invalidate_for_groups_dirty(notice)
            .await;
        client.group_metadata_inflight.finish_groups_dirty(notice);
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(members),
            "the unchanged current entry keeps its proof"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn durable_readback_skips_when_this_client_has_no_outstanding_notice() {
        use crate::store::release::tests::ProbeBackend;

        // Another registry bumps the process-wide sequence. This client
        // has no outstanding notice of its own, so a proof can never be
        // recorded here and no readback may run.
        GroupMetadataRegistry::default().note_groups_dirty();

        let (mut probe, _) = ProbeBackend::new();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        probe.gate_method = "get_group_metadata";
        probe.gate_once = true;
        // The persisted read and the retirement-preservation read pass.
        // A durable readback would be the third read and would park.
        probe.gate_skip = 2;
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            crate::cache_config::CacheConfig::default(),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000249@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000587")];

        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().routing_info(&group).await })
        };
        let id = pending_group_query(&transport, 0).await;
        crate::test_utils::answer_iq(&client, &id, &routing_full_result(&id, &group, &members))
            .await;
        let info = tokio::time::timeout(std::time::Duration::from_secs(5), query)
            .await
            .expect("no readback may park a client without an outstanding notice")
            .unwrap()
            .unwrap();
        assert_eq!(info.participants, members);
        assert!(
            entered_rx.try_recv().is_err(),
            "the durable readback gate was never entered"
        );
        let _ = release_tx;
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn durable_readback_holds_no_registry_lock() {
        use crate::store::release::tests::ProbeBackend;

        let (mut probe, _) = ProbeBackend::new();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        probe.gate_method = "get_group_metadata";
        probe.gate_once = true;
        // The retirement-preservation read passes. The durable readback
        // after the publish is the read that parks.
        probe.gate_skip = 1;
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            crate::cache_config::CacheConfig::default(),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000250@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000588")];
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![Jid::pn("1555000589")],
                    AddressingMode::Pn,
                )),
            )
            .await;

        let notice = client.note_groups_dirty();
        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .routing_info_with_freshness(&group, crate::cache::Freshness::Refresh)
                    .await
            })
        };
        let id = pending_group_query(&transport, 0).await;
        crate::test_utils::answer_iq(&client, &id, &routing_full_result(&id, &group, &members))
            .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("the durable readback parks on the gated backend")
            .unwrap();

        // Registration needs the registry lock. It must not wait behind
        // readback I/O parked here.
        let note_client = client.clone();
        let note = tokio::spawn(async move { note_client.note_groups_dirty() });
        let later = tokio::time::timeout(std::time::Duration::from_secs(2), note)
            .await
            .expect("notice registration must not block behind the parked readback")
            .unwrap();
        release_tx.send(()).await.unwrap();
        let info = query.await.unwrap().unwrap();
        assert_eq!(info.participants, members);

        client
            .lock_group_metadata(&group)
            .await
            .invalidate_for_groups_dirty(notice)
            .await;
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(members),
            "the first notice is covered by the durable readback"
        );
        client
            .lock_group_metadata(&group)
            .await
            .invalidate_for_groups_dirty(later)
            .await;
        client.group_metadata_inflight.finish_groups_dirty(notice);
        client.group_metadata_inflight.finish_groups_dirty(later);
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            None,
            "the later notice predates no capture and invalidates"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_durable_readback_cancels_on_retirement() {
        use crate::store::release::tests::ProbeBackend;

        let (mut probe, _) = ProbeBackend::new();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        probe.gate_method = "get_group_metadata";
        probe.gate_once = true;
        // The retirement-preservation read passes. Retention is proven
        // by the warm entry, so the durable readback is the parked read.
        probe.gate_skip = 1;
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            crate::cache_config::CacheConfig::default(),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000251@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000590")];

        let notice = client.note_groups_dirty();
        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(&id, vec![bulk_full_group_node(&group, &members)]),
        )
        .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("the durable readback parks on the gated backend")
            .unwrap();

        client.signal_shutdown_sync();
        let error = tokio::time::timeout(std::time::Duration::from_secs(5), refresh)
            .await
            .expect("retirement cancels the readback without releasing the gate")
            .unwrap()
            .unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::StaleScope),
            "retired readback must report a stale scope: {error}"
        );
        let _ = release_tx.send(()).await;
        let _ = notice;
    }

    #[tokio::test]
    async fn routing_durable_readback_cancels_on_retirement() {
        use crate::store::release::tests::ProbeBackend;

        let (mut probe, _) = ProbeBackend::new();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        probe.gate_method = "get_group_metadata";
        probe.gate_once = true;
        // The retirement-preservation read passes. The durable readback
        // after the publish is the read that parks.
        probe.gate_skip = 1;
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            crate::cache_config::CacheConfig::default(),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000254@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000595")];
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![Jid::pn("1555000596")],
                    AddressingMode::Pn,
                )),
            )
            .await;

        let notice = client.note_groups_dirty();
        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .routing_info_with_freshness(&group, crate::cache::Freshness::Refresh)
                    .await
            })
        };
        let id = pending_group_query(&transport, 0).await;
        crate::test_utils::answer_iq(&client, &id, &routing_full_result(&id, &group, &members))
            .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("the routing readback parks on the gated backend")
            .unwrap();

        client.notify_connection_shutdown();
        let info = tokio::time::timeout(std::time::Duration::from_secs(5), query)
            .await
            .expect("retirement cancels the routing readback without releasing the gate")
            .unwrap()
            .unwrap();
        assert_eq!(
            info.participants, members,
            "the finished publish still answers its caller"
        );

        // The lane is free while the gated backend read never returned.
        let successor_guard = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.lock_group_metadata(&group),
        )
        .await
        .expect("retirement releases the group lane without opening the gate");
        drop(successor_guard);
        assert!(
            client
                .group_metadata_inflight
                .peek_group_server_refresh(&group, notice)
                .is_none(),
            "a cancelled readback records no proof"
        );

        // The successor connection captures a fresh signal and proves.
        client.reset_connection_shutdown();
        let successor = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .routing_info_with_freshness(&group, crate::cache::Freshness::Refresh)
                    .await
            })
        };
        let successor_id = pending_group_query(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &successor_id,
            &routing_full_result(&successor_id, &group, &members),
        )
        .await;
        let _ = release_tx.send(()).await;
        assert_eq!(
            successor.await.unwrap().unwrap().participants,
            members,
            "the successor query advances past the retired attempt"
        );
        assert!(
            client
                .group_metadata_inflight
                .peek_group_server_refresh(&group, notice)
                .is_some(),
            "the successor readback records the proof the retired attempt could not"
        );

        client
            .lock_group_metadata(&group)
            .await
            .invalidate_for_groups_dirty(notice)
            .await;
        client.group_metadata_inflight.finish_groups_dirty(notice);
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(members)
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn preloaded_custom_group_cache_observes_removal_before_first_read() {
        let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
        backend.noop_group_metadata_put = true;
        let backend = Arc::new(backend);
        let store = Arc::new(CountingMapCacheStore::new());
        let group: Jid = "120363000000000280@g.us".parse().unwrap();
        let member = Jid::pn("1555000597");
        let old = GroupRoutingInfo::new(vec![member.clone()], AddressingMode::Pn);
        store.entries.lock().unwrap().insert(
            ("group".to_owned(), group.to_string()),
            serde_json::to_vec(&old).unwrap(),
        );
        let mut config = crate::cache_config::CacheConfig::default();
        config.cache_stores.group_cache = Some(store);
        let (client, _) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            backend.clone(),
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        let peer = crate::test_utils::create_test_client_with_backend(backend).await;
        drop(peer.lock_group_membership_change(&group, None, true).await);
        let groups = client.groups();
        let warm = groups.routing_snapshot(&group).await.unwrap();
        assert!(!groups.retry_membership_agrees(&group, &warm, &member).await);
    }

    #[tokio::test]
    async fn peer_recovery_does_not_wait_indefinitely_for_custom_readback() {
        check_stalled_peer_readback(false).await;
    }

    #[tokio::test]
    async fn disconnect_releases_optional_peer_readback() {
        check_stalled_peer_readback(true).await;
    }

    async fn check_stalled_peer_readback(disconnect: bool) {
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        probe.noop_group_metadata_put = true;
        let backend = Arc::new(probe);
        let store = Arc::new(CountingMapCacheStore::new());
        let mut config = crate::cache_config::CacheConfig::default();
        config.cache_stores.group_cache = Some(store.clone());
        let (client, socket) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            backend.clone(),
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        let peer = crate::test_utils::create_test_client_with_backend(backend).await;
        let group: Jid = "120363000000000283@g.us".parse().unwrap();
        let member = Jid::pn("1555000597");
        if disconnect {
            peer.get_group_cache();
        } else {
            drop(peer.lock_group_membership_change(&group, None, true).await);
        }
        let query = tokio::spawn({
            let client = client.clone();
            let group = group.clone();
            async move { client.groups().routing_info(&group).await }
        });
        let id = pending_group_query(&socket, 0).await;
        let (entered, reading) = async_channel::bounded(1);
        let (_hold, paused) = async_channel::bounded(1);
        *store.pause_read.lock().unwrap() = Some((entered, paused));
        tokio::time::pause();
        crate::test_utils::answer_iq(
            &client,
            &id,
            &routing_full_result(&id, &group, std::slice::from_ref(&member)),
        )
        .await;
        reading.recv().await.unwrap();
        if disconnect {
            client.notify_connection_shutdown();
        } else {
            tokio::time::advance(
                crate::send::OWNED_MARKING_WAIT + std::time::Duration::from_secs(1),
            )
            .await;
        }
        let fresh = tokio::time::timeout(std::time::Duration::from_secs(1), query)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(client.try_group_distribution_lock(&group).await.is_some());
        if disconnect {
            assert!(
                !peer
                    .groups()
                    .retry_membership_agrees(&group, &fresh, &member)
                    .await
            );
            return;
        }
        assert!(
            !client
                .groups()
                .retry_membership_agrees(&group, &fresh, &member)
                .await
        );
    }

    #[tokio::test]
    async fn cache_only_full_routing_reply_recovers_after_a_peer_change() {
        let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
        backend.noop_group_metadata_put = true;
        let backend = Arc::new(backend);
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(backend.clone()).await;
        let peer = crate::test_utils::create_test_client_with_backend(backend).await;
        let group: Jid = "120363000000000281@g.us".parse().unwrap();
        let member = Jid::pn("1555000597");
        let groups = client.groups();
        let old = GroupRoutingInfo::new(vec![member.clone()], AddressingMode::Pn);
        assert!(groups.retry_membership_agrees(&group, &old, &member).await);
        for index in 0..2 {
            drop(peer.lock_group_membership_change(&group, None, true).await);
            assert!(!groups.retry_membership_agrees(&group, &old, &member).await);
            let (result, ()) = tokio::join!(
                groups.routing_info_with_freshness(&group, crate::cache::Freshness::Refresh),
                async {
                    let id = pending_group_query(&transport, index).await;
                    crate::test_utils::answer_iq(
                        &client,
                        &id,
                        &routing_full_result(&id, &group, std::slice::from_ref(&member)),
                    )
                    .await;
                }
            );
            let fresh = result.unwrap();
            assert!(
                groups
                    .retry_membership_agrees(&group, &fresh, &member)
                    .await
            );
        }
    }

    #[tokio::test]
    async fn evicting_a_peer_roster_cannot_confirm_an_omitted_phone() {
        let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
        backend.noop_group_metadata_put = true;
        let backend = Arc::new(backend);
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let peer = crate::test_utils::create_test_client_with_backend(backend).await;
        let group: Jid = "120363000000000298@g.us".parse().unwrap();
        let member = Jid::lid("100000000000101");
        let pair = crate::retry::RetryAlias {
            lid: member.user.clone(),
            pn: "1555000111".into(),
        };
        let warm = GroupRoutingInfo::new(vec![member.clone()], AddressingMode::Lid);
        let groups = client.groups();
        let check = || groups.retry_recipient_agrees(&group, &warm, &member, Some(&pair));
        client.get_group_cache();
        let published = Arc::new(warm.clone());
        let weak = Arc::downgrade(&published);
        recovery_state::confirm_roster(&peer, &group, &published);
        assert!(!check().await);
        drop(published);
        assert!(weak.upgrade().is_none());
        assert!(!check().await);
    }

    #[tokio::test]
    async fn cache_only_retry_accepts_unchanged_peer_refresh_until_a_removal() {
        let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
        backend.noop_group_metadata_put = true;
        let backend = Arc::new(backend);
        let config = crate::cache_config::CacheConfig::default()
            .with_group_cache(crate::cache_config::CacheEntryConfig::new(None, 4));
        let (client, _) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            backend.clone(),
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        let (peer, socket) = crate::test_utils::create_iq_test_client_with_backend(backend).await;
        let group: Jid = "120363000000000285@g.us".parse().unwrap();
        let owner = Jid::pn("1555000597");
        let member = Jid::pn("1555000598");
        let old = vec![owner.clone(), member.clone()];
        let warm = Arc::new(GroupRoutingInfo::new(old.clone(), AddressingMode::Pn));
        assert!(
            client
                .lock_group_metadata(&group)
                .await
                .publish(warm.clone())
                .await
        );
        let groups = client.groups();
        let check = || groups.retry_membership_agrees(&group, &warm, &member);
        assert!(check().await);
        let writer = peer.groups();
        for (index, members) in [old.clone(), old, vec![owner]].into_iter().enumerate() {
            let (result, ()) = tokio::join!(
                async {
                    if index == 1 {
                        writer
                            .refresh_retry_routing(&group, None)
                            .await
                            .unwrap()
                            .info
                    } else {
                        writer
                            .routing_info_with_freshness(&group, crate::cache::Freshness::Refresh)
                            .await
                            .unwrap()
                    }
                },
                async {
                    let id = pending_group_query(&socket, index).await;
                    crate::test_utils::answer_iq(
                        &peer,
                        &id,
                        &routing_full_result(&id, &group, &members),
                    )
                    .await;
                }
            );
            assert_eq!(result.participants, members);
            drop(result);
            assert_eq!(check().await, index < 2);
        }
        drop(peer);
        assert!(!check().await);
        let guard = client
            .lock_group_membership_change(&group, None, true)
            .await;
        assert!(guard.current_or_persisted().await.unwrap().is_none());
        assert!(
            guard.current().await.is_none(),
            "an absent disk row cannot restore the old warm roster"
        );
    }

    #[tokio::test]
    async fn cache_only_peer_registering_during_routing_gets_confirmation() {
        let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
        backend.noop_group_metadata_put = true;
        let backend = Arc::new(backend);
        let (client, socket) =
            crate::test_utils::create_iq_test_client_with_backend(backend.clone()).await;
        let peer = crate::test_utils::create_test_client_with_backend(backend).await;
        let group: Jid = "120363000000000289@g.us".parse().unwrap();
        let member = Jid::pn("1555000597");
        let warm = Arc::new(GroupRoutingInfo::new(
            vec![member.clone()],
            AddressingMode::Pn,
        ));
        let groups = client.groups();
        let (result, ()) = tokio::join!(groups.routing_info(&group), async {
            let id = pending_group_query(&socket, 0).await;
            assert!(peer.initialized_group_cache().is_none());
            peer.get_group_cache()
                .insert(group.clone(), warm.clone())
                .await;
            crate::test_utils::answer_iq(
                &client,
                &id,
                &routing_full_result(&id, &group, &warm.participants),
            )
            .await;
        });
        assert_eq!(result.unwrap().participants, warm.participants);
        assert!(
            peer.groups()
                .retry_membership_agrees(&group, &warm, &member)
                .await
        );
        drop(
            client
                .lock_group_membership_change(&group, None, true)
                .await,
        );
        assert!(
            !peer
                .groups()
                .retry_membership_agrees(&group, &warm, &member)
                .await
        );
    }

    #[tokio::test]
    async fn warm_routing_accepts_an_identical_peer_confirmation() {
        check_overlapping_announcement(false).await;
    }

    #[tokio::test]
    async fn warm_routing_cannot_undo_a_peer_announcement_change() {
        check_overlapping_announcement(true).await;
    }

    #[tokio::test]
    async fn custom_cache_accepts_the_new_announcement_when_both_replies_agree() {
        use wacore_binary::{NodeContent, builder::NodeBuilder};
        let backend = crate::test_utils::create_test_backend().await;
        let mut config = crate::cache_config::CacheConfig::default();
        config.cache_stores.group_cache = Some(Arc::new(CountingMapCacheStore::new()));
        let (client, socket) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            backend.clone(),
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        let (peer, transport) =
            crate::test_utils::create_iq_test_client_with_backend(backend).await;
        let group: Jid = "120363000000000291@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000597")];
        let mut old = GroupRoutingInfo::new(members.clone(), AddressingMode::Pn);
        old.is_community_announce = Some(false);
        assert!(
            client
                .lock_group_metadata(&group)
                .await
                .publish(Arc::new(old))
                .await
        );
        let answer = |id: &str| {
            let mut node = routing_full_result(id, &group, &members);
            let Some(NodeContent::Nodes(nodes)) = &mut node.content else {
                unreachable!()
            };
            let Some(NodeContent::Nodes(children)) = &mut nodes[0].content else {
                unreachable!()
            };
            children.push(NodeBuilder::new("default_sub_group").build());
            node
        };
        let groups = client.groups();
        let (result, ()) = tokio::join!(
            groups.routing_info_with_freshness(&group, crate::cache::Freshness::Refresh),
            async {
                let id = pending_group_query(&socket, 0).await;
                let writer = peer.groups();
                let (reply, ()) = tokio::join!(writer.refresh_retry_routing(&group, None), async {
                    let other = pending_group_query(&transport, 0).await;
                    crate::test_utils::answer_iq(&peer, &other, &answer(&other)).await;
                });
                assert_eq!(reply.unwrap().is_community_announce, Some(true));
                crate::test_utils::answer_iq(&client, &id, &answer(&id)).await;
            }
        );
        assert_eq!(result.unwrap().is_community_announce, Some(true));
        assert!(client.is_community_announce_group(&group).await.unwrap());
        assert_eq!(socket.sent_count(), 1);
    }

    async fn check_overlapping_announcement(changed: bool) {
        use wacore_binary::{NodeContent, builder::NodeBuilder};
        for full in [true, false] {
            let backend = crate::test_utils::create_test_backend().await;
            let (client, socket) =
                crate::test_utils::create_iq_test_client_with_backend(backend.clone()).await;
            let (peer, transport) =
                crate::test_utils::create_iq_test_client_with_backend(backend).await;
            let group: Jid = "120363000000000288@g.us".parse().unwrap();
            let members = vec![Jid::pn("1555000597")];
            let mut old = GroupRoutingInfo::new(members.clone(), AddressingMode::Pn);
            if changed {
                old.is_community_announce = Some(false);
            }
            let warm = Arc::new(old);
            assert!(client.lock_group_metadata(&group).await.publish(warm).await);
            let groups = client.groups();
            let (result, ()) = tokio::join!(
                groups.routing_info_with_freshness(&group, crate::cache::Freshness::Refresh),
                async {
                    let id = pending_group_query(&socket, 0).await;
                    let writer = peer.groups();
                    let (reply, ()) =
                        tokio::join!(writer.refresh_retry_routing(&group, None), async {
                            let other = pending_group_query(&transport, 0).await;
                            let mut answer = routing_full_result(&other, &group, &members);
                            if changed {
                                let Some(NodeContent::Nodes(nodes)) = &mut answer.content else {
                                    unreachable!()
                                };
                                let Some(NodeContent::Nodes(children)) = &mut nodes[0].content
                                else {
                                    unreachable!()
                                };
                                children.push(NodeBuilder::new("default_sub_group").build());
                            }
                            crate::test_utils::answer_iq(&peer, &other, &answer).await;
                        });
                    let reply = reply.unwrap();
                    assert_eq!(reply.participants, members);
                    assert_eq!(reply.is_community_announce, Some(changed));
                    let answer = if full {
                        routing_full_result(&id, &group, &members)
                    } else {
                        iq_result(&id, &group)
                    };
                    crate::test_utils::answer_iq(&client, &id, &answer).await;
                }
            );
            if changed {
                assert!(result.is_err());
                assert!(groups.routing_snapshot(&group).await.is_none());
                let bytes = client
                    .persistence_manager
                    .backend()
                    .get_group_metadata(&group.to_string())
                    .await
                    .unwrap()
                    .unwrap();
                let persisted: GroupRoutingInfo = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(persisted.is_community_announce, Some(true));
                assert_eq!(socket.sent_count(), 1);
                continue;
            }
            assert_eq!(result.unwrap().participants, members);
            assert_eq!(
                groups.routing_snapshot(&group).await.unwrap().participants,
                members
            );
            assert_eq!(socket.sent_count(), 1);
        }
    }

    #[tokio::test]
    async fn cache_only_retry_never_forgets_a_peer_removal_on_overflow() {
        use recovery_state::{Event, observe_caches};
        let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
        backend.noop_group_metadata_put = true;
        let backend = Arc::new(backend);
        let a = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let b = crate::test_utils::create_test_client_with_backend(backend).await;
        let group = |i: usize| format!("12036300000012{i:04}@g.us").parse::<Jid>().unwrap();
        let member = Jid::pn("1555000597");
        let warm = Arc::new(GroupRoutingInfo::new(
            vec![member.clone()],
            AddressingMode::Pn,
        ));
        let first = group(0);
        let groups = a.groups();
        let check = || groups.retry_membership_agrees(&first, &warm, &member);
        assert!(check().await);
        for i in 0..=MAX_GROUP_SERVER_REFRESH_PROOFS {
            let jid = group(i);
            drop(b.lock_group_membership_change(&jid, None, true).await);
            assert!(!check().await);
        }
        observe_caches(&a, &first, Event::Verified(None));
        assert!(check().await);
        for i in 1..=MAX_GROUP_SERVER_REFRESH_PROOFS {
            recovery_state::confirm_roster(&b, &group(i), &warm);
        }
        assert!(check().await);
        drop(b.lock_group_membership_change(&group(1), None, true).await);
        assert!(
            !groups
                .retry_membership_agrees(&group(1), &warm, &member)
                .await
        );
        drop(b.lock_group_membership_change(&first, None, true).await);
        assert!(!check().await);
    }

    #[tokio::test]
    async fn cancelled_phone_fill_keeps_a_cold_peer_edit_unconfirmed() {
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let (entered, reading) = async_channel::bounded(1);
        let (_release, paused) = async_channel::bounded(1);
        probe.gate_method = "get_lid_mapping";
        probe.gate_once = true;
        probe.entered = Some(entered);
        probe.gate = Some(paused);
        let backend = Arc::new(probe);
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let peer = crate::test_utils::create_test_client_with_backend(backend).await;
        let group: Jid = "120363000000000308@g.us".parse().unwrap();
        let roster = GroupRoutingInfo::new(vec![Jid::lid("100000000000101")], AddressingMode::Lid);
        client.get_group_cache();
        peer.lock_group_metadata(&group)
            .await
            .publish_scoped(Arc::new(roster), None)
            .await
            .unwrap();
        assert!(!recovery_state::needs_confirmation(&peer, &group));
        {
            let guard = client
                .lock_group_membership_change(&group, None, true)
                .await;
            let loading = guard.current_or_persisted();
            tokio::pin!(loading);
            tokio::select! {
                result = reading.recv() => result.unwrap(),
                _ = &mut loading => panic!("expected a pending phone lookup"),
                _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => panic!("lookup never started"),
            }
        }
        assert!(recovery_state::needs_confirmation(&peer, &group));
    }

    #[tokio::test]
    async fn cache_only_writer_can_patch_its_own_confirmed_publication_twice() {
        let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
        backend.noop_group_metadata_put = true;
        let backend = Arc::new(backend);
        let client = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let peer = crate::test_utils::create_test_client_with_backend(backend).await;
        let group: Jid = "120363000000000307@g.us".parse().unwrap();
        let owner = Jid::pn("1555000597");
        let old = Arc::new(GroupRoutingInfo::new(
            vec![owner.clone()],
            AddressingMode::Pn,
        ));
        client
            .get_group_cache()
            .insert(group.clone(), old.clone())
            .await;
        recovery_state::confirm_roster(&peer, &group, &old);
        let mut expected = vec![owner];
        for new in [Jid::pn("1555000598"), Jid::pn("1555000599")] {
            let guard = client
                .lock_group_membership_change(&group, None, true)
                .await;
            let mut base = guard.current_or_persisted().await.unwrap().unwrap();
            assert_eq!(base.info().participants, expected);
            base.info_mut().add_participants([(&new, None)]);
            guard.publish_patch_scoped(base, None).await.unwrap();
            expected.push(new);
            assert_eq!(guard.current().await.unwrap().participants, expected);
        }
        assert!(bulk_persisted_participants(&client, &group).await.is_none());
        assert!(
            !peer
                .groups()
                .retry_membership_agrees(&group, &old, &expected[0])
                .await
        );
    }

    #[tokio::test]
    async fn local_patch_replaces_a_peers_previous_patch_proof() {
        check_local_patch_after_peer_removal(true).await;
        check_local_patch_after_peer_removal(false).await;
    }

    async fn check_local_patch_after_peer_removal(replay: bool) {
        let backend = crate::test_utils::create_test_backend().await;
        let a = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let b = crate::test_utils::create_test_client_with_backend(backend).await;
        let group: Jid = "120363000000000304@g.us".parse().unwrap();
        let member = Jid::pn("1555000597");
        let removed = Jid::pn("1555000598");
        let old = Arc::new(GroupRoutingInfo::new(
            vec![member.clone(), removed.clone()],
            AddressingMode::Pn,
        ));
        assert!(
            a.lock_group_metadata(&group)
                .await
                .publish(old.clone())
                .await
        );
        b.get_group_cache().insert(group.clone(), old).await;
        let added = Jid::pn("1555000599");
        for (index, client) in [&b, &a].into_iter().enumerate() {
            let guard = client
                .lock_group_membership_change(&group, None, true)
                .await;
            let mut loaded = guard.current_or_persisted().await.unwrap().unwrap();
            if index == 0 || replay {
                loaded
                    .info_mut()
                    .remove_participants(&[removed.user.as_str()]);
            } else {
                loaded.info_mut().add_participants([(&added, None)]);
            }
            guard.publish_patch_scoped(loaded, None).await.unwrap();
        }
        assert!(
            !bulk_persisted_participants(&a, &group)
                .await
                .unwrap()
                .contains(&removed)
        );
        for client in [&a, &b] {
            let groups = client.groups();
            let warm = groups.routing_snapshot(&group).await.unwrap();
            if replay || Arc::ptr_eq(client, &b) {
                assert_eq!(warm.participants, vec![member.clone()]);
            } else {
                assert_eq!(warm.participants, vec![member.clone(), added.clone()]);
            }
            assert!(groups.retry_membership_agrees(&group, &warm, &member).await);
            assert!(
                !groups
                    .retry_membership_agrees(&group, &warm, &removed)
                    .await
            );
        }
    }

    #[tokio::test]
    async fn disk_verified_bulk_recovery_releases_a_peers_write_veto() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let fail = Arc::new(AtomicBool::new(false));
        probe.fail_before_method = Some(("put_group_metadata", fail.clone()));
        let backend = Arc::new(probe);
        let peer = crate::test_utils::create_test_client_with_backend(backend.clone()).await;
        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let mut config = crate::cache_config::CacheConfig::default();
        config.cache_stores.group_cache = Some(store.clone());
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            backend,
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000305@g.us".parse().unwrap();
        let member = Jid::pn("1555000597");
        let removed = Jid::pn("1555000598");
        let old = Arc::new(GroupRoutingInfo::new(
            vec![member.clone(), removed.clone()],
            AddressingMode::Pn,
        ));
        assert!(
            peer.lock_group_metadata(&group)
                .await
                .publish(old.clone())
                .await
        );
        let fresh = Arc::new(GroupRoutingInfo::new(
            vec![member.clone()],
            AddressingMode::Pn,
        ));
        fail.store(true, Ordering::SeqCst);
        assert!(
            !client
                .lock_group_metadata(&group)
                .await
                .publish(fresh.clone())
                .await
        );
        fail.store(false, Ordering::SeqCst);
        assert!(recovery_state::needs_confirmation(&peer, &group));
        store.fail_set.store(true, Ordering::SeqCst);
        let refresh = spawn_bulk_refresh(&client);
        let (id, _) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(&id, vec![bulk_full_group_node(&group, &fresh.participants)]),
        )
        .await;
        refresh.await.unwrap().unwrap();
        assert_eq!(
            bulk_persisted_participants(&client, &group).await,
            Some(fresh.participants.clone())
        );
        assert!(client.groups().routing_snapshot(&group).await.is_none());
        assert!(
            peer.groups()
                .retry_membership_agrees(&group, &old, &member)
                .await
        );
        assert!(
            !peer
                .groups()
                .retry_membership_agrees(&group, &old, &removed)
                .await
        );
        let guard = peer.lock_group_membership_change(&group, None, true).await;
        let mut loaded = guard.current_or_persisted().await.unwrap().unwrap();
        assert_eq!(loaded.info().participants, fresh.participants);
        loaded
            .info_mut()
            .add_participants([(&Jid::pn("1555000599"), None)]);
        guard.publish_patch_scoped(loaded, None).await.unwrap();
        drop(guard);
        let current = peer.groups().routing_snapshot(&group).await.unwrap();
        assert!(!current.participants.contains(&removed));
        assert!(
            peer.groups()
                .retry_membership_agrees(&group, &current, &member)
                .await
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn cold_routing_rechecks_failed_patch_after_waiting_for_the_lane() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let fail = Arc::new(AtomicBool::new(false));
        probe.fail_before_method = Some(("put_group_metadata", fail.clone()));
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let group: Jid = "120363000000000306@g.us".parse().unwrap();
        let member = Jid::pn("1555000597");
        let removed = Jid::pn("1555000598");
        let old = GroupRoutingInfo::new(vec![member.clone(), removed.clone()], AddressingMode::Pn);
        client
            .persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&old).unwrap())
            .await
            .unwrap();
        let guard = client
            .lock_group_membership_change(&group, None, true)
            .await;
        let mut loaded = guard.current_or_persisted().await.unwrap().unwrap();
        loaded
            .info_mut()
            .remove_participants(&[removed.user.as_str()]);
        let groups = client.groups();
        let query = groups.routing_info(&group);
        tokio::pin!(query);
        assert!(futures::poll!(&mut query).is_pending());
        fail.store(true, Ordering::SeqCst);
        assert!(guard.publish_patch_scoped(loaded, None).await.is_err());
        fail.store(false, Ordering::SeqCst);
        drop(guard);
        let (result, ()) = tokio::join!(query, async {
            let id = pending_group_query(&transport, 0).await;
            let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
            let conditional = sent
                .get()
                .get_optional_child("query")
                .unwrap()
                .attrs()
                .optional_string("phash")
                .is_some();
            let reply = if conditional {
                iq_result(&id, &group)
            } else {
                routing_full_result(&id, &group, std::slice::from_ref(&member))
            };
            crate::test_utils::answer_iq(&client, &id, &reply).await;
            assert!(!conditional);
        });
        assert_eq!(result.unwrap().participants, vec![member]);
        assert!(!recovery_state::needs_confirmation(&client, &group));
        assert_eq!(transport.sent_count(), 1);
    }

    #[tokio::test]
    async fn retry_membership_fails_closed_on_unreadable_or_incompatible_storage() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let failed = Arc::new(AtomicBool::new(true));
        probe.fail_before_method = Some(("get_group_metadata", failed.clone()));
        let (client, _) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let group: Jid = "120363000000000277@g.us".parse().unwrap();
        let member = Jid::pn("1555000597");
        let groups = client.groups();
        let warm = GroupRoutingInfo::new(vec![member.clone()], AddressingMode::Pn);
        let check = || groups.retry_membership_agrees(&group, &warm, &member);
        assert!(!check().await);
        failed.store(false, Ordering::SeqCst);
        let backend = client.persistence_manager.backend();
        let key = group.to_string();
        backend.put_group_metadata(&key, b"invalid").await.unwrap();
        assert!(!check().await);
        for mode in [AddressingMode::Lid, AddressingMode::Pn] {
            let data = GroupRoutingInfo::new(vec![member.clone()], mode);
            backend
                .put_group_metadata(&key, &serde_json::to_vec(&data).unwrap())
                .await
                .unwrap();
            assert_eq!(check().await, mode == AddressingMode::Pn);
        }
        recovery_state::blob_remember(&client, &group);
        assert!(!check().await);
    }

    #[tokio::test]
    async fn retry_read_crossing_a_shared_cache_publish_keeps_the_new_roster() {
        check_read_during_publication(false, false).await;
        check_read_during_publication(true, false).await;
    }

    #[tokio::test]
    async fn retry_read_crossing_a_publish_rejects_a_store_that_kept_the_old_roster() {
        check_read_during_publication(false, true).await;
    }

    async fn check_read_during_publication(hold_writer: bool, stale: bool) {
        let store = Arc::new(CountingMapCacheStore::new());
        let (client, _) = iq_client_with_group_store(store.clone()).await;
        let (peer, _) = iq_client_with_group_store(store.clone()).await;
        let group: Jid = "120363000000000274@g.us".parse().unwrap();
        let old = Arc::new(GroupRoutingInfo::new(
            vec![Jid::pn("1555000597")],
            AddressingMode::Pn,
        ));
        assert!(
            client
                .lock_group_metadata(&group)
                .await
                .publish(old.clone())
                .await
        );
        let fresh = Arc::new(GroupRoutingInfo::new(
            vec![Jid::pn("1555000598")],
            AddressingMode::Pn,
        ));
        let (entered, reading) = async_channel::bounded(1);
        let (resume, paused) = async_channel::bounded(1);
        *store.pause_read.lock().unwrap() = Some((entered, paused));
        let groups = client.groups();
        let (snapshot, writer) = tokio::join!(groups.retry_roster(&group), async {
            reading.recv().await.unwrap();
            let writer = peer.lock_group_metadata(&group).await;
            assert!(writer.publish(fresh.clone()).await);
            if stale {
                store.entries.lock().unwrap().insert(
                    ("group".to_owned(), group.to_string()),
                    serde_json::to_vec(&old).unwrap(),
                );
            }
            let held = hold_writer.then_some(writer);
            resume.send(()).await.unwrap();
            held
        });
        drop(writer);
        let snapshot = snapshot.unwrap();
        let guard = client.lock_group_metadata(&group).await;
        if stale {
            assert_eq!(snapshot.publication_identity(), old.publication_identity());
            assert!(!guard.matches_retry_snapshot(&snapshot).await);
            assert!(peer.groups().routing_snapshot(&group).await.is_none());
            return;
        }
        assert_eq!(
            snapshot.publication_identity(),
            fresh.publication_identity()
        );
        assert!(guard.matches_retry_snapshot(&snapshot).await);
        assert!(!recovery_state::warm_rejected_contains(&peer, &group));
        assert!(same_routing_snapshot(
            Some(&fresh),
            peer.groups().routing_snapshot(&group).await.as_ref()
        ));
    }

    #[tokio::test]
    async fn retry_started_during_a_peer_disk_patch_cannot_use_the_old_private_roster() {
        let backend = crate::test_utils::create_test_backend().await;
        let (client, _) =
            crate::test_utils::create_iq_test_client_with_backend(backend.clone()).await;
        let (peer, _) = crate::test_utils::create_iq_test_client_with_backend(backend).await;
        let group: Jid = "120363000000000273@g.us".parse().unwrap();
        let info = Arc::new(GroupRoutingInfo::new(
            vec![Jid::pn("1555000598")],
            AddressingMode::Pn,
        ));
        assert!(client.lock_group_metadata(&group).await.publish(info).await);
        let writer = peer.lock_group_membership_change(&group, None, true).await;
        let mut loaded = writer.current_or_persisted().await.unwrap().unwrap();
        loaded.info_mut().remove_participants(&["1555000598"]);
        let expected = client.groups().retry_roster(&group).await.unwrap();
        writer.publish_patch_scoped(loaded, None).await.unwrap();
        drop(writer);
        let reader = client.lock_group_metadata(&group).await;
        assert!(!reader.matches_retry_snapshot(&expected).await);
        assert!(reader.current().await.is_none());
    }

    #[tokio::test]
    async fn warm_routing_reply_cannot_confirm_a_removal_that_failed_during_the_query() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore_binary::builder::NodeBuilder;
        for (full, fail_write) in [(true, true), (true, false), (false, false)] {
            let (mut backend, _) = crate::store::release::tests::ProbeBackend::new();
            let fail_get = Arc::new(AtomicBool::new(false));
            let fail_put = Arc::new(AtomicBool::new(false));
            backend.fail_before_method = Some(("get_group_metadata", fail_get.clone()));
            backend.fail_before_method_2 = Some(("put_group_metadata", fail_put.clone()));
            let store = Arc::new(crate::test_utils::FailingCacheStore::default());
            let mut config = crate::cache_config::CacheConfig::default();
            config.cache_stores.group_cache = Some(store.clone());
            let (client, socket) =
                crate::test_utils::create_iq_test_client_with_runtime_and_config(
                    Arc::new(backend),
                    Arc::new(crate::runtime_impl::TokioRuntime),
                    config,
                )
                .await;
            let group: Jid = "120363000000000309@g.us".parse().unwrap();
            let owner = Jid::pn("1555000597");
            let removed = Jid::pn("1555000598");
            let old = vec![owner.clone(), removed.clone()];
            let info = Arc::new(GroupRoutingInfo::new(old.clone(), AddressingMode::Pn));
            assert!(client.lock_group_metadata(&group).await.publish(info).await);
            let groups = client.groups();
            let (result, ()) = tokio::join!(
                groups.routing_for_send(&group, crate::cache::Freshness::Refresh),
                async {
                    let id = pending_group_query(&socket, 0).await;
                    let removal = NodeBuilder::new("notification")
                        .attr("type", "w:gp2")
                        .attr("from", &group)
                        .attr("id", "overlapping-remove")
                        .children([NodeBuilder::new("remove")
                            .children([NodeBuilder::new("participant")
                                .attr("jid", &removed)
                                .build()])
                            .build()])
                        .build();
                    store.fail_get.store(true, Ordering::Release);
                    fail_get.store(true, Ordering::Release);
                    client
                        .process_node(crate::test_utils::node_to_owned_ref(&removal))
                        .await;
                    store.fail_get.store(false, Ordering::Release);
                    fail_get.store(false, Ordering::Release);
                    assert!(recovery_state::needs_confirmation(&client, &group));
                    fail_put.store(fail_write, Ordering::Release);
                    let reply = if full {
                        routing_full_result(&id, &group, &old)
                    } else {
                        iq_result(&id, &group)
                    };
                    crate::test_utils::answer_iq(&client, &id, &reply).await;
                }
            );
            assert!(
                result.is_err(),
                "the overlapping reply must not reach distribution"
            );
            assert!(recovery_state::needs_confirmation(&client, &group));
            assert!(groups.routing_snapshot(&group).await.is_none());
            assert_eq!(store.set_calls.load(Ordering::Acquire), 1);
            assert_eq!(socket.sent_count(), 1);
            fail_put.store(false, Ordering::Release);
            let (fresh, ()) = tokio::join!(
                groups.routing_for_send(&group, crate::cache::Freshness::CachePreferred),
                async {
                    let id = pending_group_query(&socket, 1).await;
                    let reply = routing_full_result(&id, &group, std::slice::from_ref(&owner));
                    crate::test_utils::answer_iq(&client, &id, &reply).await;
                }
            );
            let fresh = fresh.unwrap();
            assert_eq!(fresh.info.participants, vec![owner]);
            assert!(fresh.can_distribute(&client, &group));
            assert!(!recovery_state::needs_confirmation(&client, &group));
            assert_eq!(socket.sent_count(), 2);
        }
    }

    #[tokio::test]
    async fn older_warm_reply_does_not_hide_a_peers_fresh_shared_roster() {
        for (full, group_id) in [
            (true, "120363000000000312@g.us"),
            (false, "120363000000000313@g.us"),
        ] {
            let store = Arc::new(CountingMapCacheStore::new());
            let (client, socket) = iq_client_with_group_store(store.clone()).await;
            let (peer, transport) = iq_client_with_group_store(store).await;
            let group: Jid = group_id.parse().unwrap();
            let owner = Jid::pn("1555000597");
            let removed = Jid::pn("1555000598");
            let old = vec![owner.clone(), removed];
            let info = Arc::new(GroupRoutingInfo::new(old.clone(), AddressingMode::Pn));
            assert!(client.lock_group_metadata(&group).await.publish(info).await);
            let groups = client.groups();
            let (result, ()) = tokio::join!(
                groups.routing_info_with_freshness(&group, crate::cache::Freshness::Refresh),
                async {
                    let id = pending_group_query(&socket, 0).await;
                    // Another backend sharing the cache publishes the
                    // verified post-removal roster while this query is in
                    // flight, then this backend's removal apply fails.
                    let peer_groups = peer.groups();
                    let (fresh, ()) = tokio::join!(
                        peer_groups
                            .routing_info_with_freshness(&group, crate::cache::Freshness::Refresh),
                        async {
                            let other = pending_group_query(&transport, 0).await;
                            crate::test_utils::answer_iq(
                                &peer,
                                &other,
                                &routing_full_result(&other, &group, std::slice::from_ref(&owner)),
                            )
                            .await;
                        }
                    );
                    assert_eq!(fresh.unwrap().participants, vec![owner.clone()]);
                    drop(recovery_state::UnconfirmedChange(Some((&client, &group))));
                    assert!(recovery_state::needs_confirmation(&client, &group));
                    let reply = if full {
                        routing_full_result(&id, &group, &old)
                    } else {
                        iq_result(&id, &group)
                    };
                    crate::test_utils::answer_iq(&client, &id, &reply).await;
                }
            );
            assert!(result.is_err(), "the older reply must not be served");
            assert!(recovery_state::needs_confirmation(&client, &group));
            assert!(!recovery_state::warm_rejected_contains(&client, &group));
            assert!(!recovery_state::warm_rejected_contains(&peer, &group));
            assert_eq!(
                peer.groups()
                    .routing_snapshot(&group)
                    .await
                    .unwrap()
                    .participants,
                vec![owner.clone()]
            );
            assert_eq!(
                groups.routing_snapshot(&group).await.unwrap().participants,
                vec![owner]
            );
        }
    }

    #[tokio::test]
    async fn failed_current_read_still_suppresses_the_stale_shared_roster() {
        use std::sync::atomic::Ordering;
        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let make_client = |store: Arc<crate::test_utils::FailingCacheStore>| async move {
            let mut config = crate::cache_config::CacheConfig::default();
            config.cache_stores.group_cache = Some(store);
            crate::test_utils::create_iq_test_client_with_runtime_and_config(
                crate::test_utils::create_test_backend().await,
                Arc::new(crate::runtime_impl::TokioRuntime),
                config,
            )
            .await
        };
        let (client, socket) = make_client(store.clone()).await;
        let (peer, _transport) = make_client(store.clone()).await;
        let group: Jid = "120363000000000314@g.us".parse().unwrap();
        let old = vec![Jid::pn("1555000597"), Jid::pn("1555000598")];
        let info = Arc::new(GroupRoutingInfo::new(old.clone(), AddressingMode::Pn));
        assert!(client.lock_group_metadata(&group).await.publish(info).await);
        let groups = client.groups();
        let (result, ()) = tokio::join!(
            groups.routing_info_with_freshness(&group, crate::cache::Freshness::Refresh),
            async {
                let id = pending_group_query(&socket, 0).await;
                drop(recovery_state::UnconfirmedChange(Some((&client, &group))));
                // The post-IQ read of the shared entry fails, so it cannot
                // be told apart from a peer's fresh publication.
                store.fail_get.store(true, Ordering::Release);
                crate::test_utils::answer_iq(&client, &id, &routing_full_result(&id, &group, &old))
                    .await;
            }
        );
        assert!(result.is_err());
        store.fail_get.store(false, Ordering::Release);
        assert!(recovery_state::needs_confirmation(&client, &group));
        assert!(recovery_state::warm_rejected_contains(&peer, &group));
        assert!(peer.groups().routing_snapshot(&group).await.is_none());
    }

    #[tokio::test]
    async fn rejected_warm_reply_preserves_a_persisted_rejection() {
        let store = Arc::new(CountingMapCacheStore::new());
        let (client, socket) = iq_client_with_group_store(store.clone()).await;
        let (peer, _transport) = iq_client_with_group_store(store).await;
        let group: Jid = "120363000000000315@g.us".parse().unwrap();
        let old = vec![Jid::pn("1555000597"), Jid::pn("1555000598")];
        let info = Arc::new(GroupRoutingInfo::new(old.clone(), AddressingMode::Pn));
        assert!(
            peer.lock_group_metadata(&group)
                .await
                .publish(info.clone())
                .await
        );
        let groups = client.groups();
        let (result, ()) = tokio::join!(
            groups.routing_info_with_freshness(&group, crate::cache::Freshness::Refresh),
            async {
                let id = pending_group_query(&socket, 0).await;
                // A failed insert on the peer leaves stale bytes behind a
                // Persisted rejection; this backend's removal then fails.
                recovery_state::reject_cache(&peer, &group, BlobId::of(&info));
                drop(recovery_state::UnconfirmedChange(Some((&client, &group))));
                crate::test_utils::answer_iq(&client, &id, &routing_full_result(&id, &group, &old))
                    .await;
            }
        );
        assert!(result.is_err());
        assert!(matches!(
            recovery_state::rejection(&peer, &group),
            Some(recovery_state::Rejection::Persisted(_))
        ));
    }

    #[tokio::test]
    async fn distribution_rejects_a_removal_in_the_same_shared_cache() {
        let store = Arc::new(CountingMapCacheStore::new());
        let (client, _) = iq_client_with_group_store(store.clone()).await;
        let (peer, _) = iq_client_with_group_store(store).await;
        let group: Jid = "120363000000000324@g.us".parse().unwrap();
        let member = Jid::pn("1555000597");
        let old = Arc::new(GroupRoutingInfo::new(
            vec![member.clone()],
            AddressingMode::Pn,
        ));
        assert!(client.lock_group_metadata(&group).await.publish(old).await);
        let groups = client.groups();
        let send = groups
            .routing_for_send(&group, crate::cache::Freshness::CachePreferred)
            .await
            .unwrap();
        assert!(send.can_distribute(&client, &group));
        {
            let guard = peer.lock_group_membership_change(&group, None, true).await;
            let during = groups
                .routing_for_send(&group, crate::cache::Freshness::CachePreferred)
                .await
                .unwrap();
            assert!(!during.can_distribute(&client, &group));
            let mut loaded = guard.current_or_persisted().await.unwrap().unwrap();
            loaded
                .info_mut()
                .remove_participants(&[member.user.as_str()]);
            guard.publish_patch_scoped(loaded, None).await.unwrap();
        }
        assert!(
            groups
                .routing_snapshot(&group)
                .await
                .unwrap()
                .participants
                .is_empty()
        );
        assert!(!send.can_distribute(&client, &group));
    }

    #[tokio::test]
    async fn denied_retry_does_not_read_a_stalled_cache_under_the_group_lock() {
        let store = Arc::new(CountingMapCacheStore::new());
        let (client, _) = iq_client_with_group_store(store.clone()).await;
        let group: Jid = "120363000000000325@g.us".parse().unwrap();
        let guard = client.lock_group_metadata(&group).await;
        drop(recovery_state::UnconfirmedChange(Some((&client, &group))));
        let (entered, seen) = async_channel::bounded(1);
        let (_release, paused) = async_channel::bounded(1);
        *store.pause_read.lock().unwrap() = Some((entered, paused));
        for own in [true, false] {
            let read = guard.retry_snapshot(own);
            tokio::pin!(read);
            assert!(matches!(
                futures::poll!(read),
                std::task::Poll::Ready(Err(RetryPrepareError::GroupRoutingUnavailable))
            ));
        }
        assert!(seen.is_empty());
        drop(guard);
        tokio::time::pause();
        let hint = tokio::time::timeout(
            crate::send::OWNED_MARKING_WAIT + std::time::Duration::from_secs(1),
            client.groups().retry_membership_hint(&group),
        )
        .await
        .expect("a stalled hint must release the receipt");
        tokio::time::resume();
        assert!(hint.is_none());
    }

    #[tokio::test]
    async fn pending_retirement_precedes_a_stalled_membership_hint() {
        let store = Arc::new(CountingMapCacheStore::new());
        let (client, transport) = iq_client_with_group_store(store.clone()).await;
        let group: Jid = "120363000000000329@g.us".parse().unwrap();
        let key = group.to_string();
        let participant = "1555000597@s.whatsapp.net";
        let id = "DENIED-PENDING";
        let mut message = wa::Message::default();
        message.conversation = Some("hi".into());
        client.add_recent_message(&group, id, &message, None).await;
        let backend = client.persistence_manager.backend();
        backend
            .set_sender_key_status(&key, &[(participant, true)])
            .await
            .unwrap();
        backend
            .put_group_retirement_intent(&key, &GroupRetirementToken::from_bytes([5; 16]))
            .await
            .unwrap();
        drop(recovery_state::UnconfirmedChange(Some((&client, &group))));
        let (entered, seen) = async_channel::bounded(1);
        let (_release, paused) = async_channel::bounded(1);
        *store.pause_read.lock().unwrap() = Some((entered, paused));
        tokio::time::pause();
        tokio::time::timeout(
            crate::send::OWNED_MARKING_WAIT + std::time::Duration::from_secs(1),
            crate::retry::tests::drive_group_retry(&client, &group, participant, id, false),
        )
        .await
        .unwrap();
        tokio::time::resume();
        assert!(
            backend
                .group_retirement_intent(&key)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            backend
                .get_sender_key_devices(&key)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(seen.is_empty());
        assert_eq!(transport.sent_count(), 0);
    }

    #[tokio::test]
    async fn unconfirmed_warm_roster_is_not_retry_addressing_evidence() {
        let (client, _) = crate::test_utils::create_iq_test_client().await;
        let group: Jid = "120363000000000326@g.us".parse().unwrap();
        let old = Arc::new(GroupRoutingInfo::new(
            vec![Jid::pn("1555000597")],
            AddressingMode::Pn,
        ));
        assert!(client.lock_group_metadata(&group).await.publish(old).await);
        assert!(client.groups().retry_roster(&group).await.is_some());
        drop(recovery_state::UnconfirmedChange(Some((&client, &group))));
        assert!(client.groups().retry_roster(&group).await.is_none());
    }

    #[tokio::test]
    async fn retry_snapshot_rejects_a_saved_roster_after_a_failed_removal() {
        let store = Arc::new(CountingMapCacheStore::new());
        let (client, _socket) = iq_client_with_group_store(store).await;
        let group: Jid = "120363000000000316@g.us".parse().unwrap();
        let info = Arc::new(GroupRoutingInfo::new(
            vec![Jid::pn("1555000597")],
            AddressingMode::Pn,
        ));
        assert!(
            client
                .lock_group_metadata(&group)
                .await
                .publish(info.clone())
                .await
        );
        // Stale cache bytes expire behind a Persisted rejection, leaving
        // only the saved roster for the linked-device fallback.
        recovery_state::reject_cache(&client, &group, BlobId::of(&info));
        client
            .lock_group_metadata(&group)
            .await
            .evict_cache()
            .await
            .unwrap();
        let groups = client.groups();
        assert_eq!(
            groups
                .retry_routing_for_own_device(&group)
                .await
                .unwrap()
                .unwrap()
                .participants,
            info.participants
        );
        drop(recovery_state::UnconfirmedChange(Some((&client, &group))));
        assert!(matches!(
            groups.retry_routing_for_own_device(&group).await,
            Err(RetryPrepareError::GroupRoutingUnavailable)
        ));
    }

    #[tokio::test]
    async fn ambiguous_retry_reply_quarantines_its_aliases() {
        use wacore_binary::builder::NodeBuilder;
        let store = Arc::new(CountingMapCacheStore::new());
        let (client, socket) = iq_client_with_group_store(store).await;
        let group: Jid = "120363000000000317@g.us".parse().unwrap();
        let phone = Jid::pn("1555000597");
        let groups = client.groups();
        let (result, ()) = tokio::join!(groups.refresh_retry_routing(&group, None), async {
            let id = pending_group_query(&socket, 0).await;
            let reply = NodeBuilder::new("iq")
                .attr("type", "result")
                .attr("id", &id)
                .attr("from", &group)
                .children([NodeBuilder::new("group")
                    .attr("id", group.to_string())
                    .attr("subject", "Test Group")
                    .attr("addressing_mode", "lid")
                    .children(
                        ["100000000000101", "100000000000102"]
                            .into_iter()
                            .map(|lid| {
                                NodeBuilder::new("participant")
                                    .attr("jid", Jid::lid(lid))
                                    .attr("phone_number", &phone)
                                    .build()
                            }),
                    )
                    .build()])
                .build();
            crate::test_utils::answer_iq(&client, &id, &reply).await;
        });
        assert!(result.is_err());
        assert!(recovery_state::aliases_pending(&client, &group, None));
    }

    #[tokio::test]
    async fn warm_routing_reply_cannot_undo_a_peer_removal() {
        for full in [true, false] {
            let backend = crate::test_utils::create_test_backend().await;
            let (client, socket) =
                crate::test_utils::create_iq_test_client_with_backend(backend.clone()).await;
            let (peer, transport) =
                crate::test_utils::create_iq_test_client_with_backend(backend).await;
            let group: Jid = "120363000000000282@g.us".parse().unwrap();
            let owner = Jid::pn("1555000597");
            let removed = Jid::pn("1555000598");
            let old = vec![owner.clone(), removed.clone()];
            let info = Arc::new(GroupRoutingInfo::new(old.clone(), AddressingMode::Pn));
            assert!(client.lock_group_metadata(&group).await.publish(info).await);
            let groups = client.groups();
            let (result, ()) = tokio::join!(
                groups.routing_info_with_freshness(&group, crate::cache::Freshness::Refresh),
                async {
                    let id = pending_group_query(&socket, 0).await;
                    remove_participants_roundtrip(
                        &peer,
                        &transport,
                        &group,
                        std::slice::from_ref(&removed),
                        &[(removed.clone(), None, None)],
                        0,
                    )
                    .await;
                    let reply = if full {
                        routing_full_result(&id, &group, &old)
                    } else {
                        iq_result(&id, &group)
                    };
                    crate::test_utils::answer_iq(&client, &id, &reply).await;
                }
            );
            assert_eq!(
                bulk_persisted_participants(&peer, &group).await,
                Some(vec![owner])
            );
            assert!(result.is_err());
            assert!(groups.routing_snapshot(&group).await.is_none());
            assert_eq!(socket.sent_count(), 1);
        }
    }

    #[tokio::test]
    async fn warm_retry_refresh_cannot_overwrite_a_peer_removal() {
        let backend = crate::test_utils::create_test_backend().await;
        let (client, socket) =
            crate::test_utils::create_iq_test_client_with_backend(backend.clone()).await;
        let (peer, transport) =
            crate::test_utils::create_iq_test_client_with_backend(backend).await;
        let group: Jid = "120363000000000272@g.us".parse().unwrap();
        let owner = Jid::pn("1555000597");
        let removed = Jid::pn("1555000598");
        let old = vec![owner.clone(), removed.clone()];
        let info = Arc::new(GroupRoutingInfo::new(old.clone(), AddressingMode::Pn));
        assert!(client.lock_group_metadata(&group).await.publish(info).await);
        let groups = client.groups();
        let (result, ()) = tokio::join!(groups.refresh_retry_routing(&group, None), async {
            let id = pending_group_query(&socket, 0).await;
            remove_participants_roundtrip(
                &peer,
                &transport,
                &group,
                std::slice::from_ref(&removed),
                &[(removed.clone(), None, None)],
                0,
            )
            .await;
            assert_eq!(
                bulk_persisted_participants(&peer, &group).await,
                Some(vec![owner.clone()])
            );
            crate::test_utils::answer_iq(&client, &id, &routing_full_result(&id, &group, &old))
                .await;
        });
        assert!(result.is_err(), "a peer removed a member during the IQ");
        assert_eq!(
            bulk_persisted_participants(&peer, &group).await,
            Some(vec![owner])
        );
        assert!(groups.routing_snapshot(&group).await.is_none());
        assert_eq!(socket.sent_count(), 1);
    }

    #[tokio::test]
    async fn retry_drops_a_warm_roster_rejected_during_cache_read() {
        let store = Arc::new(CountingMapCacheStore::new());
        let (client, _) = iq_client_with_group_store(store.clone()).await;
        let group: Jid = "120363000000000258@g.us".parse().unwrap();
        let info = Arc::new(GroupRoutingInfo::new(
            vec![Jid::pn("1555000598")],
            AddressingMode::Pn,
        ));
        client.get_group_cache().insert(group.clone(), info).await;
        let (entered, reading) = async_channel::bounded(1);
        let (resume, paused) = async_channel::bounded(1);
        *store.pause_read.lock().unwrap() = Some((entered, paused));
        let groups = client.groups();
        let (result, ()) = tokio::join!(groups.routing_snapshot(&group), async {
            reading.recv().await.unwrap();
            client.lock_group_metadata(&group).await.reject_marks();
            resume.send(()).await.unwrap();
        });
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn cancelled_retry_phone_lookup_cannot_restore_a_departed_member() {
        check_interrupted_retry_lookup(LookupInterruption::Cancel).await;
        check_interrupted_retry_lookup(LookupInterruption::Reconnect).await;
    }

    #[tokio::test]
    async fn unchanged_retry_lookup_preserves_membership_on_cancellation() {
        check_interrupted_retry_lookup(LookupInterruption::Unchanged).await;
    }

    #[tokio::test]
    async fn reassigned_phone_rejects_an_independent_alias_during_lookup() {
        check_interrupted_retry_lookup(LookupInterruption::Reassigned).await;
    }

    #[tokio::test]
    async fn phone_enrichment_cannot_warm_an_alias_disproved_by_the_reply() {
        check_interrupted_retry_lookup(LookupInterruption::ColdAlias).await;
    }

    #[tokio::test]
    async fn peer_removal_can_preempt_retry_phone_lookup() {
        check_interrupted_retry_lookup(LookupInterruption::Removal).await;
    }

    enum LookupInterruption {
        Cancel,
        Reconnect,
        Unchanged,
        Reassigned,
        ColdAlias,
        Removal,
    }

    async fn check_interrupted_retry_lookup(interruption: LookupInterruption) {
        use wacore_binary::builder::NodeBuilder;
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let (entered, reading) = async_channel::bounded(1);
        let (release, paused) = async_channel::bounded(1);
        probe.gate_method = "get_lid_mapping";
        let cold_alias = matches!(interruption, LookupInterruption::ColdAlias);
        probe.gate_skip = usize::from(cold_alias);
        probe.gate_once = true;
        probe.entered = Some(entered);
        probe.gate = Some(paused);
        let (client, socket) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        let group: Jid = "120363000000000286@g.us".parse().unwrap();
        if cold_alias {
            client
                .persistence_manager
                .backend()
                .put_lid_mapping(&wacore::store::traits::LidPnMappingEntry {
                    lid: "100000000000103".into(),
                    phone_number: "1555000111".into(),
                    created_at: 1,
                    updated_at: 1,
                    learning_source: "usync".into(),
                })
                .await
                .unwrap();
        }
        let member = Jid::lid("100000000000101");
        let unchanged = matches!(interruption, LookupInterruption::Unchanged);
        let reassigned = matches!(interruption, LookupInterruption::Reassigned);
        if reassigned {
            client
                .lid_pn_cache
                .add(&crate::lid_pn_cache::LidPnEntry::with_timestamp(
                    "100000000000103",
                    "1555000111",
                    1_700_000_001,
                    crate::lid_pn_cache::LearningSource::Usync,
                ))
                .await;
        }
        let old = Arc::new(GroupRoutingInfo::new(
            if reassigned || cold_alias {
                vec![
                    Jid::lid("100000000000102"),
                    Jid::lid("100000000000103"),
                    Jid::lid("100000000000104"),
                ]
            } else if unchanged {
                vec![Jid::lid("100000000000102"), Jid::lid("100000000000103")]
            } else {
                vec![member.clone()]
            },
            AddressingMode::Lid,
        ));
        assert!(
            client
                .lock_group_metadata(&group)
                .await
                .publish(old.clone())
                .await
        );
        let task = tokio::spawn({
            let client = client.clone();
            let group = group.clone();
            async move {
                client
                    .groups()
                    .refresh_retry_routing(&group, Some(&Jid::pn("1555000111")))
                    .await
            }
        });
        let id = pending_group_query(&socket, 0).await;
        let mut answer = NodeBuilder::new("iq")
            .attr("id", &id)
            .attr("type", "result")
            .attr("from", &group)
            .children([NodeBuilder::new("group")
                .attr("id", group.to_string())
                .attr("subject", "Synthetic group")
                .attr("addressing_mode", "lid")
                .children([
                    NodeBuilder::new("participant")
                        .attr("jid", "100000000000102@lid")
                        .attr("phone_number", "1555000111@s.whatsapp.net")
                        .build(),
                    NodeBuilder::new("participant")
                        .attr("jid", "100000000000103@lid")
                        .build(),
                ])
                .build()])
            .build();
        if reassigned || cold_alias {
            let Some(wacore_binary::NodeContent::Nodes(nodes)) = &mut answer.content else {
                unreachable!()
            };
            let Some(wacore_binary::NodeContent::Nodes(children)) = &mut nodes[0].content else {
                unreachable!()
            };
            children.push(
                NodeBuilder::new("participant")
                    .attr("jid", "100000000000104@lid")
                    .build(),
            );
        }
        crate::test_utils::answer_iq(&client, &id, &answer).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), reading.recv())
            .await
            .unwrap()
            .unwrap();
        if cold_alias {
            assert!(
                client
                    .lid_pn_cache
                    .get_entry_by_phone("1555000111")
                    .await
                    .is_none()
            );
        }
        if reassigned {
            assert!(client.groups().retry_roster(&group).await.is_none());
        }
        if matches!(interruption, LookupInterruption::Removal) {
            let mutation = client.lock_group_membership_change(&group, None, true);
            tokio::pin!(mutation);
            let guard = futures::poll!(&mut mutation);
            assert!(
                guard.is_ready(),
                "optional lookup blocked membership change"
            );
            drop(guard);
            release.send(()).await.unwrap();
            assert!(task.await.unwrap().is_err());
        } else if matches!(interruption, LookupInterruption::Reconnect) {
            client.advance_generation_for_test(1, std::sync::atomic::Ordering::AcqRel);
            release.send(()).await.unwrap();
            assert!(task.await.unwrap().is_err());
            assert!(
                client
                    .lid_pn_cache
                    .get_entry_by_phone("1555000111")
                    .await
                    .is_none()
            );
        } else {
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
        }
        assert!(client.try_group_distribution_lock(&group).await.is_some());
        if unchanged || cold_alias {
            let retained = client.groups().retry_roster(&group).await.unwrap();
            assert!(retained.same_roster(&old));
            assert!(
                client
                    .groups()
                    .retry_membership_agrees(&group, &retained, &old.participants[0])
                    .await
            );
            assert_eq!(socket.sent_count(), 1);
            return;
        }
        assert!(client.groups().retry_roster(&group).await.is_none());
        assert!(
            !client
                .groups()
                .retry_membership_agrees(&group, &old, &member)
                .await
        );
        assert_eq!(socket.sent_count(), 1);
    }

    #[tokio::test]
    async fn cancelling_retry_refresh_during_lookup_releases_the_group_lane() {
        use wacore_binary::builder::NodeBuilder;
        for method in ["get_lid_mapping", "get_group_metadata"] {
            let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
            let (entered, reading) = async_channel::bounded(1);
            let (_release, paused) = async_channel::bounded(1);
            probe.gate_method = method;
            probe.gate_once = true;
            probe.entered = Some(entered);
            probe.gate = Some(paused);
            let (client, transport) =
                crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
            crate::test_utils::wait_for_lid_pn_startup(&client).await;
            let group: Jid = "120363000000000259@g.us".parse().unwrap();
            let query = {
                let client = client.clone();
                let group = group.clone();
                tokio::spawn(
                    async move { client.groups().refresh_retry_routing(&group, None).await },
                )
            };
            let id = pending_group_query(&transport, 0).await;
            let answer = NodeBuilder::new("iq")
                .attr("type", "result")
                .attr("id", &id)
                .attr("from", &group)
                .children([NodeBuilder::new("group")
                    .attr("id", group.to_string())
                    .attr("subject", "Synthetic group")
                    .attr("addressing_mode", "lid")
                    .children([NodeBuilder::new("participant")
                        .attr("jid", "1555000501@lid")
                        .build()])
                    .build()])
                .build();
            crate::test_utils::answer_iq(&client, &id, &answer).await;
            tokio::time::timeout(std::time::Duration::from_secs(5), reading.recv())
                .await
                .unwrap()
                .unwrap();
            query.abort();
            assert!(query.await.unwrap_err().is_cancelled());
            let lane = client.lock_group_metadata(&group);
            tokio::pin!(lane);
            assert!(
                futures::poll!(&mut lane).is_ready(),
                "{method} retained the lane after cancellation"
            );
            assert_eq!(bulk_cached_participants(&client, &group).await, None);
            assert_eq!(transport.sent_count(), 1);
        }
    }

    #[tokio::test]
    async fn cancelling_retry_refresh_during_publish_keeps_the_lane_until_both_writes_finish() {
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        probe.gate_method = "put_group_metadata";
        probe.gate_once = true;
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let group: Jid = "120363000000000255@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000597")];
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![Jid::pn("1555000598")],
                    AddressingMode::Pn,
                )),
            )
            .await;
        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().refresh_retry_routing(&group, None).await })
        };
        let id = pending_group_query(&transport, 0).await;
        crate::test_utils::answer_iq(&client, &id, &routing_full_result(&id, &group, &members))
            .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
            .await
            .unwrap()
            .unwrap();
        query.abort();
        assert!(query.await.unwrap_err().is_cancelled());
        let lane = client.lock_group_metadata(&group);
        tokio::pin!(lane);
        assert!(futures::poll!(&mut lane).is_pending());
        release_tx.send(()).await.unwrap();
        let _guard = tokio::time::timeout(std::time::Duration::from_secs(5), lane)
            .await
            .unwrap();
        assert_eq!(
            bulk_persisted_participants(&client, &group).await,
            Some(members.clone())
        );
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(members)
        );
        assert_eq!(transport.sent_count(), 1);
    }

    #[tokio::test]
    async fn cancelling_cold_retry_query_releases_lane_and_waiter_without_publishing() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group: Jid = "120363000000000255@g.us".parse().unwrap();
        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().refresh_retry_routing(&group, None).await })
        };
        let id = pending_group_query(&transport, 0).await;
        query.abort();
        assert!(query.await.unwrap_err().is_cancelled());
        assert!(!client.response_waiters_guard().contains_key(&id));
        let _guard = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.lock_group_metadata(&group),
        )
        .await
        .unwrap();
        assert_eq!(bulk_persisted_participants(&client, &group).await, None);
        assert_eq!(bulk_cached_participants(&client, &group).await, None);
        assert_eq!(transport.sent_count(), 1);
    }

    #[tokio::test]
    async fn history_retirement_rejects_conflicting_or_unreadable_routing() {
        let (client, _) = crate::test_utils::create_iq_test_client().await;
        let group: Jid = "120363000000000257@g.us".parse().unwrap();
        let mut expected = GroupMetadata::new(group.clone());
        expected
            .participants
            .push(GroupParticipant::new(Jid::pn("1555000597")));
        let mut changed = GroupRoutingInfo::new(vec![Jid::pn("1555000597")], AddressingMode::Pn);
        changed.participants.push(Jid::pn("1555000598"));
        changed.refresh_publication_token();
        let groups = client.groups();
        client
            .get_group_cache()
            .insert(group.clone(), Arc::new(changed.clone()))
            .await;
        assert!(
            groups
                .lock_history_retirement(&group, &expected)
                .await
                .unwrap()
                .is_none()
        );
        client
            .get_group_cache()
            .try_invalidate(&group)
            .await
            .unwrap();
        for blob in [serde_json::to_vec(&changed).unwrap(), b"invalid".to_vec()] {
            client
                .persistence_manager
                .backend()
                .put_group_metadata(&group.to_string(), &blob)
                .await
                .unwrap();
            assert!(
                groups
                    .lock_history_retirement(&group, &expected)
                    .await
                    .ok()
                    .flatten()
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn retry_refresh_accepts_a_verified_cache_only_backend() {
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        probe.noop_group_metadata_put = true;
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let group: Jid = "120363000000000257@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000597")];
        let groups = client.groups();
        let (result, ()) = tokio::join!(groups.refresh_retry_routing(&group, None), async {
            let id = pending_group_query(&transport, 0).await;
            crate::test_utils::answer_iq(&client, &id, &routing_full_result(&id, &group, &members))
                .await;
        });
        assert_eq!(result.unwrap().participants, members);
        assert!(groups.routing_snapshot(&group).await.is_some());
        assert!(!recovery_state::blob_contains(&client, &group));
    }

    #[tokio::test]
    async fn private_cache_promotion_preserves_peer_bulk_reply_on_shared_backend() {
        check_promotion_during_bulk(false).await;
    }

    #[tokio::test]
    async fn shared_cache_promotion_invalidates_peer_bulk_reply() {
        check_promotion_during_bulk(true).await;
    }

    async fn check_promotion_during_bulk(share_cache: bool) {
        let ((client, transport), (peer, socket)) = if share_cache {
            let store = Arc::new(CountingMapCacheStore::new());
            (
                iq_client_with_group_store(store.clone()).await,
                iq_client_with_group_store(store).await,
            )
        } else {
            let backend = crate::test_utils::create_test_backend().await;
            (
                crate::test_utils::create_iq_test_client_with_backend(backend.clone()).await,
                crate::test_utils::create_iq_test_client_with_backend(backend).await,
            )
        };
        peer.enter_live_mode_for_tests();
        let backend = client.persistence_manager.backend();
        let group: Jid = "120363000000000265@g.us".parse().unwrap();
        let old = GroupRoutingInfo::new(vec![Jid::pn("1555000597")], AddressingMode::Pn);
        backend
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&old).unwrap())
            .await
            .unwrap();
        let refresh = spawn_bulk_refresh(&peer);
        let (bulk, _) = bulk_sent_frame(&socket, 0).await;
        let groups = client.groups();
        let (promoted, ()) = tokio::join!(groups.routing_info(&group), async {
            let id = pending_group_query(&transport, 0).await;
            crate::test_utils::answer_iq(&client, &id, &iq_result(&id, &group)).await;
        });
        assert_eq!(promoted.unwrap().participants, old.participants);
        let new = vec![Jid::pn("1555000598")];
        crate::test_utils::answer_iq(
            &peer,
            &bulk,
            &bulk_groups_result(&bulk, vec![bulk_full_group_node(&group, &new)]),
        )
        .await;
        let result = refresh.await.unwrap();
        if share_cache {
            assert!(matches!(result, Err(GroupRefreshError::Incomplete(_))));
            assert_eq!(
                bulk_cached_participants(&peer, &group).await,
                Some(old.participants)
            );
            assert_eq!(bulk_persisted_participants(&peer, &group).await, None);
        } else {
            result.unwrap();
            assert_eq!(
                bulk_cached_participants(&peer, &group).await,
                Some(new.clone())
            );
            assert_eq!(bulk_persisted_participants(&peer, &group).await, Some(new));
        }
        peer.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn shared_cache_rejection_blocks_stale_addressing_from_a_peer() {
        use std::sync::atomic::AtomicBool;
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        probe.fail_before_method = Some(("put_group_metadata", Arc::new(AtomicBool::new(true))));
        let store = Arc::new(CountingMapCacheStore::new());
        let mut config = crate::cache_config::CacheConfig::default();
        config.cache_stores.group_cache = Some(store.clone());
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        let (peer, socket) = iq_client_with_group_store(store).await;
        let group: Jid = "120363000000000266@g.us".parse().unwrap();
        let old = GroupRoutingInfo::new(vec![Jid::pn("1555000597")], AddressingMode::Pn);
        peer.persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&old).unwrap())
            .await
            .unwrap();
        let groups = client.groups();
        let (result, ()) = tokio::join!(groups.refresh_retry_routing(&group, None), async {
            let id = pending_group_query(&transport, 0).await;
            let mut reply = routing_full_result(&id, &group, &[Jid::lid("100000000000102")]);
            let Some(wacore_binary::NodeContent::Nodes(children)) = &mut reply.content else {
                unreachable!()
            };
            children[0].attrs.insert("addressing_mode", "lid");
            crate::test_utils::answer_iq(&client, &id, &reply).await;
        });
        assert!(result.is_err());
        assert!(recovery_state::warm_rejected_contains(&peer, &group));
        assert!(!recovery_state::blob_contains(&peer, &group));
        assert!(matches!(
            peer.groups().retry_routing_for_own_device(&group).await,
            Err(RetryPrepareError::GroupRoutingUnavailable)
        ));

        let peer_groups = peer.groups();
        let (recovered, ()) = tokio::join!(peer_groups.routing_info(&group), async {
            let id = pending_group_query(&socket, 0).await;
            let sent = crate::test_utils::decode_sent_iq(&socket, 0).await;
            assert!(
                sent.get()
                    .get_optional_child("query")
                    .unwrap()
                    .attrs()
                    .optional_string("phash")
                    .is_none()
            );
            crate::test_utils::answer_iq(
                &peer,
                &id,
                &routing_full_result(&id, &group, &[Jid::pn("1555000598")]),
            )
            .await;
        });
        assert_eq!(recovered.unwrap().participants, vec![Jid::pn("1555000598")]);
        assert!(!recovery_state::warm_rejected_contains(&peer, &group));
    }

    #[tokio::test]
    async fn failed_retry_refresh_invalidates_an_older_bulk_reply() {
        assert_failed_retry_supersedes_bulk(false, false).await;
    }

    #[tokio::test]
    async fn failed_retry_refresh_invalidates_another_clients_older_bulk_reply() {
        assert_failed_retry_supersedes_bulk(true, false).await;
        assert_failed_retry_supersedes_bulk(false, true).await;
    }

    async fn assert_failed_retry_supersedes_bulk(share_backend: bool, share_cache: bool) {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let fail = Arc::new(AtomicBool::new(true));
        probe.fail_before_method = Some(("put_group_metadata", fail.clone()));
        let store = Arc::new(CountingMapCacheStore::new());
        let mut config = crate::cache_config::CacheConfig::default();
        config.cache_stores.group_cache = Some(store.clone());
        let backend = Arc::new(probe);
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            backend.clone(),
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        let (bulk, socket) = if share_backend {
            crate::test_utils::create_iq_test_client_with_backend(backend).await
        } else if share_cache {
            iq_client_with_group_store(store).await
        } else {
            (client.clone(), transport.clone())
        };
        let group: Jid = "120363000000000261@g.us".parse().unwrap();
        let refresh = spawn_bulk_refresh(&bulk);
        let (old, _) = bulk_sent_frame(&socket, 0).await;
        let index = transport.sent_count();
        let groups = client.groups();
        let (result, ()) = tokio::join!(groups.refresh_retry_routing(&group, None), async {
            let id = pending_group_query(&transport, index).await;
            crate::test_utils::answer_iq(
                &client,
                &id,
                &routing_full_result(&id, &group, &[Jid::pn("1555000597")]),
            )
            .await;
        });
        assert!(result.is_err());
        fail.store(false, Ordering::SeqCst);
        crate::test_utils::answer_iq(
            &bulk,
            &old,
            &bulk_groups_result(
                &old,
                vec![bulk_full_group_node(&group, &[Jid::pn("1555000598")])],
            ),
        )
        .await;
        assert!(matches!(
            refresh.await.unwrap(),
            Err(GroupRefreshError::Incomplete(_))
        ));
        assert!(groups.routing_snapshot(&group).await.is_none());
        assert!(recovery_state::blob_contains(&client, &group));
        bulk.signal_shutdown_sync();
    }

    async fn failed_group_cache_client(
        store: &Arc<crate::test_utils::FailingCacheStore>,
    ) -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        let mut config = crate::cache_config::CacheConfig::default();
        config.cache_stores.group_cache = Some(store.clone());
        store
            .fail_set
            .store(true, std::sync::atomic::Ordering::SeqCst);
        crate::test_utils::create_iq_test_client_with_runtime_and_config(
            crate::test_utils::create_test_backend().await,
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await
    }

    #[tokio::test]
    async fn ambiguous_retry_does_not_restore_an_omitted_alias() {
        check_ambiguous_phone_recovery(PhoneReply::Retry).await;
    }

    #[tokio::test]
    async fn superseded_routing_conflict_cannot_block_a_newer_verified_alias() {
        use crate::test_utils::answer_iq;
        use wacore_binary::builder::NodeBuilder;
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group: Jid = "120363000000000323@g.us".parse().unwrap();
        let lid = Jid::lid("100000000000101");
        let phone = Jid::pn("1555000597");
        let info = Arc::new(GroupRoutingInfo::new(
            vec![lid.clone()],
            AddressingMode::Lid,
        ));
        assert!(client.lock_group_metadata(&group).await.publish(info).await);
        let groups = client.groups();
        let reply = |id: &str, participants: Vec<wacore_binary::Node>| {
            NodeBuilder::new("iq")
                .attr("type", "result")
                .attr("id", id)
                .attr("from", &group)
                .children([NodeBuilder::new("group")
                    .attr("id", group.to_string())
                    .attr("subject", "Test group")
                    .attr("addressing_mode", "lid")
                    .children(participants)
                    .build()])
                .build()
        };
        let row = |number: &Jid| {
            NodeBuilder::new("participant")
                .attr("jid", &lid)
                .attr("phone_number", number)
                .build()
        };
        let (stale, fresh) = tokio::join!(
            groups.routing_info_with_freshness(&group, crate::cache::Freshness::Refresh),
            async {
                let first = pending_group_query(&transport, 0).await;
                let (fresh, ()) = tokio::join!(groups.refresh_retry_routing(&group, None), async {
                    let second = pending_group_query(&transport, 1).await;
                    answer_iq(&client, &second, &reply(&second, vec![row(&phone)])).await;
                });
                let verified = fresh.unwrap();
                answer_iq(
                    &client,
                    &first,
                    &reply(&first, vec![row(&phone), row(&Jid::pn("1555000598"))]),
                )
                .await;
                verified
            }
        );
        assert!(stale.is_err());
        let current = groups.routing_snapshot(&group).await.unwrap();
        assert!(same_routing_snapshot(Some(&fresh.info), Some(&current)));
        let alias = crate::retry::RetryAlias {
            lid: lid.user.clone(),
            pn: phone.user.clone(),
        };
        assert!(
            groups
                .retry_recipient_agrees(&group, &current, &lid, Some(&alias))
                .await
        );
        assert_eq!(transport.sent_count(), 2);
    }

    #[tokio::test]
    async fn ambiguous_routing_does_not_restore_an_omitted_alias() {
        check_ambiguous_phone_recovery(PhoneReply::Routing).await;
    }

    #[tokio::test]
    async fn ambiguous_bulk_does_not_restore_an_omitted_alias() {
        check_ambiguous_phone_recovery(PhoneReply::Bulk).await;
    }

    #[tokio::test]
    async fn ambiguous_bulk_lid_does_not_restore_an_omitted_alias() {
        check_ambiguous_phone_recovery(PhoneReply::BulkDuplicateLid).await;
    }

    enum PhoneReply {
        Retry,
        Routing,
        Bulk,
        BulkDuplicateLid,
    }

    async fn check_ambiguous_phone_recovery(path: PhoneReply) {
        use crate::test_utils::answer_iq;
        use wacore_binary::builder::NodeBuilder;
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000322@g.us".parse().unwrap();
        let lid = Jid::lid("100000000000101");
        let other = Jid::lid("100000000000102");
        let stable = Jid::lid("100000000000103");
        let phone = Jid::pn("1555000597");
        let changed = Jid::pn("1555000598");
        let unrelated = Jid::pn("1555000599");
        for (id, number) in [(&lid, &phone), (&stable, &unrelated)] {
            client
                .add_lid_pn_mapping(
                    &id.user,
                    &number.user,
                    crate::lid_pn_cache::LearningSource::Usync,
                )
                .await
                .unwrap();
        }
        let row = |id: &Jid, number: &Jid| {
            NodeBuilder::new("participant")
                .attr("jid", id)
                .attr("phone_number", number)
                .build()
        };
        let conflicting = if matches!(path, PhoneReply::Retry | PhoneReply::BulkDuplicateLid) {
            row(&lid, &changed)
        } else {
            row(&other, &phone)
        };
        let node = NodeBuilder::new("group")
            .attr("id", group.to_string())
            .attr("subject", "Test group")
            .attr("addressing_mode", "lid")
            .children([row(&lid, &phone), row(&stable, &unrelated), conflicting])
            .build();
        let groups = client.groups();
        if matches!(path, PhoneReply::Bulk | PhoneReply::BulkDuplicateLid) {
            let task = spawn_bulk_refresh(&client);
            let (id, _) = bulk_sent_frame(&transport, 0).await;
            answer_iq(&client, &id, &bulk_groups_result(&id, vec![node])).await;
            assert!(matches!(
                task.await.unwrap(),
                Err(GroupRefreshError::Incomplete(_))
            ));
        } else {
            let (failed, ()) = tokio::join!(
                async {
                    if matches!(path, PhoneReply::Retry) {
                        groups.refresh_retry_routing(&group, None).await.is_err()
                    } else {
                        groups.routing_info(&group).await.is_err()
                    }
                },
                async {
                    let id = pending_group_query(&transport, 0).await;
                    let reply = NodeBuilder::new("iq")
                        .attr("type", "result")
                        .attr("id", id.as_str())
                        .attr("from", &group)
                        .children([node])
                        .build();
                    answer_iq(&client, &id, &reply).await;
                }
            );
            assert!(failed);
        }
        let alias = crate::retry::RetryAlias {
            lid: lid.user.clone(),
            pn: phone.user.clone(),
        };
        for (index, confirmed) in [(1, false), (2, true)] {
            let (result, ()) = tokio::join!(groups.refresh_retry_routing(&group, None), async {
                let id = pending_group_query(&transport, index).await;
                let participant = if confirmed {
                    row(&lid, &phone)
                } else {
                    NodeBuilder::new("participant").attr("jid", &lid).build()
                };
                let reply = NodeBuilder::new("iq")
                    .attr("type", "result")
                    .attr("id", id.as_str())
                    .attr("from", &group)
                    .children([NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("subject", "Test group")
                        .attr("addressing_mode", "lid")
                        .children([
                            participant,
                            NodeBuilder::new("participant").attr("jid", &stable).build(),
                        ])
                        .build()])
                    .build();
                answer_iq(&client, &id, &reply).await;
            });
            let roster = result.unwrap();
            assert_eq!(
                roster.phone_jid_for_lid_user(&lid.user),
                confirmed.then_some(&phone)
            );
            assert_eq!(
                roster.phone_jid_for_lid_user(&stable.user),
                Some(&unrelated)
            );
            assert_eq!(
                groups
                    .retry_recipient_agrees(&group, &roster, &lid, Some(&alias))
                    .await,
                confirmed
            );
        }
        assert_eq!(transport.sent_count(), 3);
    }

    #[tokio::test]
    async fn failed_routing_republish_keeps_only_confirmed_linked_device_addressing() {
        check_saved_addressing(false).await;
    }

    #[tokio::test]
    async fn saved_addressing_confirmation_cannot_outlive_peer_invalidation() {
        check_saved_addressing(true).await;
    }

    async fn check_saved_addressing(with_peer: bool) {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let fail = Arc::new(AtomicBool::new(false));
        probe.fail_before_method = Some(("put_group_metadata", fail.clone()));
        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let mut config = crate::cache_config::CacheConfig::default();
        config.cache_stores.group_cache = Some(store.clone());
        let backend = Arc::new(probe);
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            backend.clone(),
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        let peer = if with_peer {
            let peer = crate::test_utils::create_test_client_with_backend(backend).await;
            peer.get_group_cache();
            Some(peer)
        } else {
            None
        };
        let group: Jid = "120363000000000271@g.us".parse().unwrap();
        let member = Jid::lid("100000000000101");
        let original = Arc::new(GroupRoutingInfo::new(
            vec![member.clone()],
            AddressingMode::Lid,
        ));
        store.fail_set.store(true, Ordering::SeqCst);
        assert!(
            client
                .lock_group_metadata(&group)
                .await
                .publish(original.clone())
                .await
        );
        let groups = client.groups();
        for (index, mode) in [AddressingMode::Lid, AddressingMode::Pn]
            .into_iter()
            .enumerate()
        {
            fail.store(true, Ordering::SeqCst);
            let (result, ()) = tokio::join!(groups.routing_info(&group), async {
                let id = pending_group_query(&transport, index).await;
                let sent = crate::test_utils::decode_sent_iq(&transport, index).await;
                assert!(
                    sent.get()
                        .get_optional_child("query")
                        .unwrap()
                        .attrs()
                        .optional_string("phash")
                        .is_none()
                );
                let reply = if mode == AddressingMode::Lid {
                    let mut reply = routing_full_result(&id, &group, std::slice::from_ref(&member));
                    let Some(wacore_binary::NodeContent::Nodes(children)) = &mut reply.content
                    else {
                        unreachable!()
                    };
                    children[0].attrs.insert("addressing_mode", "lid");
                    reply
                } else {
                    routing_full_result(&id, &group, &[Jid::pn("1555000598")])
                };
                crate::test_utils::answer_iq(&client, &id, &reply).await;
            });
            assert_eq!(result.unwrap().addressing_mode, mode);
            fail.store(false, Ordering::SeqCst);
            assert!(groups.routing_snapshot(&group).await.is_none());
            let retry = groups.retry_routing_for_own_device(&group).await;
            if mode != AddressingMode::Lid {
                assert!(matches!(
                    retry,
                    Err(RetryPrepareError::GroupRoutingUnavailable)
                ));
                continue;
            }
            let recovered = retry.unwrap().unwrap();
            assert_eq!(
                recovered.publication_identity(),
                original.publication_identity()
            );
            assert_eq!(recovered.addressing_mode, AddressingMode::Lid);
            if let Some(peer) = &peer {
                assert!(peer.lock_group_metadata(&group).await.invalidate().await);
                assert!(matches!(
                    peer.groups().retry_routing_for_own_device(&group).await,
                    Err(RetryPrepareError::GroupRoutingUnavailable)
                ));
                assert!(
                    client
                        .lock_group_metadata(&group)
                        .await
                        .publish(original.clone())
                        .await
                );
            }
        }
        assert_eq!(transport.sent_count(), 2);
    }

    #[tokio::test]
    async fn own_retry_follows_only_the_confirmed_disk_patch() {
        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let (client, _) = failed_group_cache_client(&store).await;
        let (peer, _) = failed_group_cache_client(&store).await;
        let group: Jid = "120363000000000267@g.us".parse().unwrap();
        let old = GroupRoutingInfo::new(vec![Jid::pn("1555000597")], AddressingMode::Pn);
        peer.persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&old).unwrap())
            .await
            .unwrap();
        let first = Jid::lid("100000000000101");
        let added = Jid::lid("100000000000102");
        let info = Arc::new(GroupRoutingInfo::new(
            vec![first.clone()],
            AddressingMode::Lid,
        ));
        assert!(client.lock_group_metadata(&group).await.publish(info).await);
        for writer in [&peer, &client] {
            let guard = writer.lock_group_metadata(&group).await;
            let mut loaded = guard.current_or_persisted().await.unwrap().unwrap();
            loaded.info_mut().participants.push(added.clone());
            guard.publish_patch_scoped(loaded, None).await.unwrap();
            drop(guard);
            assert!(
                peer.groups()
                    .retry_routing_for_own_device(&group)
                    .await
                    .is_err()
            );
        }
        let saved = client
            .groups()
            .retry_routing_for_own_device(&group)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.addressing_mode, AddressingMode::Lid);
        assert_eq!(saved.participants, vec![first, added]);
        assert!(client.groups().routing_snapshot(&group).await.is_none());
    }

    #[tokio::test]
    async fn own_retry_binds_a_confirmed_legacy_roster_to_its_store_and_contents() {
        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let (client, transport) = failed_group_cache_client(&store).await;
        let (peer, _) = failed_group_cache_client(&store).await;
        let group: Jid = "120363000000000268@g.us".parse().unwrap();
        let mut legacy = serde_json::to_value(GroupRoutingInfo::new(
            vec![Jid::lid("100000000000101")],
            AddressingMode::Lid,
        ))
        .unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("publication_namespace");
        legacy.as_object_mut().unwrap().remove("publication_token");
        let bytes = serde_json::to_vec(&legacy).unwrap();
        for owner in [&client, &peer] {
            owner
                .persistence_manager
                .backend()
                .put_group_metadata(&group.to_string(), &bytes)
                .await
                .unwrap();
        }
        let groups = client.groups();
        let (result, ()) = tokio::join!(groups.routing_info(&group), async {
            let id = pending_group_query(&transport, 0).await;
            let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
            assert!(
                sent.get()
                    .get_optional_child("query")
                    .unwrap()
                    .attrs()
                    .optional_string("phash")
                    .is_some()
            );
            crate::test_utils::answer_iq(&client, &id, &iq_result(&id, &group)).await;
        });
        assert_eq!(result.unwrap().addressing_mode, AddressingMode::Lid);
        assert!(groups.routing_snapshot(&group).await.is_none());
        assert!(
            peer.groups()
                .retry_routing_for_own_device(&group)
                .await
                .is_err()
        );
        let saved = groups
            .retry_routing_for_own_device(&group)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.addressing_mode, AddressingMode::Lid);
        legacy["addressing_mode"] = serde_json::to_value(AddressingMode::Pn).unwrap();
        client
            .persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&legacy).unwrap())
            .await
            .unwrap();
        assert!(groups.retry_routing_for_own_device(&group).await.is_err());
        assert_eq!(transport.sent_count(), 1);
    }

    async fn bulk_with_failed_eviction(
        store: &Arc<crate::test_utils::FailingCacheStore>,
        group: &Jid,
        members: &[Jid],
    ) -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        let (client, transport) = failed_group_cache_client(store).await;
        client.enter_live_mode_for_tests();
        let stale = GroupRoutingInfo::new(vec![Jid::pn("1555000597")], AddressingMode::Pn);
        let key = ("group".to_owned(), group.to_string());
        store
            .map
            .lock()
            .unwrap()
            .insert(key, serde_json::to_vec(&stale).unwrap());
        store
            .fail_delete
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let refresh = spawn_bulk_refresh(&client);
        let (id, _) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(&id, vec![bulk_full_group_node(group, members)]),
        )
        .await;
        assert!(matches!(
            refresh.await.unwrap(),
            Err(GroupRefreshError::Incomplete(_))
        ));
        assert_eq!(
            bulk_persisted_participants(&client, group).await,
            Some(members.to_vec())
        );
        (client, transport)
    }

    #[tokio::test]
    async fn failed_eviction_requires_full_announcement_metadata_with_unchanged_members() {
        use wacore_binary::builder::NodeBuilder;
        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let group: Jid = "120363000000000270@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000598")];
        let (client, transport) = bulk_with_failed_eviction(&store, &group, &members).await;
        let (announcement, conditional) =
            tokio::join!(client.is_community_announce_group(&group), async {
                let id = pending_group_query(&transport, 1).await;
                let sent = crate::test_utils::decode_sent_iq(&transport, 1).await;
                let conditional = sent
                    .get()
                    .get_optional_child("query")
                    .unwrap()
                    .attrs()
                    .optional_string("phash")
                    .is_some();
                let response = if conditional {
                    iq_result(&id, &group)
                } else {
                    NodeBuilder::new("iq")
                        .attr("id", &id)
                        .attr("type", "result")
                        .attr("from", &group)
                        .children([NodeBuilder::new("group")
                            .attr("id", group.to_string())
                            .children([
                                NodeBuilder::new("participant")
                                    .attr("jid", &members[0])
                                    .build(),
                                NodeBuilder::new("default_sub_group").build(),
                            ])
                            .build()])
                        .build()
                };
                crate::test_utils::answer_iq(&client, &id, &response).await;
                conditional
            });
        assert!(
            announcement.unwrap(),
            "a participant hash cannot confirm the announcement flag"
        );
        assert!(!conditional);
        assert_eq!(transport.sent_count(), 2);

        // The full reply also failed to enter the cache. A subsequent
        // NotModified cannot stand in for the required metadata.
        let (result, ()) = tokio::join!(client.is_community_announce_group(&group), async {
            let id = pending_group_query(&transport, 2).await;
            crate::test_utils::answer_iq(&client, &id, &iq_result(&id, &group)).await;
        });
        assert!(result.is_err());
        assert_eq!(transport.sent_count(), 3);
    }

    #[tokio::test]
    async fn own_retry_recovers_verified_disk_only_after_stale_cache_expiry() {
        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let group: Jid = "120363000000000269@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000598")];
        let (client, _) = bulk_with_failed_eviction(&store, &group, &members).await;
        let key = ("group".to_owned(), group.to_string());
        assert!(
            client
                .groups()
                .retry_routing_for_own_device(&group)
                .await
                .is_err()
        );
        assert!(store.map.lock().unwrap().remove(&key).is_some());
        let saved = client
            .groups()
            .retry_routing_for_own_device(&group)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.participants, members);
        assert!(client.groups().routing_snapshot(&group).await.is_none());

        let mut replaced = (*saved).clone();
        replaced.addressing_mode = AddressingMode::Lid;
        assert_eq!(
            replaced.publication_identity(),
            saved.publication_identity()
        );
        client
            .persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&replaced).unwrap())
            .await
            .unwrap();
        assert!(
            client
                .groups()
                .retry_routing_for_own_device(&group)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn own_retry_uses_valid_disk_mode_when_failed_cache_insert_left_no_entry() {
        let store = Arc::new(crate::test_utils::FailingCacheStore::default());
        let mut config = crate::cache_config::CacheConfig::default();
        config.cache_stores.group_cache = Some(store.clone());
        let (client, _) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            crate::test_utils::create_test_backend().await,
            Arc::new(crate::runtime_impl::TokioRuntime),
            config.clone(),
        )
        .await;
        let group: Jid = "120363000000000262@g.us".parse().unwrap();
        store
            .fail_set
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let info = Arc::new(GroupRoutingInfo::new(
            vec![Jid::lid("1555000597")],
            AddressingMode::Lid,
        ));
        assert!(client.lock_group_metadata(&group).await.publish(info).await);
        assert!(client.groups().routing_snapshot(&group).await.is_none());
        let saved = client
            .groups()
            .retry_routing_for_own_device(&group)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.addressing_mode, AddressingMode::Lid);
        assert!(client.groups().routing_snapshot(&group).await.is_none());

        let (peer, _) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            crate::test_utils::create_test_backend().await,
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        let other = GroupRoutingInfo::new(vec![Jid::pn("1555000597")], AddressingMode::Pn);
        peer.persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&other).unwrap())
            .await
            .unwrap();
        assert!(matches!(
            peer.groups().retry_routing_for_own_device(&group).await,
            Err(RetryPrepareError::GroupRoutingUnavailable)
        ));
    }

    #[tokio::test]
    async fn retry_publication_serializes_shared_backend() {
        assert_shared_retry_publication(true).await;
    }

    #[tokio::test]
    async fn retry_publication_serializes_shared_custom_cache() {
        assert_shared_retry_publication(false).await;
    }

    async fn assert_shared_retry_publication(share_backend: bool) {
        let backend = crate::test_utils::create_test_backend().await;
        let store = Arc::new(CountingMapCacheStore::new());
        let mut config = crate::cache_config::CacheConfig::default();
        config.cache_stores.group_cache = Some(store.clone());
        let (a, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            backend.clone(),
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        let b = if share_backend {
            crate::test_utils::create_iq_test_client_with_backend(backend)
                .await
                .0
        } else {
            iq_client_with_group_store(store.clone()).await.0
        };
        let group: Jid = "120363000000000263@g.us".parse().unwrap();
        let task = {
            let a = a.clone();
            let group = group.clone();
            tokio::spawn(async move { a.groups().refresh_retry_routing(&group, None).await })
        };
        let id = pending_group_query(&transport, 0).await;
        let (entered, reading) = async_channel::bounded(1);
        let (release, paused) = async_channel::bounded(1);
        *store.pause_read.lock().unwrap() = Some((entered, paused));
        crate::test_utils::answer_iq(
            &a,
            &id,
            &routing_full_result(&id, &group, &[Jid::pn("1555000597")]),
        )
        .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), reading.recv())
            .await
            .unwrap()
            .unwrap();
        {
            let cancelled = b.lock_group_metadata(&group);
            tokio::pin!(cancelled);
            assert!(futures::poll!(&mut cancelled).is_pending());
        }
        assert!(b.try_group_distribution_lock(&group).await.is_some());
        let other: Jid = "120363000000000264@g.us".parse().unwrap();
        drop(b.lock_group_metadata(&other).await);
        let next = b.lock_group_metadata(&group);
        tokio::pin!(next);
        assert!(futures::poll!(&mut next).is_pending());
        release.send(()).await.unwrap();
        let second = tokio::time::timeout(std::time::Duration::from_secs(5), next)
            .await
            .unwrap();
        second.reject_marks();
        task.await.unwrap().unwrap();
        assert!(recovery_state::blob_contains(&b, &group));
        assert!(recovery_state::warm_rejected_contains(&b, &group));
        if share_backend {
            assert!(recovery_state::blob_contains(&a, &group));
        } else {
            assert!(a.groups().routing_snapshot(&group).await.is_none());
        }
    }

    #[tokio::test]
    async fn retry_refresh_keeps_the_roster_hidden_until_readback() {
        let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
        let (entered, reading) = async_channel::bounded(1);
        let (release, paused) = async_channel::bounded(1);
        probe.gate_method = "get_group_metadata";
        probe.gate_skip = 1;
        probe.gate_once = true;
        probe.entered = Some(entered);
        probe.gate = Some(paused);
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let group: Jid = "120363000000000260@g.us".parse().unwrap();
        let members = [Jid::pn("1555000597")];
        let groups = client.groups();
        let (result, ()) = tokio::join!(groups.refresh_retry_routing(&group, None), async {
            let id = pending_group_query(&transport, 0).await;
            crate::test_utils::answer_iq(&client, &id, &routing_full_result(&id, &group, &members))
                .await;
            tokio::time::timeout(std::time::Duration::from_secs(5), reading.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(groups.routing_snapshot(&group).await.is_none());
            release.send(()).await.unwrap();
        });
        assert_eq!(result.unwrap().participants, members);
        assert_eq!(
            groups.routing_snapshot(&group).await.unwrap().participants,
            members
        );
    }

    #[tokio::test]
    async fn retry_refresh_suppresses_stale_entries_after_failed_publication() {
        use std::sync::atomic::{AtomicBool, Ordering};
        for fail_blob in [false, true] {
            let (mut probe, _) = crate::store::release::tests::ProbeBackend::new();
            let fail_put = Arc::new(AtomicBool::new(false));
            probe.fail_before_method = Some(("put_group_metadata", fail_put.clone()));
            let store = Arc::new(crate::test_utils::FailingCacheStore::default());
            let mut config = crate::cache_config::CacheConfig::default();
            config.cache_stores.group_cache = Some(store.clone());
            let (client, transport) =
                crate::test_utils::create_iq_test_client_with_runtime_and_config(
                    Arc::new(probe),
                    Arc::new(crate::runtime_impl::TokioRuntime),
                    config,
                )
                .await;
            let group: Jid = "120363000000000256@g.us".parse().unwrap();
            let stale = Arc::new(GroupRoutingInfo::new(
                vec![Jid::pn("1555000598")],
                AddressingMode::Pn,
            ));
            assert!(
                client
                    .lock_group_metadata(&group)
                    .await
                    .publish(stale)
                    .await
            );
            fail_put.store(fail_blob, Ordering::SeqCst);
            store.fail_set.store(!fail_blob, Ordering::SeqCst);
            let query = {
                let client = client.clone();
                let group = group.clone();
                tokio::spawn(
                    async move { client.groups().refresh_retry_routing(&group, None).await },
                )
            };
            let id = pending_group_query(&transport, 0).await;
            crate::test_utils::answer_iq(
                &client,
                &id,
                &routing_full_result(&id, &group, &[Jid::pn("1555000597")]),
            )
            .await;
            assert!(query.await.unwrap().is_err());
            assert!(
                client.groups().routing_snapshot(&group).await.is_none(),
                "a failed refresh must not authorize a later retry before eviction"
            );
            if fail_blob {
                client
                    .get_group_cache()
                    .try_invalidate(&group)
                    .await
                    .unwrap();
            }
            assert!(client.groups().routing_snapshot(&group).await.is_none());
            store.fail_set.store(false, Ordering::SeqCst);
            fail_put.store(false, Ordering::SeqCst);
            let groups = client.groups();
            let (recovered, ()) = tokio::join!(groups.refresh_retry_routing(&group, None), async {
                let id = pending_group_query(&transport, 1).await;
                crate::test_utils::answer_iq(
                    &client,
                    &id,
                    &routing_full_result(&id, &group, &[Jid::pn("1555000599")]),
                )
                .await;
            });
            assert!(same_routing_snapshot(
                Some(&recovered.unwrap()),
                groups.routing_snapshot(&group).await.as_ref()
            ));
        }
    }

    #[tokio::test]
    async fn routing_proof_skipped_when_connection_replaced_during_publish() {
        use crate::store::release::tests::ProbeBackend;

        let (mut probe, _) = ProbeBackend::new();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        probe.gate_method = "put_group_metadata";
        probe.gate_once = true;
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            crate::cache_config::CacheConfig::default(),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000255@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000597")];
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![Jid::pn("1555000598")],
                    AddressingMode::Pn,
                )),
            )
            .await;

        let notice = client.note_groups_dirty();
        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .routing_info_with_freshness(&group, crate::cache::Freshness::Refresh)
                    .await
            })
        };
        let id = pending_group_query(&transport, 0).await;
        crate::test_utils::answer_iq(&client, &id, &routing_full_result(&id, &group, &members))
            .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("the publish parks inside its durable put")
            .unwrap();

        // Retirement and its successor cross the commit. The started put
        // still finishes, but no proof may ride the successor connection.
        client.notify_connection_shutdown();
        client.reset_connection_shutdown();
        release_tx.send(()).await.unwrap();

        let info = tokio::time::timeout(std::time::Duration::from_secs(5), query)
            .await
            .expect("the started publish finishes after retirement")
            .unwrap()
            .unwrap();
        assert_eq!(info.participants, members);
        assert_eq!(
            bulk_persisted_participants(&client, &group).await,
            Some(members.clone()),
            "the durable commit landed"
        );
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(members)
        );
        assert!(
            client
                .group_metadata_inflight
                .peek_group_server_refresh(&group, notice)
                .is_none(),
            "no proof is published for the retired attempt"
        );

        client
            .lock_group_metadata(&group)
            .await
            .invalidate_for_groups_dirty(notice)
            .await;
        client.group_metadata_inflight.finish_groups_dirty(notice);
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            None,
            "without a proof the drain invalidates the snapshot"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn durable_readback_skips_after_notice_finished() {
        use crate::store::release::tests::ProbeBackend;

        let (mut probe, _) = ProbeBackend::new();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        probe.gate_method = "get_group_metadata";
        probe.gate_once = true;
        probe.gate_skip = 2;
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            crate::cache_config::CacheConfig::default(),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000252@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000591")];

        // The notice finished before this query begins. Its sequence
        // stays visible process-wide, but no drain here can use a
        // proof, so no readback may run.
        let notice = client.note_groups_dirty();
        client.group_metadata_inflight.finish_groups_dirty(notice);

        let query = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().routing_info(&group).await })
        };
        let id = pending_group_query(&transport, 0).await;
        crate::test_utils::answer_iq(&client, &id, &routing_full_result(&id, &group, &members))
            .await;
        let info = tokio::time::timeout(std::time::Duration::from_secs(5), query)
            .await
            .expect("a finished notice must not gate an ordinary publish behind a readback")
            .unwrap()
            .unwrap();
        assert_eq!(info.participants, members);
        assert!(
            entered_rx.try_recv().is_err(),
            "the durable readback gate was never entered"
        );
        let _ = release_tx;
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn durable_matches_rejects_absent_mismatched_and_unreadable_blobs() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};

        let (mut probe, _) = ProbeBackend::new();
        let failing = Arc::new(AtomicBool::new(false));
        probe.fail_before_method = Some(("get_group_metadata", failing.clone()));
        let (client, _transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        let group: Jid = "120363000000000253@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000592")];
        let info = Arc::new(GroupRoutingInfo::new(members.clone(), AddressingMode::Pn));
        let backend = client.persistence_manager.backend();
        let guard = client.lock_group_metadata(&group).await;

        assert!(
            !guard.durable_matches(&info).await,
            "an absent blob gives no proof"
        );
        backend
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&*info).unwrap())
            .await
            .unwrap();
        assert!(
            guard.durable_matches(&info).await,
            "the matching blob confirms"
        );
        let other = Arc::new(GroupRoutingInfo::new(members, AddressingMode::Pn));
        assert!(
            !guard.durable_matches(&other).await,
            "the blob of another publication does not confirm this one"
        );
        failing.store(true, Ordering::SeqCst);
        assert!(
            !guard.durable_matches(&info).await,
            "an unreadable blob gives no proof"
        );
        drop(guard);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn a_newer_groups_dirty_during_the_bulk_flight_still_invalidates() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000217@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000279")];

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        let notice = client.note_groups_dirty();
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(&id, vec![bulk_full_group_node(&group, &members)]),
        )
        .await;
        refresh.await.unwrap().unwrap();
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(members)
        );

        client
            .lock_group_metadata(&group)
            .await
            .invalidate_for_groups_dirty(notice)
            .await;
        client.group_metadata_inflight.finish_groups_dirty(notice);
        assert_eq!(bulk_cached_participants(&client, &group).await, None);
        assert_eq!(bulk_persisted_participants(&client, &group).await, None);
        client.signal_shutdown_sync();
    }

    /// The bulk refresh replaces the stored roster, so it owes the same
    /// retirement preservation as a single-group publish: a rejected blob
    /// left by an unfinished Remove (other addressing mode, no durable
    /// intent) must have its intent recorded before the refresh overwrites
    /// it, and while the intent write keeps failing the refresh must fail
    /// — leaving the groups dirty marker pending — with the evidence blob
    /// intact instead of cleaning over it.
    #[tokio::test]
    async fn bulk_refresh_preserves_retirement_evidence_before_replacing_roster() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::types::message::AddressingMode;

        let (mut probe, _) = ProbeBackend::new();
        let raw = probe.backend.clone();
        let intent_failing = Arc::new(AtomicBool::new(true));
        probe.fail_before_method = Some(("put_group_retirement_intent", intent_failing.clone()));
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000214@g.us".parse().unwrap();
        let departed = Jid::lid("100000000000214");
        let rejected = GroupRoutingInfo::new(vec![departed.clone()], AddressingMode::Lid);
        raw.put_group_metadata(&group.to_string(), &serde_json::to_vec(&rejected).unwrap())
            .await
            .unwrap();
        let fresh_members = vec![Jid::pn("1555000291")];

        // Intent writes failing: the refresh must not overwrite the
        // evidence blob, and its error is what leaves the dirty marker
        // pending for a later retry.
        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(&id, vec![bulk_full_group_node(&group, &fresh_members)]),
        )
        .await;
        let error = refresh.await.unwrap().unwrap_err();
        assert!(matches!(error, GroupRefreshError::Incomplete(_)), "{error}");
        let blob = raw
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .expect("the evidence blob survives");
        let persisted: GroupRoutingInfo = serde_json::from_slice(&blob).unwrap();
        assert_eq!(
            persisted.participants,
            vec![departed],
            "the rejected roster is not overwritten while its intent cannot record"
        );
        assert!(
            raw.group_retirement_intent(&group.to_string())
                .await
                .unwrap()
                .is_none(),
            "no intent could record yet"
        );

        // Intent writes recovered: the same refresh now records the intent
        // first, then replaces the roster, so a redelivered Remove still
        // retires the old sender key.
        intent_failing.store(false, Ordering::Relaxed);
        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(&id, vec![bulk_full_group_node(&group, &fresh_members)]),
        )
        .await;
        refresh.await.unwrap().unwrap();
        assert!(
            raw.group_retirement_intent(&group.to_string())
                .await
                .unwrap()
                .is_some(),
            "the bulk refresh records the retirement intent before replacing the roster"
        );
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(fresh_members),
            "the refreshed roster publishes once the intent is durable"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn subgroup_suggestion_permission_preserves_roster_and_in_flight_refresh() {
        use wacore::types::message::AddressingMode;
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let parent = Jid::group("12345");
        let members = vec![Jid::pn("1001")];
        let info = Arc::new(GroupRoutingInfo::new(members.clone(), AddressingMode::Pn));
        assert!(
            client
                .lock_group_metadata(&parent)
                .await
                .publish(info)
                .await
        );

        let refresh = spawn_bulk_refresh(&client);
        let (id, _) = bulk_sent_frame(&transport, 0).await;
        let change = {
            let client = Arc::clone(&client);
            let parent = parent.clone();
            tokio::spawn(async move {
                client
                    .community()
                    .set_allow_subgroup_suggestions(&parent, true)
                    .await
            })
        };
        let (setting_id, _) = bulk_sent_frame(&transport, 1).await;
        let reply = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", &setting_id)
            .attr("from", &parent)
            .build();
        crate::test_utils::answer_iq(&client, &setting_id, &reply).await;
        change.await.unwrap().unwrap();
        assert_eq!(
            bulk_cached_participants(&client, &parent).await,
            Some(members.clone())
        );
        assert_eq!(
            bulk_persisted_participants(&client, &parent).await,
            Some(members)
        );

        let updated = vec![Jid::pn("1002")];
        let result = bulk_groups_result(&id, vec![bulk_full_group_node(&parent, &updated)]);
        crate::test_utils::answer_iq(&client, &id, &result).await;
        refresh.await.unwrap().unwrap();
        assert_eq!(
            bulk_cached_participants(&client, &parent).await,
            Some(updated)
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refresh_aborts_on_invalidation_during_the_bulk_flight() {
        use wacore::types::message::AddressingMode;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000213@g.us".parse().unwrap();
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![Jid::pn("1555000281")],
                    AddressingMode::Pn,
                )),
            )
            .await;

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        client.lock_group_metadata(&group).await.invalidate().await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![bulk_full_group_node(&group, &[Jid::pn("1555000282")])],
            ),
        )
        .await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(matches!(error, GroupRefreshError::Incomplete(_)), "{error}");
        assert_eq!(bulk_cached_participants(&client, &group).await, None);
        assert!(
            client
                .persistence_manager
                .backend()
                .get_group_metadata(&group.to_string())
                .await
                .unwrap()
                .is_none(),
            "the stale answer must not rewrite the deleted blob"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refresh_aborts_on_cold_blob_deletion_during_the_bulk_flight() {
        use wacore::types::message::AddressingMode;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000214@g.us".parse().unwrap();
        let persisted = GroupRoutingInfo::new(vec![Jid::pn("1555000291")], AddressingMode::Pn);
        client
            .persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&persisted).unwrap())
            .await
            .unwrap();
        assert_eq!(bulk_cached_participants(&client, &group).await, None);

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        client.lock_group_metadata(&group).await.invalidate().await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![bulk_full_group_node(&group, &[Jid::pn("1555000292")])],
            ),
        )
        .await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(matches!(error, GroupRefreshError::Incomplete(_)), "{error}");
        assert_eq!(bulk_cached_participants(&client, &group).await, None);
        assert!(
            client
                .persistence_manager
                .backend()
                .get_group_metadata(&group.to_string())
                .await
                .unwrap()
                .is_none(),
            "a cold deletion during the flight must never be resurrected"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refresh_aborts_when_removal_lands_during_truncated_refetch() {
        use wacore::types::message::AddressingMode;
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000215@g.us".parse().unwrap();
        let staying = Jid::pn("1555000301");
        let leaving = Jid::pn("1555000302");
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![staying.clone(), leaving.clone()],
                    AddressingMode::Pn,
                )),
            )
            .await;

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![
                    NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("truncated", "true")
                        .attr("size", "2")
                        .build(),
                ],
            ),
        )
        .await;
        let (batch_id, _batch_frame) = bulk_sent_frame(&transport, 1).await;

        // The removal patch lands under the lane while the batch IQ is out.
        {
            let metadata = client.lock_group_metadata(&group).await;
            let mut info = Arc::unwrap_or_clone(metadata.current().await.expect("seeded snapshot"));
            info.remove_participants(&[leaving.user.as_str()]);
            metadata.publish(Arc::new(info)).await;
        }

        crate::test_utils::answer_iq(
            &client,
            &batch_id,
            &bulk_groups_result(
                &batch_id,
                vec![bulk_full_group_node(
                    &group,
                    &[staying.clone(), leaving.clone()],
                )],
            ),
        )
        .await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(matches!(error, GroupRefreshError::Incomplete(_)), "{error}");
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(vec![staying]),
            "the newer removal patch survives the stale batch answer"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refresh_fails_when_the_roster_blob_cannot_be_persisted() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::AtomicBool;
        use wacore::types::message::AddressingMode;

        let (mut probe, _) = ProbeBackend::new();
        let failing = Arc::new(AtomicBool::new(true));
        probe.fail_before_method = Some(("put_group_metadata", failing.clone()));
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000216@g.us".parse().unwrap();
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![Jid::pn("1555000311")],
                    AddressingMode::Pn,
                )),
            )
            .await;

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![bulk_full_group_node(&group, &[Jid::pn("1555000312")])],
            ),
        )
        .await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Store(_)),
            "persist failure must fail the refresh: {error}"
        );
        assert!(
            client
                .persistence_manager
                .backend()
                .get_group_metadata(&group.to_string())
                .await
                .unwrap()
                .is_none(),
            "the failed write stored no blob"
        );
        client.signal_shutdown_sync();
    }

    #[test]
    fn bulk_state_is_lazy_and_pointer_sized() {
        let registry = GroupMetadataRegistry::default();
        assert!(
            registry.lock_inner().is_none(),
            "no registry state exists until a flight or refresh begins"
        );
        assert_eq!(
            size_of::<Option<Box<BulkState>>>(),
            size_of::<usize>(),
            "the idle slot is one nullable pointer"
        );
        assert!(
            size_of::<GroupMetadataRegistry>()
                <= size_of::<std::sync::Mutex<HashMap<Jid, Arc<MetadataFlight>>>>(),
            "the merged registry stays within the pre-bulk registry footprint"
        );
    }

    #[test]
    fn registry_inner_frees_after_flight_and_bulk_retire_in_both_orders() {
        let registry = Arc::new(GroupMetadataRegistry::default());
        let group: Jid = "120363000000000220@g.us".parse().unwrap();

        // Bulk begins first, flight second; bulk retires first.
        let bulk = registry.begin_bulk_refresh();
        let MetadataClaim::Leader(lease) = registry.claim(&group) else {
            panic!("first claim leads");
        };
        drop(bulk);
        assert!(
            registry.lock_inner().is_some(),
            "the flight keeps the inner state alive"
        );
        drop(lease);
        assert!(
            registry.lock_inner().is_none(),
            "the last retirement frees the inner state"
        );

        // Flight begins first, bulk second; flight retires first.
        let MetadataClaim::Leader(lease) = registry.claim(&group) else {
            panic!("first claim leads");
        };
        let bulk = registry.begin_bulk_refresh();
        drop(lease);
        assert!(
            registry.lock_inner().is_some(),
            "the bulk tenant keeps the inner state alive"
        );
        drop(bulk);
        assert!(
            registry.lock_inner().is_none(),
            "the last retirement frees the inner state"
        );
    }

    #[tokio::test]
    async fn newer_bulk_refresh_waits_for_the_older_flight_then_refreshes_again() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000217@g.us".parse().unwrap();
        let older_member = Jid::pn("1555000321");
        let newer_member = Jid::pn("1555000322");

        let first = spawn_bulk_refresh(&client);
        let (first_id, _frame) = bulk_sent_frame(&transport, 0).await;
        // A newer trigger while the first IQ is pending queues behind the
        // gate instead of cleaning off the older answer. Wait until it is
        // counted in before answering anything.
        let second = spawn_bulk_refresh(&client);
        crate::test_utils::poll_until("second refresh parked on the gate", || {
            client
                .group_metadata_inflight
                .lock_inner()
                .as_ref()
                .and_then(|inner| inner.bulk.as_ref())
                .map(|state| state.tenants)
                == Some(2)
        })
        .await;

        crate::test_utils::answer_iq(
            &client,
            &first_id,
            &bulk_groups_result(
                &first_id,
                vec![bulk_full_group_node(&group, &[older_member])],
            ),
        )
        .await;
        first.await.unwrap().unwrap();
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(vec![Jid::pn("1555000321")])
        );

        // Only now does the second refresh send its own query.
        let (second_id, _frame) = bulk_sent_frame(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &second_id,
            &bulk_groups_result(
                &second_id,
                vec![bulk_full_group_node(
                    &group,
                    std::slice::from_ref(&newer_member),
                )],
            ),
        )
        .await;
        second.await.unwrap().unwrap();
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(vec![newer_member]),
            "the newer refresh publishes over the older one"
        );
        assert_eq!(transport.sent_count(), 2);
        assert!(
            client.group_metadata_inflight.lock_inner().is_none(),
            "the state is freed when the last tenant leaves"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn queued_refresh_on_a_retired_connection_sends_nothing() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000218@g.us".parse().unwrap();
        let old_member = Jid::pn("1555000331");

        let first = spawn_bulk_refresh(&client);
        let (first_id, _frame) = bulk_sent_frame(&transport, 0).await;
        let second = spawn_bulk_refresh(&client);
        crate::test_utils::poll_until("second refresh parked on the gate", || {
            client
                .group_metadata_inflight
                .lock_inner()
                .as_ref()
                .and_then(|inner| inner.bulk.as_ref())
                .map(|state| state.tenants)
                == Some(2)
        })
        .await;
        client
            .connection_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        crate::test_utils::answer_iq(
            &client,
            &first_id,
            &bulk_groups_result(&first_id, vec![bulk_full_group_node(&group, &[old_member])]),
        )
        .await;
        let first_error = first.await.unwrap().unwrap_err();
        assert!(
            matches!(first_error, GroupRefreshError::StaleScope),
            "the retired owner stops at its scope check: {first_error}"
        );
        let second_error = second.await.unwrap().unwrap_err();
        assert!(
            matches!(second_error, GroupRefreshError::StaleScope),
            "the queued caller rechecks scope on gate acquisition: {second_error}"
        );
        assert_eq!(
            transport.sent_count(),
            1,
            "the queued refresh sends no IQ after the retire"
        );
        assert_eq!(bulk_cached_participants(&client, &group).await, None);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refresh_refetch_publishes_the_post_mutation_roster() {
        use wacore::types::message::AddressingMode;
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000219@g.us".parse().unwrap();
        let staying = Jid::pn("1555000341");
        let leaving = Jid::pn("1555000342");
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![staying.clone(), leaving.clone()],
                    AddressingMode::Pn,
                )),
            )
            .await;

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;

        // The removal lands while the bulk IQ is still pending, before the
        // truncated answer can trigger the batch IQ. The batch checkpoint
        // therefore covers it and its fresh answer may publish.
        {
            let metadata = client.lock_group_metadata(&group).await;
            let mut info = Arc::unwrap_or_clone(metadata.current().await.expect("seeded snapshot"));
            info.remove_participants(&[leaving.user.as_str()]);
            metadata.publish(Arc::new(info)).await;
        }

        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![
                    NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("truncated", "true")
                        .attr("size", "2")
                        .build(),
                ],
            ),
        )
        .await;

        let (batch_id, _batch_frame) = bulk_sent_frame(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &batch_id,
            &bulk_groups_result(
                &batch_id,
                vec![bulk_full_group_node(&group, std::slice::from_ref(&staying))],
            ),
        )
        .await;

        refresh.await.unwrap().unwrap();
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(vec![staying]),
            "the post-mutation batch answer publishes"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refresh_rejects_conflicting_duplicate_rosters() {
        use wacore::types::message::AddressingMode;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000221@g.us".parse().unwrap();
        let seeded = Jid::pn("1555000351");
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![seeded.clone()],
                    AddressingMode::Pn,
                )),
            )
            .await;

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![
                    bulk_full_group_node(&group, &[Jid::pn("1555000352")]),
                    bulk_full_group_node(&group, &[Jid::pn("1555000353")]),
                ],
            ),
        )
        .await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Incomplete(_)),
            "conflicting duplicates must fail the refresh: {error}"
        );
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(vec![seeded]),
            "no guessed roster is published"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refetch_rejects_full_followed_by_forbidden_for_the_same_group() {
        use wacore::types::message::AddressingMode;
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000222@g.us".parse().unwrap();
        let seeded = Jid::pn("1555000361");
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![seeded.clone()],
                    AddressingMode::Pn,
                )),
            )
            .await;

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![
                    NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("truncated", "true")
                        .attr("size", "1")
                        .build(),
                ],
            ),
        )
        .await;
        let (batch_id, _batch_frame) = bulk_sent_frame(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &batch_id,
            &bulk_groups_result(
                &batch_id,
                vec![
                    bulk_full_group_node(&group, &[Jid::pn("1555000362")]),
                    NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("error", "403")
                        .build(),
                ],
            ),
        )
        .await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Incomplete(_)),
            "a full row contradicted by forbidden must fail the refresh: {error}"
        );
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(vec![seeded]),
            "no guessed roster is published"
        );
        client.signal_shutdown_sync();
    }

    fn bulk_participant_notification(
        group: &Jid,
        id: &str,
        action: &'static str,
        participant: &Jid,
    ) -> Arc<wacore_binary::OwnedNodeRef> {
        use wacore_binary::builder::NodeBuilder;
        crate::test_utils::node_to_owned_ref(
            &NodeBuilder::new("notification")
                .attr("type", "w:gp2")
                .attr("from", group.to_string())
                .attr("id", id)
                .attr("offline", "1")
                .children([NodeBuilder::new(action)
                    .children([NodeBuilder::new("participant")
                        .attr("jid", participant.to_string())
                        .build()])
                    .build()])
                .build(),
        )
    }

    #[tokio::test]
    async fn bulk_refresh_aborts_on_remove_notification_with_no_snapshot() {
        use crate::test_utils::TestEventCollector;
        use crate::types::events::Event;
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let collector = Arc::new(TestEventCollector::default());
        let _subscription = client.subscribe_handler(collector.clone());
        let group: Jid = "120363000000000223@g.us".parse().unwrap();
        let unrelated: Jid = "120363000000000299@g.us".parse().unwrap();
        let removed = Jid::pn("1555000381");
        let staying = Jid::pn("1555000382");
        client
            .get_group_cache()
            .insert(
                unrelated.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![staying.clone()],
                    AddressingMode::Pn,
                )),
            )
            .await;
        assert_eq!(bulk_cached_participants(&client, &group).await, None);

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        client
            .process_node(bulk_participant_notification(
                &group, "remove-1", "remove", &removed,
            ))
            .await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![bulk_full_group_node(
                    &group,
                    &[removed.clone(), staying.clone()],
                )],
            ),
        )
        .await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Incomplete(_)),
            "the no-snapshot removal must stale the refresh: {error}"
        );
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            None,
            "no stale roster is published for the mutated group"
        );
        assert!(
            client
                .persistence_manager
                .backend()
                .get_group_metadata(&group.to_string())
                .await
                .unwrap()
                .is_none(),
            "no stale blob is written"
        );
        assert_eq!(
            bulk_cached_participants(&client, &unrelated).await,
            Some(vec![staying]),
            "the unrelated group is untouched"
        );
        let ack = crate::test_utils::decode_sent_iq(&transport, 1).await;
        assert_eq!(ack.get().tag.as_ref(), "ack", "the notification was ACKed");
        assert!(
            collector
                .events()
                .iter()
                .any(|event| matches!(&**event, Event::GroupUpdate(_))),
            "the notification event still dispatched"
        );
        assert_eq!(
            transport.sent_count(),
            2,
            "refresh IQ plus notification ACK"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refresh_aborts_on_add_notification_with_no_snapshot() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000224@g.us".parse().unwrap();
        let added = Jid::pn("1555000391");
        let existing = Jid::pn("1555000392");
        assert_eq!(bulk_cached_participants(&client, &group).await, None);

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        client
            .process_node(bulk_participant_notification(
                &group, "add-1", "add", &added,
            ))
            .await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![bulk_full_group_node(
                    &group,
                    std::slice::from_ref(&existing),
                )],
            ),
        )
        .await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Incomplete(_)),
            "the no-snapshot add must stale the refresh: {error}"
        );
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            None,
            "a roster omitting the new member is not published"
        );
        assert!(
            client
                .persistence_manager
                .backend()
                .get_group_metadata(&group.to_string())
                .await
                .unwrap()
                .is_none()
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refetch_aborts_on_remove_notification_with_no_snapshot() {
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000225@g.us".parse().unwrap();
        let removed = Jid::pn("1555000401");
        let staying = Jid::pn("1555000402");

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![
                    NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("truncated", "true")
                        .attr("size", "2")
                        .build(),
                ],
            ),
        )
        .await;
        let (batch_id, _batch_frame) = bulk_sent_frame(&transport, 1).await;
        // The removal is processed only after the batch IQ went out, so it
        // lands after the batch checkpoint and must stale its answer.
        // (Frame 2 will be this notification's ACK.)
        client
            .process_node(bulk_participant_notification(
                &group, "remove-2", "remove", &removed,
            ))
            .await;
        crate::test_utils::answer_iq(
            &client,
            &batch_id,
            &bulk_groups_result(
                &batch_id,
                vec![bulk_full_group_node(
                    &group,
                    &[removed.clone(), staying.clone()],
                )],
            ),
        )
        .await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Incomplete(_)),
            "the batch checkpoint must stale on the no-snapshot removal: {error}"
        );
        assert_eq!(bulk_cached_participants(&client, &group).await, None);
        assert!(
            client
                .persistence_manager
                .backend()
                .get_group_metadata(&group.to_string())
                .await
                .unwrap()
                .is_none()
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn voluntary_remove_with_no_snapshot_aborts_the_refresh() {
        use wacore::protocol::ProtocolNode;
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000226@g.us".parse().unwrap();
        let removed = Jid::pn("1555000411");
        assert_eq!(bulk_cached_participants(&client, &group).await, None);

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        let response = ParticipantChangeResponse::try_from_node(
            &NodeBuilder::new("participant")
                .attr("jid", &removed)
                .build(),
        )
        .expect("participant response should parse");
        client
            .groups()
            .apply_participant_removals(&group, &[response], ParticipantRemovalScope::Group)
            .await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![bulk_full_group_node(&group, std::slice::from_ref(&removed))],
            ),
        )
        .await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Incomplete(_)),
            "the voluntary removal must stale the refresh: {error}"
        );
        assert_eq!(bulk_cached_participants(&client, &group).await, None);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refresh_aborts_on_remove_notification_with_corrupt_snapshot() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000227@g.us".parse().unwrap();
        let removed = Jid::pn("1555000421");
        let staying = Jid::pn("1555000422");
        client
            .persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), b"not-json")
            .await
            .unwrap();
        assert_eq!(bulk_cached_participants(&client, &group).await, None);

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        // Admission is journaled under the lane before the snapshot read.
        // Recovery drops the corrupt blob under the same lane, and the
        // refresh must still stale on the journaled admission.
        client
            .process_node(bulk_participant_notification(
                &group, "remove-3", "remove", &removed,
            ))
            .await;
        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_group_metadata(&group.to_string())
                .await
                .unwrap(),
            None,
            "recovery dropped the corrupt blob during the remove notification"
        );
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![bulk_full_group_node(
                    &group,
                    &[removed.clone(), staying.clone()],
                )],
            ),
        )
        .await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Incomplete(_)),
            "admission before the recovery must stale the refresh: {error}"
        );
        assert_eq!(bulk_cached_participants(&client, &group).await, None);
        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_group_metadata(&group.to_string())
                .await
                .unwrap(),
            None,
            "recovery dropped the corrupt blob after the owed retirement"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refresh_fill_cancels_on_shutdown_and_replacement_proceeds() {
        use crate::store::release::tests::ProbeBackend;
        use wacore_binary::builder::NodeBuilder;

        let (mut probe, _) = ProbeBackend::new();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        probe.gate_method = "get_lid_mapping";
        probe.gate_once = true;
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        let (client, transport) =
            crate::test_utils::create_iq_test_client_with_backend(Arc::new(probe)).await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000230@g.us".parse().unwrap();
        let lid_member = Jid::lid("1555000501");
        let full_lid_group = NodeBuilder::new("group")
            .attr("id", group.to_string())
            .attr("subject", "Synthetic group")
            .attr("addressing_mode", "lid")
            .children([NodeBuilder::new("participant")
                .attr("jid", lid_member.to_string())
                .build()])
            .build();

        let first = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(&id, vec![full_lid_group.clone()]),
        )
        .await;
        // The PN fill is parked inside the backend lookup.
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("fill reaches the gated backend lookup")
            .unwrap();

        client.notify_connection_shutdown();
        let first_error = tokio::time::timeout(std::time::Duration::from_secs(5), first)
            .await
            .expect("parked fill cancels on retirement without gate release")
            .unwrap()
            .unwrap_err();
        assert!(
            matches!(first_error, GroupRefreshError::StaleScope),
            "{first_error}"
        );

        // A replacement refresh on the fresh connection signal proceeds.
        client.reset_connection_shutdown();
        let second = spawn_bulk_refresh(&client);
        let (second_id, _frame) = bulk_sent_frame(&transport, 1).await;
        release_tx.send(()).await.unwrap();
        crate::test_utils::answer_iq(
            &client,
            &second_id,
            &bulk_groups_result(&second_id, vec![full_lid_group]),
        )
        .await;
        second.await.unwrap().unwrap();
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(vec![lid_member])
        );
        client.signal_shutdown_sync();
    }

    fn capacity_zero_config() -> crate::cache_config::CacheConfig {
        crate::cache_config::CacheConfig {
            group_cache: crate::cache_config::CacheEntryConfig::new(None, 0),
            ..Default::default()
        }
    }

    fn capacity_one_config() -> crate::cache_config::CacheConfig {
        crate::cache_config::CacheConfig {
            group_cache: crate::cache_config::CacheEntryConfig::new(None, 1),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn bulk_refresh_does_not_send_on_a_replacement_socket() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();

        // Park the refresh on the bulk gate, where the connection it was
        // admitted on is already captured.
        let bulk = client.group_metadata_inflight.begin_bulk_refresh();
        let _gate = bulk.gate.lock_arc().await;
        let refresh = spawn_bulk_refresh(&client);
        crate::test_utils::poll_until("refresh parked on the bulk gate", || {
            client
                .group_metadata_inflight
                .lock_inner()
                .as_ref()
                .and_then(|inner| inner.bulk.as_ref())
                .map(|state| state.tenants)
                == Some(2)
        })
        .await;

        // Replace the socket under the same generation, then release the
        // gate. The parked refresh must not put its IQ on the new socket.
        crate::test_utils::install_iq_test_socket(&client, transport.clone());
        drop(_gate);

        let error = tokio::time::timeout(std::time::Duration::from_secs(5), refresh)
            .await
            .expect("parked refresh settles after the gate releases")
            .unwrap()
            .unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::StaleScope),
            "a replaced socket is a stale scope: {error}"
        );
        assert_eq!(
            transport.sent_count(),
            0,
            "no refresh IQ reaches the replacement socket"
        );
        drop(bulk);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refresh_learn_wait_cancels_on_retirement() {
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000249@g.us".parse().unwrap();
        let lid_member = Jid::lid("1555000711");
        let pn_member = Jid::pn("1555000712");

        // Held across the refresh, standing in for an earlier learner
        // still holding the mapping mutex during its durable write. The
        // refresh learner cannot record until this guard drops.
        let mutation = client.lid_pn_cache.lock_mutation().await;

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        let full_lid_group = NodeBuilder::new("group")
            .attr("id", group.to_string())
            .attr("subject", "Synthetic group")
            .attr("addressing_mode", "lid")
            .children([NodeBuilder::new("participant")
                .attr("jid", lid_member.to_string())
                .attr("phone_number", pn_member.to_string())
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &id, &bulk_groups_result(&id, vec![full_lid_group]))
            .await;

        // The refresh holds the group lane only while it waits to learn.
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let lane = client
                    .group_distribution_locks
                    .get_with_by_ref(&group, async { Arc::new(async_lock::Mutex::new(())) })
                    .await;
                if lane.try_lock().is_none() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("refresh reaches the learn wait and holds the lane");

        client.notify_connection_shutdown();
        let error = tokio::time::timeout(std::time::Duration::from_secs(5), refresh)
            .await
            .expect("learn wait releases the lane and bulk gate on retirement")
            .unwrap()
            .unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::StaleScope),
            "retirement during the learn wait is a stale scope: {error}"
        );
        drop(mutation);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refresh_does_not_publish_when_participating_reply_is_incomplete() {
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group_a: Jid = "120363000000000242@g.us".parse().unwrap();
        let group_b: Jid = "120363000000000243@g.us".parse().unwrap();
        let members_a = vec![Jid::pn("1555000721")];

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![
                    bulk_full_group_node(&group_a, &members_a),
                    NodeBuilder::new("group")
                        .attr("id", group_b.to_string())
                        .attr("error", "403")
                        .build(),
                ],
            ),
        )
        .await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Incomplete(_)),
            "a forbidden row rejects the whole reply: {error}"
        );
        assert_eq!(
            bulk_cached_participants(&client, &group_a).await,
            None,
            "no row publishes ahead of the incomplete reply"
        );
        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_group_metadata(&group_a.to_string())
                .await
                .unwrap(),
            None,
            "no blob publishes ahead of the incomplete reply"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refetch_does_not_publish_when_reply_omits_a_requested_group() {
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group_a: Jid = "120363000000000244@g.us".parse().unwrap();
        let group_b: Jid = "120363000000000245@g.us".parse().unwrap();
        let members_a = vec![Jid::pn("1555000731")];
        let truncated = |group: &Jid| {
            NodeBuilder::new("group")
                .attr("id", group.to_string())
                .attr("truncated", "true")
                .attr("size", "1")
                .build()
        };

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(&id, vec![truncated(&group_a), truncated(&group_b)]),
        )
        .await;
        let (batch_id, _batch_frame) = bulk_sent_frame(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &batch_id,
            &bulk_groups_result(&batch_id, vec![bulk_full_group_node(&group_a, &members_a)]),
        )
        .await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Incomplete(_)),
            "an omitted requested row rejects the batch: {error}"
        );
        assert_eq!(
            bulk_cached_participants(&client, &group_a).await,
            None,
            "no row publishes ahead of the omitted row"
        );
        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_group_metadata(&group_a.to_string())
                .await
                .unwrap(),
            None,
            "no blob publishes ahead of the omitted row"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refetch_does_not_publish_when_reply_forbids_a_requested_group() {
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group_a: Jid = "120363000000000246@g.us".parse().unwrap();
        let group_b: Jid = "120363000000000247@g.us".parse().unwrap();
        let members_a = vec![Jid::pn("1555000741")];
        let truncated = |group: &Jid| {
            NodeBuilder::new("group")
                .attr("id", group.to_string())
                .attr("truncated", "true")
                .attr("size", "1")
                .build()
        };

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(&id, vec![truncated(&group_a), truncated(&group_b)]),
        )
        .await;
        let (batch_id, _batch_frame) = bulk_sent_frame(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &batch_id,
            &bulk_groups_result(
                &batch_id,
                vec![
                    bulk_full_group_node(&group_a, &members_a),
                    NodeBuilder::new("group")
                        .attr("id", group_b.to_string())
                        .attr("error", "403")
                        .build(),
                ],
            ),
        )
        .await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Incomplete(_)),
            "a forbidden requested row rejects the batch: {error}"
        );
        assert_eq!(
            bulk_cached_participants(&client, &group_a).await,
            None,
            "no row publishes ahead of the forbidden row"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refetch_rejects_contradictory_rows_across_containers() {
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000248@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000751")];

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![
                    NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("truncated", "true")
                        .attr("size", "1")
                        .build(),
                ],
            ),
        )
        .await;
        let (batch_id, _batch_frame) = bulk_sent_frame(&transport, 1).await;
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", &batch_id)
            .attr(
                "from",
                Jid::new("", wacore_binary::Server::Group).to_string(),
            )
            .children([
                NodeBuilder::new("groups")
                    .children([bulk_full_group_node(&group, &members)])
                    .build(),
                NodeBuilder::new("groups")
                    .children([NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("error", "403")
                        .build()])
                    .build(),
            ])
            .build();
        crate::test_utils::answer_iq(&client, &batch_id, &response).await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Incomplete(_)),
            "a contradiction in a later container rejects the batch: {error}"
        );
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            None,
            "the contradicted roster never publishes"
        );
        assert_eq!(
            client
                .persistence_manager
                .backend()
                .get_group_metadata(&group.to_string())
                .await
                .unwrap(),
            None,
            "no blob publishes from the contradicted reply"
        );
        assert_eq!(transport.sent_count(), 2);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refresh_fails_when_l1_eviction_loses_a_roster_without_a_blob() {
        use crate::store::release::tests::ProbeBackend;

        let (mut probe, _) = ProbeBackend::new();
        probe.noop_group_metadata_put = true;
        let raw = probe.backend.clone();
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            capacity_one_config(),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group_a: Jid = "120363000000000240@g.us".parse().unwrap();
        let group_b: Jid = "120363000000000241@g.us".parse().unwrap();
        let members_a = vec![Jid::pn("1555000701")];
        let members_b = vec![Jid::pn("1555000702")];

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![
                    bulk_full_group_node(&group_a, &members_a),
                    bulk_full_group_node(&group_b, &members_b),
                ],
            ),
        )
        .await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Incomplete(_)),
            "a roster lost from L1 without a blob must withhold the clean: {error}"
        );
        assert_eq!(bulk_cached_participants(&client, &group_a).await, None);
        assert_eq!(
            bulk_cached_participants(&client, &group_b).await,
            Some(members_b),
            "the surviving capacity-one entry is the later roster"
        );
        assert_eq!(
            raw.get_group_metadata(&group_a.to_string()).await.unwrap(),
            None,
            "no durable blob retained the evicted roster"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refresh_succeeds_at_capacity_one_when_blobs_retain_both() {
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            crate::test_utils::create_test_backend().await,
            Arc::new(crate::runtime_impl::TokioRuntime),
            capacity_one_config(),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group_a: Jid = "120363000000000250@g.us".parse().unwrap();
        let group_b: Jid = "120363000000000251@g.us".parse().unwrap();
        let members_a = vec![Jid::pn("1555000761")];
        let members_b = vec![Jid::pn("1555000762")];

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![
                    bulk_full_group_node(&group_a, &members_a),
                    bulk_full_group_node(&group_b, &members_b),
                ],
            ),
        )
        .await;

        refresh.await.unwrap().unwrap();
        assert_eq!(
            bulk_cached_participants(&client, &group_a).await,
            None,
            "capacity one evicted the first roster from L1"
        );
        assert_eq!(
            bulk_cached_participants(&client, &group_b).await,
            Some(members_b)
        );
        assert!(
            client
                .persistence_manager
                .backend()
                .get_group_metadata(&group_a.to_string())
                .await
                .unwrap()
                .is_some(),
            "the durable blob retained the evicted roster"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refresh_aborts_on_promote_notification_with_disk_only_snapshot() {
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000252@g.us".parse().unwrap();
        let lid_member = Jid::lid("1555000771");
        let pn_member = Jid::pn("1555000772");
        let seeded = Arc::new(GroupRoutingInfo::new(
            vec![lid_member.clone()],
            AddressingMode::Lid,
        ));
        client
            .persistence_manager
            .backend()
            .put_group_metadata(
                &group.to_string(),
                &serde_json::to_vec(seeded.as_ref()).unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bulk_cached_participants(&client, &group).await, None);

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        let promote = crate::test_utils::node_to_owned_ref(
            &NodeBuilder::new("notification")
                .attr("type", "w:gp2")
                .attr("from", group.to_string())
                .attr("id", "promote-1")
                .attr("addressing_mode", "lid")
                .attr("offline", "1")
                .children([NodeBuilder::new("promote")
                    .children([NodeBuilder::new("participant")
                        .attr("jid", lid_member.to_string())
                        .attr("phone_number", pn_member.to_string())
                        .build()])
                    .build()])
                .build(),
        );
        client.process_node(promote).await;
        let blob = client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .expect("the promote patch persists to the disk-only blob");
        let stored: GroupRoutingInfo = serde_json::from_slice(&blob).unwrap();
        assert_eq!(
            stored.phone_jid_for_lid_user(&lid_member.user),
            Some(&pn_member),
            "the promote wrote the new phone alias before the refresh answer"
        );

        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![bulk_full_group_node(
                    &group,
                    std::slice::from_ref(&lid_member),
                )],
            ),
        )
        .await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Incomplete(_)),
            "the journaled promote must stale the older refresh answer: {error}"
        );
        let blob = client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .expect("the promote blob survives the stale answer");
        let stored: GroupRoutingInfo = serde_json::from_slice(&blob).unwrap();
        assert_eq!(
            stored.phone_jid_for_lid_user(&lid_member.user),
            Some(&pn_member),
            "the older refresh answer did not overwrite the promote alias"
        );
        assert_eq!(bulk_cached_participants(&client, &group).await, None);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_publish_retains_roster_in_storage_when_l1_capacity_is_zero() {
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            crate::test_utils::create_test_backend().await,
            Arc::new(crate::runtime_impl::TokioRuntime),
            capacity_zero_config(),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000231@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000511"), Jid::pn("1555000512")];

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(
                &id,
                vec![
                    NodeBuilder::new("group")
                        .attr("id", group.to_string())
                        .attr("truncated", "true")
                        .attr("size", "2")
                        .build(),
                ],
            ),
        )
        .await;
        let (batch_id, _batch_frame) = bulk_sent_frame(&transport, 1).await;
        crate::test_utils::answer_iq(
            &client,
            &batch_id,
            &bulk_groups_result(&batch_id, vec![bulk_full_group_node(&group, &members)]),
        )
        .await;

        refresh.await.unwrap().unwrap();
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            None,
            "capacity-zero L1 retains nothing"
        );
        let blob = client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .expect("the roster is retained in storage");
        let stored: GroupRoutingInfo = serde_json::from_slice(&blob).unwrap();
        assert_eq!(stored.participants, members);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_publish_fails_when_capacity_zero_retention_is_absent() {
        use crate::store::release::tests::ProbeBackend;

        let (mut probe, _) = ProbeBackend::new();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        probe.gate_method = "get_group_metadata";
        probe.gate_once = true;
        // The preservation read before publishing passes; the retention
        // readback after it is the read that parks.
        probe.gate_skip = 1;
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            capacity_zero_config(),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000232@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000521")];

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(&id, vec![bulk_full_group_node(&group, &members)]),
        )
        .await;
        // The retention readback is parked inside the backend; drop the
        // blob it is about to read, then let it through.
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("retention readback reaches the gated backend")
            .unwrap();
        client
            .persistence_manager
            .backend()
            .delete_group_metadata(&group.to_string())
            .await
            .unwrap();
        release_tx.send(()).await.unwrap();

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Incomplete(_)),
            "absent retention must withhold the clean: {error}"
        );
        assert_eq!(bulk_cached_participants(&client, &group).await, None);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_publish_fails_when_capacity_zero_readback_is_stale() {
        use crate::store::release::tests::ProbeBackend;
        use wacore::types::message::AddressingMode;

        let (mut probe, _) = ProbeBackend::new();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        probe.gate_method = "get_group_metadata";
        probe.gate_once = true;
        // The preservation read before publishing passes; the retention
        // readback after it is the read that parks.
        probe.gate_skip = 1;
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            capacity_zero_config(),
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000234@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000541")];

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(&id, vec![bulk_full_group_node(&group, &members)]),
        )
        .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx.recv())
            .await
            .expect("retention readback reaches the gated backend")
            .unwrap();
        // Same roster, different announcement flag: the stored snapshot is
        // stale even though its participant list matches.
        let mut stale = GroupRoutingInfo::new(members.clone(), AddressingMode::Pn);
        stale.is_community_announce = Some(true);
        client
            .persistence_manager
            .backend()
            .put_group_metadata(&group.to_string(), &serde_json::to_vec(&stale).unwrap())
            .await
            .unwrap();
        release_tx.send(()).await.unwrap();

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Incomplete(_)),
            "a stale stored snapshot must not count as retention: {error}"
        );
        assert_eq!(bulk_cached_participants(&client, &group).await, None);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_publish_survives_a_custom_store_that_silently_keeps_a_stale_entry() {
        use std::collections::HashMap as StdHashMap;
        use std::sync::Mutex as StdMutex;
        use std::sync::atomic::{AtomicBool, Ordering};
        use wacore::store::cache::{CacheError, CacheResult, CacheStore};
        use wacore::types::message::AddressingMode;

        struct SilentStaleStore {
            entries: StdMutex<StdHashMap<(String, String), Vec<u8>>>,
            fail_set: AtomicBool,
        }

        #[async_trait::async_trait]
        impl CacheStore for SilentStaleStore {
            async fn get(&self, namespace: &str, key: &str) -> CacheResult<Option<Vec<u8>>> {
                Ok(self
                    .entries
                    .lock()
                    .unwrap()
                    .get(&(namespace.to_string(), key.to_string()))
                    .cloned())
            }

            async fn set(
                &self,
                namespace: &str,
                key: &str,
                value: &[u8],
                _ttl: Option<std::time::Duration>,
            ) -> CacheResult<()> {
                if self.fail_set.load(Ordering::SeqCst) {
                    return Err(CacheError::new(std::io::Error::other(
                        "synthetic silent set failure",
                    )));
                }
                self.entries
                    .lock()
                    .unwrap()
                    .insert((namespace.to_string(), key.to_string()), value.to_vec());
                Ok(())
            }

            async fn delete(&self, namespace: &str, key: &str) -> CacheResult<()> {
                self.entries
                    .lock()
                    .unwrap()
                    .remove(&(namespace.to_string(), key.to_string()));
                Ok(())
            }

            async fn clear(&self, namespace: &str) -> CacheResult<()> {
                self.entries
                    .lock()
                    .unwrap()
                    .retain(|(ns, _), _| ns != namespace);
                Ok(())
            }
        }

        let group: Jid = "120363000000000235@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000551")];
        let mut stale = GroupRoutingInfo::new(members.clone(), AddressingMode::Pn);
        stale.is_community_announce = Some(true);
        let stale_bytes = serde_json::to_vec(&stale).unwrap();
        let store = Arc::new(SilentStaleStore {
            entries: StdMutex::new(StdHashMap::from([(
                ("group".to_string(), group.to_string()),
                stale_bytes.clone(),
            )])),
            fail_set: AtomicBool::new(true),
        });
        let config = crate::cache_config::CacheConfig::default().with_cache_stores(
            crate::cache_config::CacheStores {
                group_cache: Some(store.clone()),
                ..Default::default()
            },
        );
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            crate::test_utils::create_test_backend().await,
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(&id, vec![bulk_full_group_node(&group, &members)]),
        )
        .await;
        refresh.await.unwrap().unwrap();

        // Retention was proven against the durable blob, and the stale
        // custom entry was evicted instead of shadowing it: a following
        // CachePreferred routing read cannot return the old roster. The
        // store's set still fails, so the eviction is what removed it.
        let blob = client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .expect("durable blob retained");
        let stored: GroupRoutingInfo = serde_json::from_slice(&blob).unwrap();
        assert_eq!(stored.participants, members);
        assert_eq!(stored.is_community_announce, Some(false));
        assert_eq!(
            store.get("group", &group.to_string()).await.unwrap(),
            None,
            "the stale custom entry was evicted, not silently kept"
        );
        // The eviction forced the next routing read down the cold path,
        // whose phash query is answered not-modified from the blob.
        let routed_task = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().routing_info(&group).await })
        };
        let query_frame = crate::test_utils::decode_sent_iq(&transport, 1).await;
        let query_id = query_frame
            .get()
            .attrs()
            .optional_string("id")
            .expect("an IQ carries an id")
            .into_owned();
        crate::test_utils::answer_iq(&client, &query_id, &iq_result(&query_id, &group)).await;
        let routed = routed_task.await.unwrap().unwrap();
        assert_eq!(routed.participants, members);
        assert_eq!(
            routed.is_community_announce,
            Some(false),
            "the next routing read cannot return the stale roster"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_publish_accepts_a_matching_custom_cache_when_the_blob_is_absent() {
        use crate::store::release::tests::ProbeBackend;
        use std::collections::HashMap as StdHashMap;
        use std::sync::Mutex as StdMutex;
        use wacore::store::cache::{CacheResult, CacheStore};

        struct MapStore {
            entries: StdMutex<StdHashMap<(String, String), Vec<u8>>>,
        }

        #[async_trait::async_trait]
        impl CacheStore for MapStore {
            async fn get(&self, namespace: &str, key: &str) -> CacheResult<Option<Vec<u8>>> {
                Ok(self
                    .entries
                    .lock()
                    .unwrap()
                    .get(&(namespace.to_string(), key.to_string()))
                    .cloned())
            }

            async fn set(
                &self,
                namespace: &str,
                key: &str,
                value: &[u8],
                _ttl: Option<std::time::Duration>,
            ) -> CacheResult<()> {
                self.entries
                    .lock()
                    .unwrap()
                    .insert((namespace.to_string(), key.to_string()), value.to_vec());
                Ok(())
            }

            async fn delete(&self, namespace: &str, key: &str) -> CacheResult<()> {
                self.entries
                    .lock()
                    .unwrap()
                    .remove(&(namespace.to_string(), key.to_string()));
                Ok(())
            }

            async fn clear(&self, namespace: &str) -> CacheResult<()> {
                self.entries
                    .lock()
                    .unwrap()
                    .retain(|(ns, _), _| ns != namespace);
                Ok(())
            }
        }

        let (mut probe, _) = ProbeBackend::new();
        let raw = probe.backend.clone();
        let (entered_tx, entered_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        probe.gate_method = "get_group_metadata";
        probe.gate_once = true;
        // The preservation read before publishing passes; the retention
        // readback after it is the read that parks.
        probe.gate_skip = 1;
        probe.entered = Some(entered_tx);
        probe.gate = Some(release_rx);
        // The durable put retains nothing, so the custom cache copy is
        // the only retention the refresh can rely on.
        probe.noop_group_metadata_put = true;
        let config = crate::cache_config::CacheConfig::default().with_cache_stores(
            crate::cache_config::CacheStores {
                group_cache: Some(Arc::new(MapStore {
                    entries: StdMutex::new(StdHashMap::new()),
                })),
                ..Default::default()
            },
        );
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            Arc::new(probe),
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000236@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000561")];

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(&id, vec![bulk_full_group_node(&group, &members)]),
        )
        .await;

        // The matching deserialized custom copy proves retention on its
        // own: the gated backend read is never reached, so nothing parks.
        tokio::time::timeout(std::time::Duration::from_secs(5), refresh)
            .await
            .expect("matching custom cache retains without a backend read")
            .unwrap()
            .unwrap();
        assert!(
            entered_rx.try_recv().is_err(),
            "the backend readback was never entered"
        );
        let _ = &release_tx;
        assert_eq!(
            raw.get_group_metadata(&group.to_string()).await.unwrap(),
            None,
            "the durable blob is absent; the cache copy alone retained the roster"
        );
        let routed = client.groups().routing_info(&group).await.unwrap();
        assert_eq!(
            routed.participants, members,
            "the matching custom-cache copy serves the roster"
        );
        assert_eq!(transport.sent_count(), 1, "no extra query was needed");
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_publish_withholds_when_custom_cache_cannot_confirm_absence() {
        use wacore::store::cache::{CacheError, CacheResult, CacheStore};

        struct FailingStore;

        #[async_trait::async_trait]
        impl CacheStore for FailingStore {
            async fn get(&self, _namespace: &str, _key: &str) -> CacheResult<Option<Vec<u8>>> {
                Err(CacheError::new(std::io::Error::other(
                    "synthetic get failure",
                )))
            }

            async fn set(
                &self,
                _namespace: &str,
                _key: &str,
                _value: &[u8],
                _ttl: Option<std::time::Duration>,
            ) -> CacheResult<()> {
                Err(CacheError::new(std::io::Error::other(
                    "synthetic set failure",
                )))
            }

            async fn delete(&self, _namespace: &str, _key: &str) -> CacheResult<()> {
                Err(CacheError::new(std::io::Error::other(
                    "synthetic delete failure",
                )))
            }

            async fn clear(&self, _namespace: &str) -> CacheResult<()> {
                Err(CacheError::new(std::io::Error::other(
                    "synthetic clear failure",
                )))
            }
        }

        let config = crate::cache_config::CacheConfig::default().with_cache_stores(
            crate::cache_config::CacheStores {
                group_cache: Some(Arc::new(FailingStore)),
                ..Default::default()
            },
        );
        let (client, transport) = crate::test_utils::create_iq_test_client_with_runtime_and_config(
            crate::test_utils::create_test_backend().await,
            Arc::new(crate::runtime_impl::TokioRuntime),
            config,
        )
        .await;
        crate::test_utils::wait_for_lid_pn_startup(&client).await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000237@g.us".parse().unwrap();
        let members = vec![Jid::pn("1555000571")];

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        crate::test_utils::answer_iq(
            &client,
            &id,
            &bulk_groups_result(&id, vec![bulk_full_group_node(&group, &members)]),
        )
        .await;

        // The durable blob retained the roster, but the unavailable custom
        // cache can neither prove absence nor be evicted, so a possible
        // stale shadow withholds the clean.
        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Incomplete(_)),
            "unconfirmed cache absence must withhold: {error}"
        );
        let blob = client
            .persistence_manager
            .backend()
            .get_group_metadata(&group.to_string())
            .await
            .unwrap()
            .expect("durable blob retained");
        let stored: GroupRoutingInfo = serde_json::from_slice(&blob).unwrap();
        assert_eq!(stored.participants, members);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn bulk_refresh_rejects_conflicting_rows_across_duplicate_containers() {
        use wacore::client::context::GroupRoutingInfo;
        use wacore::types::message::AddressingMode;
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();
        let group: Jid = "120363000000000233@g.us".parse().unwrap();
        let seeded = Jid::pn("1555000531");
        client
            .get_group_cache()
            .insert(
                group.clone(),
                Arc::new(GroupRoutingInfo::new(
                    vec![seeded.clone()],
                    AddressingMode::Pn,
                )),
            )
            .await;

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", &id)
            .attr(
                "from",
                Jid::new("", wacore_binary::Server::Group).to_string(),
            )
            .children([
                NodeBuilder::new("groups")
                    .children([bulk_full_group_node(&group, &[Jid::pn("1555000532")])])
                    .build(),
                NodeBuilder::new("groups")
                    .children([bulk_full_group_node(&group, &[Jid::pn("1555000533")])])
                    .build(),
            ])
            .build();
        crate::test_utils::answer_iq(&client, &id, &response).await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::Incomplete(_)),
            "conflicting duplicate containers must fail the refresh: {error}"
        );
        assert_eq!(
            bulk_cached_participants(&client, &group).await,
            Some(vec![seeded]),
            "no guessed roster is published"
        );
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn empty_bulk_refresh_on_a_retired_connection_is_stale() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        client.enter_live_mode_for_tests();

        let refresh = spawn_bulk_refresh(&client);
        let (id, _frame) = bulk_sent_frame(&transport, 0).await;
        client
            .connection_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        crate::test_utils::answer_iq(&client, &id, &bulk_groups_result(&id, vec![])).await;

        let error = refresh.await.unwrap().unwrap_err();
        assert!(
            matches!(error, GroupRefreshError::StaleScope),
            "an empty answer from a retired connection is stale: {error}"
        );
        assert_eq!(transport.sent_count(), 1);
        client.signal_shutdown_sync();
    }

    #[tokio::test]
    async fn list_participating_sends_the_overview_projection() {
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;

        let query = {
            let client = client.clone();
            tokio::spawn(async move { client.groups().list_participating().await })
        };
        let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
        let sent_ref = sent.get();
        let participating = sent_ref
            .get_optional_child("participating")
            .expect("participating request must carry <participating>");
        assert!(
            participating.get_optional_child("participants").is_none(),
            "overview projection must not request <participants>"
        );
        assert!(
            participating.get_optional_child("description").is_none(),
            "overview projection must not request <description>"
        );
        // Answer an empty list so the spawned query can finish.
        let id = sent_ref
            .attrs()
            .optional_string("id")
            .expect("an IQ carries an id")
            .to_string();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", &id)
            .children([NodeBuilder::new("groups").build()])
            .build();
        crate::test_utils::answer_iq(&client, &id, &response).await;
        let overviews = query.await.unwrap().unwrap();
        assert!(overviews.is_empty());
        assert_eq!(transport.sent_count(), 1);
    }

    #[tokio::test]
    async fn list_participating_returns_overviews_without_participants() {
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group: Jid = "120363000000000031@g.us".parse().unwrap();

        let query = {
            let client = client.clone();
            tokio::spawn(async move { client.groups().list_participating().await })
        };
        let id = pending_group_query(&transport, 0).await;
        // A `<participant>` without `jid` is rejected by the full metadata
        // parser; the slim overview parser must skip it and still succeed.
        // (The live overview request would not ask for participants at all;
        // this proves the parse path no longer depends on them.)
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", &id)
            .children([NodeBuilder::new("groups")
                .children([NodeBuilder::new("group")
                    .attr("id", group.to_string())
                    .attr("subject", "Participating")
                    .attr("addressing_mode", "lid")
                    .attr("size", "3")
                    .children([
                        NodeBuilder::new("participant").build(),
                        NodeBuilder::new("ephemeral")
                            .attr("expiration", "invalid")
                            .build(),
                        NodeBuilder::new("parent").build(),
                    ])
                    .build()])
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &id, &response).await;
        let overviews = query.await.unwrap().unwrap();
        assert_eq!(overviews.len(), 1);
        assert_eq!(overviews[0].id, group);
        assert_eq!(overviews[0].subject, Some("Participating".to_string()));
        assert_eq!(overviews[0].hierarchy, GroupHierarchy::Community);
        assert_eq!(overviews[0].participant_count, Some(3));
        assert_eq!(transport.sent_count(), 1);
    }

    #[tokio::test]
    async fn fetch_overviews_skips_malformed_participants() {
        use wacore_binary::builder::NodeBuilder;

        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let found: Jid = "120363000000000041@g.us".parse().unwrap();
        let jids = vec![found.clone()];

        let query = {
            let client = client.clone();
            let jids = jids.clone();
            tokio::spawn(async move { client.groups().fetch_overviews(&jids).await })
        };
        let id = pending_group_query(&transport, 0).await;
        // Same malformed-participant probe through the batch path: the full
        // parser would reject this node, the overview parser skips it.
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", &id)
            .children([NodeBuilder::new("groups")
                .children([NodeBuilder::new("group")
                    .attr("id", found.to_string())
                    .attr("subject", "Found")
                    .attr("size", "5")
                    .children([
                        NodeBuilder::new("participant").build(),
                        NodeBuilder::new("ephemeral")
                            .attr("expiration", "invalid")
                            .build(),
                    ])
                    .build()])
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &id, &response).await;
        let results = query.await.unwrap().unwrap();
        assert_eq!(results.len(), 1);
        match &results[0] {
            GroupOverviewResult::Found(overview) => {
                assert_eq!(overview.id, found);
                assert_eq!(overview.subject, Some("Found".to_string()));
                assert_eq!(overview.participant_count, Some(5));
            }
            other => panic!("expected Found, got {other:?}"),
        }
    }

    /// A caller that joined a successful flight is answered by it.
    ///
    /// Holds down the observable half of publishing under the registry lock —
    /// that a joiner is answered rather than left to query again. The race the
    /// lock closes (a caller admitted between the leader's decision and the
    /// close) cannot be staged deterministically, so this does not claim to
    /// prove it.
    ///
    /// Replaces a test that aborted `callers[0]` expecting it to be the leader:
    /// Tokio does not promise spawn order, so it asserted the scheduler rather
    /// than the invariant.
    #[tokio::test]
    async fn a_late_joiner_is_answered_rather_than_left_to_query_again() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let group = description_test_group();

        let leader = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().fetch_metadata(&group).await })
        };
        let request_id = pending_group_query(&transport, 0).await;

        let joiner = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move { client.groups().fetch_metadata(&group).await })
        };
        wait_for_joiners(&client, &group, 1).await;

        let response = group_result_with_description(&request_id, &group, None);
        crate::test_utils::answer_iq(&client, &request_id, &response).await;

        leader.await.expect("leader task").expect("leader query");
        joiner
            .await
            .expect("joiner task")
            .expect("a joined caller takes the leader's answer");
        assert_eq!(
            transport.sent().len(),
            1,
            "a caller that joined a successful flight must not query again"
        );
    }

    #[test]
    fn notice_receivers_must_still_be_members() {
        let receiver = Jid::pn("15550000002");
        let mut member = GroupParticipant::new(receiver.clone());
        let mut details = GroupParticipantDetails::default();
        details.group_history_sent = Some(true);
        member.details = Some(Box::new(details));
        let members = [member];
        let mut message = wa::Message::default();
        let mut notice = wa::message::MessageHistoryNotice::default();
        let mut metadata = wa::message::MessageHistoryMetadata::default();
        metadata.history_receivers.push(receiver.to_string());
        notice.message_history_metadata = waproto::protobuf::MessageField::some(metadata);
        message.message_history_notice = waproto::protobuf::MessageField::some(notice);
        assert!(notice_receivers_are_current(&message, &members));
        assert!(!notice_receivers_are_current(&message, &[]));
        message
            .message_history_notice
            .as_option_mut()
            .unwrap()
            .message_history_metadata
            .as_option_mut()
            .unwrap()
            .history_receivers
            .push("invalid".into());
        assert!(!notice_receivers_are_current(&message, &members));
    }

    #[test]
    fn post_join_audience_requires_server_join_time_within_window_and_unshared_state() {
        let now = 1_700_001_000u64;
        let threshold = 3_600u64;
        let own_pn = Jid::pn("15550000001");
        let own_lid = Jid::lid("100000000000001");
        let valid_joiner = Jid::pn("15550000002");
        let no_details = Jid::pn("15550000003");
        let zero_join_time = Jid::pn("15550000004");
        let future_join_time = Jid::pn("15550000005");
        let expired_joiner = Jid::pn("15550000006");
        let already_shared = Jid::pn("15550000007");
        let bot: Jid = "200000000000002@bot".parse().unwrap();
        let second_valid = Jid::lid("100000000000008");

        let make_member = |jid: Jid, join_time: Option<u64>, sent: Option<bool>| {
            let mut details = GroupParticipantDetails::default();
            details.join_time = join_time;
            details.group_history_sent = sent;
            GroupParticipant {
                jid,
                phone_number: None,
                lid: None,
                username: None,
                participant_type: ParticipantType::Member,
                details: Some(Box::new(details)),
            }
        };

        let participants = vec![
            make_member(own_pn.clone(), Some(now - 10), Some(false)),
            make_member(valid_joiner.clone(), Some(now - 60), Some(false)),
            GroupParticipant::new(no_details.clone()),
            make_member(zero_join_time.clone(), Some(0), None),
            make_member(future_join_time.clone(), Some(now + 10), None),
            make_member(expired_joiner.clone(), Some(now - threshold - 1), None),
            make_member(already_shared.clone(), Some(now - 30), Some(true)),
            make_member(bot.clone(), Some(now - 30), None),
            make_member(second_valid.clone(), Some(now - 120), None),
        ];

        assert!(group_history_post_join_audience_is_current(
            &participants,
            std::slice::from_ref(&valid_joiner),
            Some(&own_pn),
            Some(&own_lid),
            now,
            threshold,
            std::num::NonZeroU64::new(now - 60).unwrap(),
        ));
        assert!(!group_history_post_join_audience_is_current(
            &participants,
            std::slice::from_ref(&valid_joiner),
            Some(&own_pn),
            Some(&own_lid),
            now,
            threshold,
            std::num::NonZeroU64::new(now - 59).unwrap(),
        ));
        for rejected in [
            &own_pn,
            &own_lid,
            &no_details,
            &zero_join_time,
            &future_join_time,
            &expired_joiner,
            &already_shared,
            &bot,
        ] {
            assert!(
                !group_history_post_join_audience_is_current(
                    &participants,
                    std::slice::from_ref(rejected),
                    Some(&own_pn),
                    Some(&own_lid),
                    now,
                    threshold,
                    std::num::NonZeroU64::new(now - threshold).unwrap(),
                ),
                "expected {rejected} to be rejected"
            );
        }

        let (selected, min_join_time) = select_post_join_history_recipients(
            &participants,
            &[
                valid_joiner.clone(),
                no_details,
                expired_joiner,
                already_shared,
                bot,
                second_valid.clone(),
            ],
            Some(&own_pn),
            Some(&own_lid),
            now,
            threshold,
        )
        .expect("two valid joiners should be selected");
        assert_eq!(selected.len(), 2);
        assert_eq!(min_join_time, now - 120);
    }

    struct PostJoinMockUploadHttp;

    #[async_trait::async_trait]
    impl crate::http::HttpClient for PostJoinMockUploadHttp {
        async fn execute(
            &self,
            _request: crate::http::HttpRequest,
        ) -> Result<crate::http::HttpResponse, crate::http::HttpError> {
            Ok(crate::http::HttpResponse::new(
                200,
                br#"{"url":"https://cdn.example.invalid/v/synthetic.enc","direct_path":"/v/synthetic.enc"}"#.to_vec(),
            ))
        }
    }

    async fn setup_post_join_client(
        runtime: Arc<dyn wacore::runtime::Runtime>,
        after_join_enabled: bool,
    ) -> (
        Arc<Client>,
        Arc<crate::transport::mock::CapturingMockTransport>,
        Jid,
        Jid,
    ) {
        use wacore::iq::abprops;
        use wacore::store::commands::DeviceCommand;

        let backend = crate::test_utils::create_test_backend().await;
        let (client, transport) = crate::test_utils::create_iq_test_client_with_http(
            backend,
            runtime,
            crate::cache_config::CacheConfig::default(),
            Arc::new(PostJoinMockUploadHttp),
        )
        .await;
        let own_pn = Jid::pn("15550000001");
        let own_lid = Jid::lid("100000000000001");
        client
            .persistence_manager
            .process_command(DeviceCommand::SetId(Some(own_pn.clone())))
            .await;
        client
            .persistence_manager
            .process_command(DeviceCommand::SetLid(Some(own_lid.clone())))
            .await;
        let ab_cache = client.ab_props();
        ab_cache.begin_generation(1).await;
        ab_cache
            .apply_props(
                wacore::store::ab_props::PropsUpdate::Full,
                [
                    (
                        abprops::web::GROUP_HISTORY_SEND_AFTER_JOIN.code,
                        wacore_binary::CompactString::from(if after_join_enabled {
                            "1"
                        } else {
                            "0"
                        }),
                    ),
                    (
                        abprops::web::GROUP_HISTORY_NEW_USER_THRESHOLD_SECS.code,
                        wacore_binary::CompactString::from("86400"),
                    ),
                    (
                        abprops::web::GROUP_HISTORY_MESSAGES_TIME_LIMIT_SECS.code,
                        wacore_binary::CompactString::from("86400"),
                    ),
                    (
                        abprops::web::GROUP_HISTORY_MESSAGE_COUNT_LIMIT.code,
                        wacore_binary::CompactString::from("50"),
                    ),
                ]
                .into_iter(),
            )
            .await;
        (client, transport, own_pn, own_lid)
    }

    fn post_join_group_query_response(
        id: &str,
        group: &Jid,
        own_pn: &Jid,
        own_is_admin: bool,
        joiner: Option<(&Jid, Option<u64>, Option<bool>)>,
    ) -> wacore_binary::Node {
        use wacore_binary::builder::NodeBuilder;

        let mut own_builder = NodeBuilder::new("participant").attr("jid", own_pn);
        if own_is_admin {
            own_builder = own_builder.attr("type", "admin");
        }
        let mut participants = vec![own_builder.build()];
        if let Some((jid, join_time, sent)) = joiner {
            let mut p = NodeBuilder::new("participant").attr("jid", jid);
            if let Some(t) = join_time {
                p = p.attr("join_time", t.to_string());
            }
            if let Some(s) = sent {
                p = p.attr("group_history_sent", if s { "1" } else { "0" });
            }
            participants.push(p.build());
        }
        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", id)
            .attr("from", group)
            .children([NodeBuilder::new("group")
                .attr("id", group.to_string())
                .attr("subject", "Synthetic Post-Join Group")
                .attr("addressing_mode", "pn")
                // Deliberately omit <group_history/>: post-join relies on
                // post-join ABProps and join_time rather than <group_history>.
                .children(participants)
                .build()])
            .build()
    }

    fn post_join_group_props_response(id: &str) -> wacore_binary::Node {
        use wacore_binary::builder::NodeBuilder;

        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", id)
            .children([NodeBuilder::new("props")
                .attr("hash", "synthetic-group-props-hash")
                .build()])
            .build()
    }

    fn post_join_media_conn_response(id: &str) -> wacore_binary::Node {
        use wacore_binary::builder::NodeBuilder;

        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("id", id)
            .children([NodeBuilder::new("media_conn")
                .attr("auth", "synthetic-auth")
                .attr("ttl", "3600")
                .children([NodeBuilder::new("host")
                    .attr("hostname", "cdn.example.invalid")
                    .build()])
                .build()])
            .build()
    }

    async fn answer_next_iq(
        client: &Arc<Client>,
        transport: &Arc<crate::transport::mock::CapturingMockTransport>,
        index: usize,
        build: impl FnOnce(&str) -> wacore_binary::Node,
    ) {
        let sent = crate::test_utils::decode_sent_iq(transport, index).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .expect("an IQ carries an id")
            .to_string();
        let node = build(&id);
        crate::test_utils::answer_iq(client, &id, &node).await;
    }

    fn synthetic_text_message(
        group: &Jid,
        id: &str,
        timestamp: u64,
        text: &str,
    ) -> wa::WebMessageInfo {
        let mut msg = wa::WebMessageInfo::default();
        let mut key = wa::MessageKey::default();
        key.remote_jid = Some(group.to_string());
        key.id = Some(id.to_string());
        key.from_me = Some(false);
        msg.key = waproto::protobuf::MessageField::some(key);
        let mut body = wa::Message::default();
        body.conversation = Some(text.to_string());
        msg.message = waproto::protobuf::MessageField::some(body);
        msg.message_timestamp = Some(timestamp);
        msg.status = Some(wa::web_message_info::Status::SERVER_ACK);
        msg
    }

    #[tokio::test]
    async fn completed_history_retry_repairs_db_only_records_without_resending() {
        use crate::store::release::tests::ProbeBackend;
        use std::sync::atomic::{AtomicBool, Ordering};

        let fails = Arc::new(AtomicBool::new(true));
        let (mut backend, _) = ProbeBackend::new();
        backend.fail_before_method = Some(("store_sent_message", Arc::clone(&fails)));
        let (client, transport) = crate::test_utils::create_iq_test_client_with_http(
            Arc::new(backend),
            Arc::new(crate::TokioRuntime),
            crate::cache_config::CacheConfig::default(),
            Arc::new(crate::test_utils::MockHttpClient),
        )
        .await;
        let owner = Jid::pn("15550000001");
        client
            .persistence_manager
            .process_command(crate::store::commands::DeviceCommand::SetId(Some(
                owner.clone(),
            )))
            .await;
        let group: Jid = "120363000000000099@g.us".parse().unwrap();
        let notice = Arc::new(wa::Message::default());
        let retry = GroupHistoryRetryToken::new(
            group.clone(),
            Vec::new(),
            GroupHistoryPayload::Bundle(Arc::new(wa::Message::default())),
            Arc::clone(&notice),
            "BUNDLE".into(),
            "NOTICE".into(),
            1,
        )
        .with_context(GroupHistoryShareKind::DirectAdd, Some(owner), None);
        let (observer, _, publication) = client
            .prepare_history_retry_observer(&group, "NOTICE", &notice, retry.kind)
            .await
            .unwrap();
        observer.sending();
        {
            let mut delivery = retry.delivery.lock().await;
            delivery.stage = GroupHistoryDeliveryStage::Complete;
            delivery.notice_publication = publication;
        }

        let GroupHistoryShareOutcome::RetryRecordsNotStored { retry, .. } =
            client.groups().retry_group_history(&retry).await
        else {
            panic!("storage failure must leave an accepted share retryable");
        };
        fails.store(false, Ordering::SeqCst);
        assert_eq!(
            client.groups().retry_group_history(&retry).await,
            retry.shared_outcome()
        );
        assert!(
            client
                .persistence_manager
                .backend()
                .get_sent_message(&group.to_string(), "NOTICE")
                .await
                .unwrap()
                .is_some()
        );
        assert!(transport.sent().is_empty());
    }

    #[tokio::test]
    async fn history_retry_keeps_the_upload_across_bundle_cancellation() {
        let now = wacore::time::now_secs() as u64;
        let (client, transport, own_pn, own_lid) =
            setup_post_join_client(Arc::new(crate::TokioRuntime), true).await;
        let group: Jid = "120363000000000099@g.us".parse().unwrap();
        let joiner = Jid::pn("15550000002");
        let mut metadata = wa::message::MessageHistoryMetadata::default();
        metadata.history_receivers = vec![joiner.to_string()];
        metadata.oldest_message_timestamp_in_bundle = Some((now - 120) as i64);
        metadata.message_count = Some(1);
        let mut notice = wa::message::MessageHistoryNotice::default();
        notice.message_history_metadata = waproto::protobuf::MessageField::some(metadata);
        let mut message = wa::Message::default();
        message.message_history_notice = waproto::protobuf::MessageField::some(notice);
        let token = GroupHistoryRetryToken::new(
            group.clone(),
            vec![joiner.clone()],
            GroupHistoryPayload::Upload(Arc::new(b"synthetic history".to_vec())),
            Arc::new(message),
            "BUNDLE-STABLE".into(),
            "NOTICE-STABLE".into(),
            1,
        )
        .with_context(
            GroupHistoryShareKind::PostJoin {
                newest_timestamp: std::num::NonZeroU64::new(now - 120).unwrap(),
            },
            Some(own_pn.clone()),
            Some(own_lid),
        );

        let mut uploaded = None;
        for expect_upload in [true, false] {
            let base = transport.sent().len();
            let attempt = tokio::spawn({
                let client = Arc::clone(&client);
                let token = token.clone();
                async move { client.groups().retry_group_history(&token).await }
            });
            answer_next_iq(&client, &transport, base, |id| {
                post_join_group_query_response(
                    id,
                    &group,
                    &own_pn,
                    true,
                    Some((&joiner, Some(now - 60), Some(false))),
                )
            })
            .await;
            answer_next_iq(
                &client,
                &transport,
                base + 1,
                post_join_group_props_response,
            )
            .await;
            if expect_upload {
                answer_next_iq(&client, &transport, base + 2, post_join_media_conn_response).await;
            }
            crate::test_utils::decode_sent_iq(&transport, base + if expect_upload { 3 } else { 2 })
                .await;
            attempt.abort();
            assert!(attempt.await.unwrap_err().is_cancelled());

            let delivery = token.delivery.lock().await;
            let bundle = delivery.uploaded_bundle.as_ref().unwrap();
            assert_eq!(delivery.stage, GroupHistoryDeliveryStage::Bundle);
            if let Some(first) = &uploaded {
                assert!(Arc::ptr_eq(first, bundle));
            } else {
                uploaded = Some(Arc::clone(bundle));
            }
        }
    }

    #[tokio::test]
    async fn prepare_group_history_share_to_members_succeeds_and_rejects_post_prepare_changes() {
        let runtime = Arc::new(crate::TokioRuntime);
        let now = wacore::time::now_secs() as u64;
        let (client, transport, own_pn, _own_lid) =
            setup_post_join_client(runtime.clone(), true).await;
        let group: Jid = "120363000000000099@g.us".parse().unwrap();
        let joiner = Jid::pn("15550000002");
        let joiner_lid = Jid::lid("100000000000002");
        client
            .learn_lid_pn_mapping_fast(
                &joiner_lid.user,
                &joiner.user,
                crate::lid_pn_cache::LearningSource::Usync,
                true,
            )
            .await;
        let join_time = now - 60;

        let messages = vec![
            synthetic_text_message(&group, "SYNTH-BEFORE-JOIN", now - 120, "before join"),
            synthetic_text_message(&group, "SYNTH-AFTER-JOIN", now - 10, "after join"),
        ];

        let prep_task = {
            let client = client.clone();
            let group = group.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .prepare_group_history_share_to_members(group, &[joiner_lid], &messages)
                    .await
            })
        };

        // 1. Pre-upload metadata + group_props
        answer_next_iq(&client, &transport, 0, |id| {
            post_join_group_query_response(
                id,
                &group,
                &own_pn,
                true,
                Some((&joiner, Some(join_time), Some(false))),
            )
        })
        .await;
        answer_next_iq(&client, &transport, 1, post_join_group_props_response).await;
        // 2. media_conn for upload
        answer_next_iq(&client, &transport, 2, post_join_media_conn_response).await;
        // 3. Post-upload metadata + group_props
        answer_next_iq(&client, &transport, 3, |id| {
            post_join_group_query_response(
                id,
                &group,
                &own_pn,
                true,
                Some((&joiner, Some(join_time), Some(false))),
            )
        })
        .await;
        answer_next_iq(&client, &transport, 4, post_join_group_props_response).await;

        let prep = prep_task
            .await
            .expect("prepare task")
            .expect("prepare result");
        let prepared = match prep {
            HistorySharePreparation::Ready(prepared) => prepared,
            other => panic!("expected Ready, got {other:?}"),
        };
        assert_eq!(
            prepared.message_count, 1,
            "only pre-join message is eligible"
        );
        let history = &prepared
            .notice_message
            .message_history_notice
            .message_history_metadata;
        assert_eq!(
            history.oldest_message_timestamp_in_bundle,
            Some((now - 120) as i64)
        );
        assert_eq!(prepared.recipients, vec![joiner.clone()]);

        // Case A: Recipient leaves the group before delivery -> fail closed.
        let base = transport.sent().len();
        let deliver_left = {
            let client = client.clone();
            let prepared = prepared.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .deliver_prepared_history_share(&prepared)
                    .await
            })
        };
        answer_next_iq(&client, &transport, base, |id| {
            post_join_group_query_response(id, &group, &own_pn, true, None)
        })
        .await;
        answer_next_iq(
            &client,
            &transport,
            base + 1,
            post_join_group_props_response,
        )
        .await;
        assert_eq!(
            deliver_left.await.unwrap(),
            GroupHistoryShareOutcome::Skipped(
                GroupHistorySkipReason::NoOptedInSuccessfulRecipients
            )
        );

        // Case B: Recipient already received history before delivery -> fail closed.
        let base = transport.sent().len();
        let deliver_already = {
            let client = client.clone();
            let prepared = prepared.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .deliver_prepared_history_share(&prepared)
                    .await
            })
        };
        answer_next_iq(&client, &transport, base, |id| {
            post_join_group_query_response(
                id,
                &group,
                &own_pn,
                true,
                Some((&joiner, Some(join_time), Some(true))),
            )
        })
        .await;
        answer_next_iq(
            &client,
            &transport,
            base + 1,
            post_join_group_props_response,
        )
        .await;
        assert_eq!(
            deliver_already.await.unwrap(),
            GroupHistoryShareOutcome::Skipped(
                GroupHistorySkipReason::NoOptedInSuccessfulRecipients
            )
        );

        // Case C: Recipient's join_time expired before delivery -> fail closed.
        let base = transport.sent().len();
        let deliver_expired = {
            let client = client.clone();
            let prepared = prepared.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .deliver_prepared_history_share(&prepared)
                    .await
            })
        };
        answer_next_iq(&client, &transport, base, |id| {
            post_join_group_query_response(
                id,
                &group,
                &own_pn,
                true,
                Some((&joiner, Some(now - 90_000), Some(false))),
            )
        })
        .await;
        answer_next_iq(
            &client,
            &transport,
            base + 1,
            post_join_group_props_response,
        )
        .await;
        assert_eq!(
            deliver_expired.await.unwrap(),
            GroupHistoryShareOutcome::Skipped(
                GroupHistorySkipReason::NoOptedInSuccessfulRecipients
            )
        );

        let mut upload_token = GroupHistoryRetryToken::new(
            group.clone(),
            prepared.recipients.clone(),
            GroupHistoryPayload::Upload(Arc::new(b"synthetic upload".to_vec())),
            Arc::clone(&prepared.notice_message),
            prepared.bundle_message_id.clone(),
            prepared.notice_message_id.clone(),
            prepared.message_count,
        )
        .with_context(
            prepared.kind,
            prepared.owner_pn.clone(),
            prepared.owner_lid.clone(),
        );
        upload_token.delivery = Arc::clone(&prepared.delivery);
        prepared.delivery.lock().await.stage = GroupHistoryDeliveryStage::Notice;
        let base = transport.sent().len();
        let resume_notice = {
            let client = client.clone();
            let token = upload_token.clone();
            tokio::spawn(async move { client.groups().retry_group_history(&token).await })
        };
        answer_next_iq(&client, &transport, base, |id| {
            post_join_group_query_response(
                id,
                &group,
                &own_pn,
                true,
                Some((&joiner, Some(now - 90_000), Some(true))),
            )
        })
        .await;
        answer_next_iq(
            &client,
            &transport,
            base + 1,
            post_join_group_props_response,
        )
        .await;
        // Reaching group routing proves the notice resumed past bundle eligibility.
        crate::test_utils::decode_sent_iq(&transport, base + 2).await;
        resume_notice.abort();
        assert!(resume_notice.await.unwrap_err().is_cancelled());
        assert_eq!(
            upload_token.delivery.lock().await.stage,
            GroupHistoryDeliveryStage::Notice
        );

        // Case D: Sender is demoted from admin before delivery -> fail closed.
        let base = transport.sent().len();
        let deliver_demoted = {
            let client = client.clone();
            let prepared = prepared.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .deliver_prepared_history_share(&prepared)
                    .await
            })
        };
        answer_next_iq(&client, &transport, base, |id| {
            post_join_group_query_response(
                id,
                &group,
                &own_pn,
                false,
                Some((&joiner, Some(join_time), Some(false))),
            )
        })
        .await;
        assert_eq!(
            deliver_demoted.await.unwrap(),
            GroupHistoryShareOutcome::Skipped(GroupHistorySkipReason::SenderNotAuthorized)
        );

        // Case E: Different account attempts delivery -> fail closed before any IQ.
        client
            .persistence_manager
            .process_command(wacore::store::commands::DeviceCommand::SetId(Some(
                Jid::pn("15559999999"),
            )))
            .await;
        assert_eq!(
            client
                .groups()
                .deliver_prepared_history_share(&prepared)
                .await,
            GroupHistoryShareOutcome::Skipped(GroupHistorySkipReason::SenderNotAuthorized)
        );
    }

    #[tokio::test]
    async fn prepare_group_history_share_to_members_rejects_missing_join_time_and_disabled_gate() {
        let runtime = Arc::new(crate::TokioRuntime);
        let now = wacore::time::now_secs() as u64;
        let (client, transport, own_pn, _own_lid) =
            setup_post_join_client(runtime.clone(), true).await;
        let group: Jid = "120363000000000098@g.us".parse().unwrap();
        let joiner = Jid::pn("15550000002");
        let messages = vec![synthetic_text_message(
            &group,
            "SYNTH-1",
            now - 120,
            "hello",
        )];

        // Current member without server join_time must be rejected.
        let task = {
            let client = client.clone();
            let group = group.clone();
            let joiner = joiner.clone();
            let messages = messages.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .prepare_group_history_share_to_members(group, &[joiner], &messages)
                    .await
            })
        };
        answer_next_iq(&client, &transport, 0, |id| {
            post_join_group_query_response(id, &group, &own_pn, true, Some((&joiner, None, None)))
        })
        .await;
        answer_next_iq(&client, &transport, 1, post_join_group_props_response).await;
        match task.await.unwrap().unwrap() {
            HistorySharePreparation::Settled(res) => assert_eq!(
                res.history_share,
                GroupHistoryShareOutcome::Skipped(
                    GroupHistorySkipReason::NoOptedInSuccessfulRecipients
                )
            ),
            other => panic!("expected Settled(Skipped), got {other:?}"),
        }

        // Disabled post-join ABProp must be rejected.
        let (disabled_client, disabled_transport, own_pn2, _own_lid2) =
            setup_post_join_client(runtime, false).await;
        let task2 = {
            let client = disabled_client.clone();
            let group = group.clone();
            let joiner = joiner.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .prepare_group_history_share_to_members(group, &[joiner], &messages)
                    .await
            })
        };
        answer_next_iq(&disabled_client, &disabled_transport, 0, |id| {
            post_join_group_query_response(
                id,
                &group,
                &own_pn2,
                true,
                Some((&joiner, Some(now - 60), Some(false))),
            )
        })
        .await;
        answer_next_iq(
            &disabled_client,
            &disabled_transport,
            1,
            post_join_group_props_response,
        )
        .await;
        match task2.await.unwrap().unwrap() {
            HistorySharePreparation::Settled(res) => assert_eq!(
                res.history_share,
                GroupHistoryShareOutcome::Skipped(GroupHistorySkipReason::SharingDisabled)
            ),
            other => panic!("expected Settled(Skipped), got {other:?}"),
        }
    }
}
