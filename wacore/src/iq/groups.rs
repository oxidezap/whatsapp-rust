use crate::WireEnum;
use crate::iq::node::{collect_children, required_attr, required_child};
use crate::iq::spec::IqSpec;
use crate::protocol::ProtocolNode;
use crate::request::InfoQuery;

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum GroupNodeError {
    #[error("unknown participant type: {0}")]
    UnknownParticipantType(String),
    #[error("expected <{expected}>, got <{actual}>")]
    UnexpectedTag {
        expected: &'static str,
        actual: String,
    },
    #[error("expected <group> or <community>, got <{0}>")]
    UnexpectedGroupTag(String),
    #[error("expected <groups> or <communities>, got <{0}>")]
    UnexpectedParticipatingTag(String),
    #[error("missing <{container}> or direct <{child}> participating result")]
    MissingParticipating {
        container: &'static str,
        child: &'static str,
    },
    #[error("missing required attribute id")]
    MissingId,
    #[error("missing or invalid leave result for the requested community")]
    InvalidCommunityLeaveResult,
    #[error("expected a group JID")]
    InvalidGroupTarget,
    #[error("missing group or community create result")]
    MissingCreateResult,
    #[error("missing group or community invite result")]
    MissingInviteResult,
    #[error("missing membership_approval_requests")]
    MissingMembershipRequests,
    #[error("invalid jid in membership request: {0}")]
    InvalidMembershipJid(#[source] wacore_binary::jid::JidError),
    #[error("invalid group jid: {0}")]
    InvalidGroupJid(#[source] wacore_binary::jid::JidError),
    #[error("expected <group>, <community>, or <membership_approval_request> in join response")]
    MissingJoinResult,
    #[error("unexpected batch group error code '{0}' (expected 403 or 404)")]
    UnexpectedBatchError(String),
    #[error("invalid truncated value '{0}' (expected 'true')")]
    InvalidTruncated(String),
    #[error("missing required attribute size on truncated group")]
    MissingTruncatedSize,
    #[error("reporter of {message_id} has no {attribute}")]
    MissingReporterAttribute {
        message_id: String,
        attribute: &'static str,
    },
    #[error("group-info participant count exceeds {limit}: {0}", limit = GROUP_INFO_PARTICIPANT_LIMIT)]
    TooManyParticipants(usize),
    #[error("{node} missing required '{attribute}' attribute")]
    MissingNodeAttribute {
        node: &'static str,
        attribute: &'static str,
    },
    #[error("invalid appeal status '{0}'")]
    InvalidAppealStatus(String),
    #[error("participant missing required 'jid' attribute")]
    MissingParticipantJid,
    #[error("<add_request> missing required '{0}' attribute")]
    MissingAddRequestAttribute(&'static str),
    #[error("<add_request> 'expiration' is not a u64: {0}")]
    InvalidAddRequestExpiration(#[source] std::num::ParseIntError),
    #[error("invalid '{name}' attribute '{value}': {source}")]
    InvalidInteger {
        name: &'static str,
        value: String,
        #[source]
        source: std::num::ParseIntError,
    },
    #[error("'{name}' attribute exceeds {maximum}: {value}")]
    AttributeOverflow {
        name: &'static str,
        maximum: u32,
        value: u64,
    },
    #[error("{0}")]
    Binary(#[source] crate::error::BoxedErrorSource<wacore_binary::BinaryError>),
    #[error("{0}")]
    Structure(#[source] crate::error::BoxedErrorSource<crate::iq::node::IqParseError>),
    #[error("{0}")]
    Jid(#[from] wacore_binary::jid::JidError),
    #[error("{0}")]
    Wire(#[from] crate::protocol::UnknownWireValue),
    #[error("{0}")]
    Context(#[source] crate::error::BoxedErrorSource<super::contextual::IqResponseError>),
    #[error("{0}")]
    Rejection(#[from] super::spec::ContextualRejection),
}

impl From<wacore_binary::BinaryError> for GroupNodeError {
    fn from(error: wacore_binary::BinaryError) -> Self {
        Self::Binary(crate::error::BoxedErrorSource::new(error))
    }
}

impl From<crate::iq::node::IqParseError> for GroupNodeError {
    fn from(error: crate::iq::node::IqParseError) -> Self {
        Self::Structure(crate::error::BoxedErrorSource::new(error))
    }
}

impl From<super::contextual::IqResponseError> for GroupNodeError {
    fn from(error: super::contextual::IqResponseError) -> Self {
        Self::Context(crate::error::BoxedErrorSource::new(error))
    }
}

impl std::fmt::Debug for GroupNodeError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}
use std::num::NonZeroU32;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{CompactString, Jid, JidExt, Server};
use wacore_binary::{Node, NodeContent, NodeRef};

// Re-export AddressingMode from types::message for convenience
pub use crate::types::message::AddressingMode;

/// IQ namespace for group operations.
pub const GROUP_IQ_NAMESPACE: &str = "w:g2";

/// Maximum length for a WhatsApp group subject (from `group_max_subject` A/B prop).
pub const GROUP_SUBJECT_MAX_LENGTH: usize = 100;

/// Maximum length for a WhatsApp group description (from `group_description_length` A/B prop).
pub const GROUP_DESCRIPTION_MAX_LENGTH: usize = 2048;

/// Maximum number of participants in a group (from `group_size_limit` A/B prop).
pub const GROUP_SIZE_LIMIT: usize = 257;

/// Maximum number of groups in a batch info query.
pub const BATCH_GROUP_INFO_LIMIT: usize = 10_000;

/// Maximum number of pictures in a batch profile picture query.
pub const BATCH_PROFILE_PICTURES_LIMIT: usize = 1_000;

/// Maximum participant count accepted in a group-info response.
pub const GROUP_INFO_PARTICIPANT_LIMIT: u32 = 19_999;

/// Maximum disappearing-message expiration accepted in group metadata.
pub const GROUP_EPHEMERAL_EXPIRATION_MAX: u32 = i32::MAX as u32;
/// Maximum source trigger accepted by group settings.
pub const GROUP_SETTING_TRIGGER_MAX: u32 = 20;
/// Maximum schema evolution version accepted in group metadata.
pub const GROUP_EVOLUTION_VERSION_MAX: u32 = 100;

/// Max for `<ephemeral trigger>`, retained as the setting-specific public name.
pub const EPHEMERAL_TRIGGER_MAX: u32 = GROUP_SETTING_TRIGGER_MAX;

/// Member link mode for group invite links.
#[derive(Debug, Clone, Copy, PartialEq, Eq, WireEnum)]
pub enum MemberLinkMode {
    #[wire = "admin_link"]
    AdminLink,
    #[wire = "all_member_link"]
    AllMemberLink,
}

pub use crate::types::wire_enums::MemberAddMode;

/// Membership approval mode for join requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, WireEnum)]
pub enum MembershipApprovalMode {
    #[wire_default]
    #[wire = "off"]
    Off,
    #[wire = "on"]
    On,
}

pub use crate::types::wire_enums::MemberShareHistoryMode;

/// Review state for an appeal on a suspended group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, WireEnum)]
pub enum GroupAppealStatus {
    #[wire = "approved"]
    Approved,
    #[wire = "in_review"]
    InReview,
    #[wire = "none"]
    NoAppeal,
    #[wire = "rejected"]
    Rejected,
}

/// Growth lock info (system-managed, read-only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrowthLockInfo {
    pub lock_type: String,
    pub expiration: u64,
}

/// Generates a typed error-code enum with `from_code`, `code`, and `Display`.
macro_rules! define_error_code_enum {
    (
        $(#[$meta:meta])*
        $name:ident { $( $variant:ident = $code:literal : $desc:literal ),+ $(,)? }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name {
            $( $variant, )+
            Unknown(u16),
        }

        impl $name {
            pub fn from_code(code: u16) -> Self {
                match code {
                    $( $code => Self::$variant, )+
                    _ => Self::Unknown(code),
                }
            }

            pub fn code(&self) -> u16 {
                match self {
                    $( Self::$variant => $code, )+
                    Self::Unknown(c) => *c,
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match self {
                    $( Self::$variant => write!(f, concat!($desc, " (", stringify!($code), ")")), )+
                    Self::Unknown(c) => write!(f, "unknown error ({c})"),
                }
            }
        }
    };
}

define_error_code_enum! {
    /// Error codes returned when querying invite group info.
    InviteInfoError {
        BadRequest          = 400: "bad request",
        NotAuthorized       = 401: "not authorized",
        NotFound            = 404: "group not found",
        NotAcceptable       = 406: "not acceptable",
        Gone                = 410: "invite link was reset",
        ParentGroupSuspended = 416: "parent group suspended",
        Locked              = 423: "group locked",
        GrowthLocked        = 436: "invite link unavailable",
    }
}

define_error_code_enum! {
    /// Error codes returned when joining a group via invite.
    GroupJoinError {
        AlreadyMember  = 304: "already a member",
        BadRequest     = 400: "bad request",
        Forbidden      = 403: "forbidden",
        NotFound       = 404: "group not found",
        NotAllowed     = 405: "removed from group",
        Conflict       = 409: "conflict",
        Gone           = 410: "invite link was reset",
        CommunityFull  = 412: "community is full",
        GroupFull      = 419: "group is full",
        Locked         = 423: "group locked",
    }
}

/// Query request type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, WireEnum)]
pub enum GroupQueryRequestType {
    #[wire_default]
    #[wire = "interactive"]
    Interactive,
}

/// Participant type (admin level).
#[derive(Debug, Clone, Copy, PartialEq, Eq, WireEnum)]
pub enum ParticipantType {
    #[wire_default]
    #[wire = "member"]
    Member,
    #[wire = "admin"]
    Admin,
    #[wire = "superadmin"]
    SuperAdmin,
}

impl ParticipantType {
    pub fn is_admin(&self) -> bool {
        matches!(self, ParticipantType::Admin | ParticipantType::SuperAdmin)
    }
}

impl TryFrom<Option<&str>> for ParticipantType {
    type Error = GroupNodeError;

    fn try_from(value: Option<&str>) -> Result<Self, Self::Error> {
        match value {
            Some("admin") => Ok(ParticipantType::Admin),
            Some("superadmin") => Ok(ParticipantType::SuperAdmin),
            Some("member") | None => Ok(ParticipantType::Member),
            Some(other) => Err(GroupNodeError::UnknownParticipantType(other.to_owned())),
        }
    }
}
crate::define_validated_string! {
    /// A validated group subject string.
    ///
    /// WhatsApp limits group subjects to [`GROUP_SUBJECT_MAX_LENGTH`] characters.
    pub struct GroupSubject(max_len = GROUP_SUBJECT_MAX_LENGTH, name = "Group subject")
}

crate::define_validated_string! {
    /// A validated group description string.
    ///
    /// WhatsApp limits group descriptions to [`GROUP_DESCRIPTION_MAX_LENGTH`] characters.
    pub struct GroupDescription(max_len = GROUP_DESCRIPTION_MAX_LENGTH, name = "Group description")
}
/// Options for a participant when creating a group.
#[derive(Debug, Clone, bon::Builder)]
#[builder(finish_fn = finish)]
#[non_exhaustive]
pub struct GroupParticipantOptions {
    pub jid: Jid,
    pub phone_number: Option<Jid>,
    pub privacy: Option<Vec<u8>>,
}

/// `build()` finishes into anything the options convert into, not just `Self`.
/// The reflexive `From` covers the plain case, so a caller that already has
/// `impl From<GroupParticipantOptions> for T` keeps compiling.
impl<S: group_participant_options_builder::IsComplete> GroupParticipantOptionsBuilder<S> {
    pub fn build<T: From<GroupParticipantOptions>>(self) -> T {
        self.finish().into()
    }
}

impl GroupParticipantOptions {
    pub fn new(jid: Jid) -> Self {
        Self {
            jid,
            phone_number: None,
            privacy: None,
        }
    }

    pub fn from_phone(phone_number: Jid) -> Self {
        Self::new(phone_number)
    }

    pub fn with_phone_number(mut self, phone_number: Jid) -> Self {
        self.phone_number = Some(phone_number);
        self
    }

    pub fn with_privacy(mut self, privacy: Vec<u8>) -> Self {
        self.privacy = Some(privacy);
        self
    }
}

/// Options for creating a new group.
// `member_link_mode` and the three that follow default to `Some(..)` rather
// than `None`, which bon spells only on a member marked `required` (its
// `Option` shorthand hardcodes a `None` default). `with` restores the
// bare-value setter that shorthand would otherwise have provided.
#[derive(Debug, Clone, bon::Builder)]
#[builder(finish_fn = finish)]
#[non_exhaustive]
pub struct GroupCreateOptions {
    #[builder(into)]
    pub subject: String,
    #[builder(default)]
    pub participants: Vec<GroupParticipantOptions>,
    #[builder(required, default = Some(MemberLinkMode::AdminLink), with = |v: MemberLinkMode| Some(v))]
    pub member_link_mode: Option<MemberLinkMode>,
    #[builder(required, default = Some(MemberAddMode::AllMemberAdd), with = |v: MemberAddMode| Some(v))]
    pub member_add_mode: Option<MemberAddMode>,
    #[builder(required, default = Some(MembershipApprovalMode::Off), with = |v: MembershipApprovalMode| Some(v))]
    pub membership_approval_mode: Option<MembershipApprovalMode>,
    #[builder(required, default = Some(0), with = |v: u32| Some(v))]
    pub ephemeral_expiration: Option<u32>,
    /// Create as a community (parent group). Emits `<parent/>` in the create stanza.
    #[builder(default)]
    pub is_parent: bool,
    /// Whether the community is closed (requires approval to join).
    /// Only used when `is_parent` is true.
    #[builder(default)]
    pub closed: bool,
    /// Allow non-admin members to create subgroups.
    /// Only used when `is_parent` is true.
    #[builder(default)]
    pub allow_non_admin_sub_group_creation: bool,
    /// Create a general chat subgroup alongside the community.
    /// Only used when `is_parent` is true.
    #[builder(default)]
    pub create_general_chat: bool,
    /// Parent community to link this subgroup to. Atomic alternative to
    /// creating then linking; mutually exclusive with `is_parent`.
    #[builder(into)]
    pub linked_parent: Option<Jid>,
    /// Whether this subgroup is hidden from the community's subgroup list.
    /// Visibility is fixed when the subgroup is created or linked; this is not
    /// a post-creation group property.
    #[builder(default)]
    pub hidden_group: bool,
    /// Inline description carried on the create stanza; avoids a follow-up
    /// SetGroupDescription IQ. Validation (length cap) goes through
    /// [`GroupDescription`] so both create paths share the same contract.
    #[builder(into)]
    pub description: Option<GroupDescription>,
}

/// See [`GroupParticipantOptionsBuilder::build`] for why this is generic.
impl<S: group_create_options_builder::IsComplete> GroupCreateOptionsBuilder<S> {
    pub fn build<T: From<GroupCreateOptions>>(self) -> T {
        self.finish().into()
    }
}

impl GroupCreateOptions {
    /// Create options with an explicit subject and the standard group settings.
    ///
    /// Participants are initially empty. Public fields can be customized after
    /// construction; [`Self::builder`] provides the same defaults.
    pub fn new(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            participants: Vec::new(),
            member_link_mode: Some(MemberLinkMode::AdminLink),
            member_add_mode: Some(MemberAddMode::AllMemberAdd),
            membership_approval_mode: Some(MembershipApprovalMode::Off),
            ephemeral_expiration: Some(0),
            is_parent: false,
            closed: false,
            allow_non_admin_sub_group_creation: false,
            create_general_chat: false,
            linked_parent: None,
            hidden_group: false,
            description: None,
        }
    }

    pub fn with_participant(mut self, participant: GroupParticipantOptions) -> Self {
        self.participants.push(participant);
        self
    }

    pub fn with_participants(mut self, participants: Vec<GroupParticipantOptions>) -> Self {
        self.participants = participants;
        self
    }

    pub fn with_member_link_mode(mut self, mode: MemberLinkMode) -> Self {
        self.member_link_mode = Some(mode);
        self
    }

    pub fn with_member_add_mode(mut self, mode: MemberAddMode) -> Self {
        self.member_add_mode = Some(mode);
        self
    }

    pub fn with_ephemeral_expiration(mut self, expiration: u32) -> Self {
        self.ephemeral_expiration = Some(expiration);
        self
    }
}

/// Normalize participants: drop phone_number for non-LID JIDs.
/// Random 8-char hex token for a `<description id="...">` attribute. Shared
/// between create-with-inline-description and SetGroupDescriptionIq so the
/// RNG seeding stays in one place.
fn generate_description_id() -> String {
    use rand::RngExt as _;
    format!(
        "{:08X}",
        rand::make_rng::<rand::rngs::StdRng>().random::<u32>()
    )
}

pub fn normalize_participants(
    participants: &[GroupParticipantOptions],
) -> Vec<GroupParticipantOptions> {
    participants
        .iter()
        .cloned()
        .map(|p| {
            if !p.jid.is_lid() && p.phone_number.is_some() {
                GroupParticipantOptions {
                    phone_number: None,
                    ..p
                }
            } else {
                p
            }
        })
        .collect()
}

/// Build the `<create>` node for group creation.
pub fn build_create_group_node(options: &GroupCreateOptions) -> Node {
    let mut children = Vec::new();

    if let Some(link_mode) = &options.member_link_mode {
        children.push(
            NodeBuilder::new("member_link_mode")
                .string_content(link_mode.as_str())
                .build(),
        );
    }

    if let Some(add_mode) = &options.member_add_mode {
        children.push(
            NodeBuilder::new("member_add_mode")
                .string_content(add_mode.as_str())
                .build(),
        );
    }

    // Normalize participants to avoid sending phone_number for non-LID JIDs
    let participants = normalize_participants(&options.participants);

    for participant in &participants {
        let mut attrs = vec![("jid", participant.jid.to_string())];
        if let Some(pn) = &participant.phone_number {
            attrs.push(("phone_number", pn.to_string()));
        }

        let participant_node = if let Some(privacy_bytes) = &participant.privacy {
            NodeBuilder::new("participant")
                .attrs(attrs)
                .children([NodeBuilder::new("privacy")
                    .string_content(hex::encode(privacy_bytes))
                    .build()])
                .build()
        } else {
            NodeBuilder::new("participant").attrs(attrs).build()
        };
        children.push(participant_node);
    }

    if let Some(expiration) = &options.ephemeral_expiration {
        children.push(
            NodeBuilder::new("ephemeral")
                .attr("expiration", *expiration)
                .build(),
        );
    }

    if let Some(approval_mode) = &options.membership_approval_mode {
        children.push(
            NodeBuilder::new("membership_approval_mode")
                .children([NodeBuilder::new("group_join")
                    .attr("state", approval_mode.as_str())
                    .build()])
                .build(),
        );
    }

    // `<parent>` (this group IS a community) and `<linked_parent>` (this
    // group is a subgroup of X) are mutually exclusive. When both are
    // requested, `linked_parent` wins; it carries an explicit target.
    debug_assert!(
        options.linked_parent.is_none() || !options.is_parent,
        "GroupCreateOptions: linked_parent and is_parent are mutually exclusive"
    );
    if let Some(parent_jid) = &options.linked_parent {
        if options.is_parent {
            log::warn!(
                "GroupCreateOptions has both linked_parent={parent_jid} and is_parent=true \
                 (closed={}, allow_non_admin_sub_group_creation={}, create_general_chat={}); \
                 dropping parent-only flags",
                options.closed,
                options.allow_non_admin_sub_group_creation,
                options.create_general_chat,
            );
        }
        children.push(
            NodeBuilder::new("linked_parent")
                .attr("jid", parent_jid)
                .build(),
        );
    } else if options.is_parent {
        let mut parent_builder = NodeBuilder::new("parent");
        if options.closed {
            parent_builder =
                parent_builder.attr("default_membership_approval_mode", "request_required");
        }
        children.push(parent_builder.build());

        if options.allow_non_admin_sub_group_creation {
            children.push(NodeBuilder::new("allow_non_admin_sub_group_creation").build());
        }
        if options.create_general_chat {
            children.push(NodeBuilder::new("create_general_chat").build());
        }
    }
    if options.hidden_group {
        children.push(NodeBuilder::new("hidden_group").build());
    }

    // Inline description: WA Web emits `<description id="<token>"><body>{text}</body></description>`.
    if let Some(desc) = &options.description {
        children.push(
            NodeBuilder::new("description")
                .attr("id", generate_description_id())
                .children([NodeBuilder::new("body")
                    .string_content(desc.as_str())
                    .build()])
                .build(),
        );
    }

    NodeBuilder::new("create")
        .attr("subject", &options.subject)
        .children(children)
        .build()
}
/// Request to query group information.
///
/// Wire format: `<query request="interactive"/>`
#[derive(Debug, Clone, crate::ProtocolNode)]
#[protocol(tag = "query")]
pub struct GroupQueryRequest {
    #[attr(name = "request", string_enum)]
    pub request: GroupQueryRequestType,
}

fn optional_u64_attr(
    node: &NodeRef<'_>,
    name: &'static str,
) -> Result<Option<u64>, GroupNodeError> {
    let Some(value) = node.attrs().optional_string(name) else {
        return Ok(None);
    };
    value
        .parse()
        .map(Some)
        .map_err(|source| GroupNodeError::InvalidInteger {
            name,
            value: value.into_owned(),
            source,
        })
}

fn optional_bounded_u32_attr(
    node: &NodeRef<'_>,
    name: &'static str,
    maximum: u32,
) -> Result<Option<u32>, GroupNodeError> {
    let Some(value) = optional_u64_attr(node, name)? else {
        return Ok(None);
    };
    let value = u32::try_from(value).map_err(|_| GroupNodeError::AttributeOverflow {
        name,
        maximum,
        value,
    })?;
    if value > maximum {
        return Err(GroupNodeError::AttributeOverflow {
            name,
            maximum,
            value: value.into(),
        });
    }
    Ok(Some(value))
}

/// Less-common participant metadata, allocated only when at least one field is present.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct GroupParticipantDetails {
    /// Server-defined label associated with this participant.
    pub participant_label: Option<CompactString>,
    /// Modification timestamp for `participant_label`.
    pub participant_label_mtime: Option<u64>,
    /// Timestamp when the participant joined the group.
    pub join_time: Option<u64>,
    /// Whether initial group history was delivered to the participant.
    pub group_history_sent: Option<bool>,
    /// Server-rendered participant display name.
    pub display_name: Option<CompactString>,
    /// Whether the participant may be addressed directly.
    pub is_addressable: bool,
}

impl Default for GroupParticipantDetails {
    fn default() -> Self {
        Self {
            participant_label: None,
            participant_label_mtime: None,
            join_time: None,
            group_history_sent: None,
            display_name: None,
            is_addressable: true,
        }
    }
}

impl GroupParticipantDetails {
    fn from_node(node: &NodeRef<'_>) -> Result<Option<Box<Self>>, GroupNodeError> {
        let mut attrs = node.attrs();
        let participant_label = attrs
            .optional_string("participant_label")
            .map(|value| CompactString::from(value.as_ref()));
        let group_history_sent = attrs.optional_bool_value("group_history_sent");
        let display_name = attrs
            .optional_string("display_name")
            .map(|value| CompactString::from(value.as_ref()));
        let is_addressable = attrs.optional_bool_value("addressable").unwrap_or(true);
        attrs.finish()?;

        let details = Self {
            participant_label,
            participant_label_mtime: optional_u64_attr(node, "participant_label_mtime")?,
            join_time: optional_u64_attr(node, "join_time")?,
            group_history_sent,
            display_name,
            is_addressable,
        };
        Ok((details != Self::default()).then(|| Box::new(details)))
    }

    fn apply_to_builder(self, mut builder: NodeBuilder) -> NodeBuilder {
        if let Some(value) = self.participant_label {
            builder = builder.attr("participant_label", value);
        }
        if let Some(value) = self.participant_label_mtime {
            builder = builder.attr("participant_label_mtime", value);
        }
        if let Some(value) = self.join_time {
            builder = builder.attr("join_time", value);
        }
        if let Some(value) = self.group_history_sent {
            builder = builder.attr("group_history_sent", if value { "true" } else { "false" });
        }
        if let Some(value) = self.display_name {
            builder = builder.attr("display_name", value);
        }
        if !self.is_addressable {
            builder = builder.attr("addressable", "false");
        }
        builder
    }
}

/// A participant in a group response.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct GroupParticipantResponse {
    pub jid: Jid,
    pub phone_number: Option<Jid>,
    pub lid: Option<Jid>,
    pub username: Option<CompactString>,
    pub participant_type: ParticipantType,
    pub details: Option<Box<GroupParticipantDetails>>,
}

impl ProtocolNode for GroupParticipantResponse {
    type Error = GroupNodeError;

    fn tag(&self) -> &'static str {
        "participant"
    }

    fn into_node(self) -> Node {
        let mut builder = NodeBuilder::new("participant").attr("jid", self.jid);
        if let Some(pn) = self.phone_number {
            builder = builder.attr("phone_number", pn);
        }
        if let Some(lid) = self.lid {
            builder = builder.attr("lid", lid);
        }
        if let Some(username) = self.username {
            builder = builder.attr("username", username);
        }
        if self.participant_type != ParticipantType::Member {
            builder = builder.attr("type", self.participant_type.as_str());
        }
        if let Some(details) = self.details {
            builder = details.apply_to_builder(builder);
        }
        builder.build()
    }

    #[inline(never)]
    fn try_from_node_ref(node: &NodeRef<'_>) -> Result<Self, Self::Error> {
        if node.tag != "participant" {
            return Err(GroupNodeError::UnexpectedTag {
                expected: "participant",
                actual: node.tag.to_string(),
            });
        }
        let mut attrs = node.attrs();
        let jid = attrs
            .optional_jid("jid")
            .ok_or(GroupNodeError::MissingParticipantJid)?;
        let phone_number = attrs.optional_jid("phone_number");
        let lid = attrs.optional_jid("lid");
        let username = attrs
            .optional_string("username")
            .or_else(|| attrs.optional_string("participant_username"))
            .map(|value| CompactString::from(value.as_ref()));
        let participant_type = attrs
            .optional_string("type")
            .and_then(|s| ParticipantType::try_from(s.as_ref()).ok())
            .unwrap_or(ParticipantType::Member);

        Ok(Self {
            jid,
            phone_number,
            lid,
            username,
            participant_type,
            details: GroupParticipantDetails::from_node(node)?,
        })
    }
}

/// Disappearing-message settings carried by a group's `<ephemeral>` node.
///
/// Stays hand-written. The derive reads a non-numeric bound as absent, but
/// group metadata must reject malformed settings with `InvalidInteger` and
/// preserve the configured maximum on overflow (see the
/// `optional_bounded_u32_attr` helper, shared with the size and evolution reads).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GroupEphemeralSettings {
    pub expiration: Option<u32>,
    pub trigger: Option<u32>,
}

impl ProtocolNode for GroupEphemeralSettings {
    type Error = GroupNodeError;

    fn tag(&self) -> &'static str {
        "ephemeral"
    }

    fn into_node(self) -> Node {
        let mut builder = NodeBuilder::new("ephemeral");
        if let Some(expiration) = self.expiration {
            builder = builder.attr("expiration", expiration);
        }
        if let Some(trigger) = self.trigger {
            builder = builder.attr("trigger", trigger);
        }
        builder.build()
    }

    #[inline(never)]
    fn try_from_node_ref(node: &NodeRef<'_>) -> Result<Self, Self::Error> {
        if node.tag != "ephemeral" {
            return Err(GroupNodeError::UnexpectedTag {
                expected: "ephemeral",
                actual: node.tag.to_string(),
            });
        }

        Ok(Self {
            expiration: optional_bounded_u32_attr(
                node,
                "expiration",
                GROUP_EPHEMERAL_EXPIRATION_MAX,
            )?,
            trigger: optional_bounded_u32_attr(node, "trigger", GROUP_SETTING_TRIGGER_MAX)?,
        })
    }
}

/// Response from a group info query.
///
/// `subject` is optional because the protocol can explicitly omit it.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct GroupMetadataResponse {
    pub id: Jid,
    pub subject: Option<GroupSubject>,
    /// Optional display notification string (from `notify`).
    pub notify: Option<String>,
    pub addressing_mode: AddressingMode,
    pub participants: Vec<GroupParticipantResponse>,
    /// Group creator JID (from `creator` attribute).
    pub creator: Option<Jid>,
    /// Creator's phone-number JID when `creator` is a LID.
    pub creator_pn: Option<Jid>,
    /// Creator's Meta username, when present.
    pub creator_username: Option<String>,
    /// Creator's ISO country code, when present.
    pub creator_country_code: Option<String>,
    /// Group creation timestamp (from `creation` attribute).
    pub creation_time: Option<u64>,
    /// Participant-list version identifier (from `p_v_id`).
    pub participant_version_id: Option<String>,
    /// Admin-list version identifier (from `a_v_id`).
    pub admin_version_id: Option<String>,
    /// Open thread identifier associated with the group.
    pub open_thread_id: Option<String>,
    /// Whether participant identity information was incomplete in this response.
    pub has_missing_participant_identification: bool,
    /// Subject modification timestamp (from `s_t` attribute).
    pub subject_time: Option<u64>,
    /// Subject owner JID (from `s_o` attribute).
    pub subject_owner: Option<Jid>,
    /// Subject owner's phone-number JID (from `s_o_pn`).
    pub subject_owner_pn: Option<Jid>,
    /// Subject owner's Meta username (from `s_o_username`).
    pub subject_owner_username: Option<String>,
    /// Group description body text.
    pub description: Option<String>,
    /// Description ID (for conflict detection when updating).
    pub description_id: Option<String>,
    /// JID of the participant who set the description.
    pub description_owner: Option<Jid>,
    /// Description owner's phone-number JID.
    pub description_owner_pn: Option<Jid>,
    /// Description owner's Meta username.
    pub description_owner_username: Option<String>,
    /// Timestamp when the description was set.
    pub description_time: Option<u64>,
    /// Whether the group is locked (only admins can edit group info).
    pub is_locked: bool,
    /// Whether announcement mode is enabled (only admins can send messages).
    pub is_announcement: bool,
    /// Disappearing-message settings when an `<ephemeral>` node is present.
    pub ephemeral: Option<GroupEphemeralSettings>,
    /// Whether membership approval is required to join.
    pub membership_approval: bool,
    /// Who can add members to the group.
    pub member_add_mode: Option<MemberAddMode>,
    /// Who can use invite links.
    pub member_link_mode: Option<MemberLinkMode>,
    /// Total participant count (from `size` attribute, useful for large groups).
    pub size: Option<u32>,
    /// Whether this group is a community parent group (has `<parent>` child).
    pub is_parent_group: bool,
    /// Whether joins to this parent group require approval by default.
    pub parent_membership_approval_required: bool,
    /// JID of the parent community (for subgroups, from `<linked_parent jid="..."/>`).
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
    /// Whether a suspension appeal may be filed automatically.
    pub suspension_can_auto_file: bool,
    /// Current suspension-appeal state.
    pub appeal_status: Option<GroupAppealStatus>,
    /// Last suspension-appeal update timestamp.
    pub appeal_update_time: Option<u64>,
    /// Whether the group is marked as a support group.
    pub is_support_group: bool,
    /// Whether admin reports are allowed.
    pub allow_admin_reports: bool,
    /// Whether the group is hidden.
    pub is_hidden_group: bool,
    /// Whether incognito mode is enabled.
    pub is_incognito: bool,
    /// Whether group history is enabled.
    pub has_group_history: bool,
    /// Whether automatic participant addition is disabled.
    pub is_auto_add_disabled: bool,
    /// Whether the group carries the CAPI capability marker.
    pub has_capi: bool,
    /// Group schema evolution version.
    pub evolution_version: Option<u32>,
    /// Whether the group safety-check feature is enabled.
    pub has_group_safety_check: bool,
    /// Whether participant labels are enabled.
    pub participant_label_enabled: bool,
    /// Whether limit sharing is enabled.
    pub is_limit_sharing_enabled: bool,
    /// Source trigger for limit-sharing enablement.
    pub limit_sharing_trigger: Option<u32>,
}

impl ProtocolNode for GroupMetadataResponse {
    type Error = GroupNodeError;

    fn tag(&self) -> &'static str {
        "group"
    }

    fn into_node(self) -> Node {
        let mut children: Vec<Node> = self
            .participants
            .into_iter()
            .map(|p| p.into_node())
            .collect();

        if self.has_missing_participant_identification {
            children.push(NodeBuilder::new("missing_participant_identification").build());
        }

        if self.is_locked {
            children.push(NodeBuilder::new("locked").build());
        }
        if self.is_announcement {
            children.push(NodeBuilder::new("announcement").build());
        }
        if let Some(ephemeral) = self.ephemeral {
            children.push(ephemeral.into_node());
        }
        if self.membership_approval {
            children.push(
                NodeBuilder::new("membership_approval_mode")
                    .children(vec![
                        NodeBuilder::new("group_join").attr("state", "on").build(),
                    ])
                    .build(),
            );
        }
        if let Some(ref add_mode) = self.member_add_mode {
            children.push(
                NodeBuilder::new("member_add_mode")
                    .string_content(add_mode.as_str())
                    .build(),
            );
        }
        if let Some(ref link_mode) = self.member_link_mode {
            children.push(
                NodeBuilder::new("member_link_mode")
                    .string_content(link_mode.as_str())
                    .build(),
            );
        }
        if self.description.is_some()
            || self.description_id.is_some()
            || self.description_owner.is_some()
            || self.description_owner_pn.is_some()
            || self.description_owner_username.is_some()
            || self.description_time.is_some()
        {
            let mut desc_builder = NodeBuilder::new("description");
            if let Some(ref desc_id) = self.description_id {
                desc_builder = desc_builder.attr("id", desc_id.as_str());
            }
            if let Some(ref owner) = self.description_owner {
                desc_builder = desc_builder.attr("participant", owner);
            }
            if let Some(ref owner_pn) = self.description_owner_pn {
                desc_builder = desc_builder.attr("participant_pn", owner_pn);
            }
            if let Some(ref username) = self.description_owner_username {
                desc_builder = desc_builder.attr("participant_username", username);
            }
            if let Some(t) = self.description_time {
                desc_builder = desc_builder.attr("t", t);
            }
            if let Some(ref desc) = self.description {
                desc_builder = desc_builder.children([NodeBuilder::new("body")
                    .string_content(desc.as_str())
                    .build()]);
            }
            children.push(desc_builder.build());
        }

        // Community fields
        if self.is_parent_group {
            let mut parent = NodeBuilder::new("parent");
            if self.parent_membership_approval_required {
                parent = parent.attr("default_membership_approval_mode", "request_required");
            }
            children.push(parent.build());
        }
        if let Some(ref parent_jid) = self.parent_group_jid {
            children.push(
                NodeBuilder::new("linked_parent")
                    .attr("jid", parent_jid)
                    .build(),
            );
        }
        if self.is_default_sub_group {
            children.push(NodeBuilder::new("default_sub_group").build());
        }
        if self.is_general_chat {
            children.push(NodeBuilder::new("general_chat").build());
        }
        if self.allow_non_admin_sub_group_creation {
            children.push(NodeBuilder::new("allow_non_admin_sub_group_creation").build());
        }
        if self.no_frequently_forwarded {
            children.push(NodeBuilder::new("no_frequently_forwarded").build());
        }
        if let Some(ref mode) = self.member_share_history_mode {
            children.push(
                NodeBuilder::new("member_share_group_history_mode")
                    .string_content(mode.as_str())
                    .build(),
            );
        }
        if let Some(ref gl) = self.growth_locked {
            children.push(
                NodeBuilder::new("growth_locked")
                    .attr("type", &gl.lock_type)
                    .attr("expiration", gl.expiration)
                    .build(),
            );
        }
        if self.is_support_group {
            children.push(NodeBuilder::new("support").build());
        }
        if self.is_suspended {
            let mut suspended = NodeBuilder::new("suspended");
            if self.suspension_can_auto_file {
                suspended = suspended.attr("can_auto_file", "true");
            }
            children.push(suspended.build());
        }
        if let Some(status) = self.appeal_status {
            children.push(
                NodeBuilder::new("appeal_status")
                    .attr("type", status.as_str())
                    .build(),
            );
        }
        if let Some(value) = self.appeal_update_time {
            children.push(
                NodeBuilder::new("appeal_update_time")
                    .attr("value", value)
                    .build(),
            );
        }
        if self.allow_admin_reports {
            children.push(NodeBuilder::new("allow_admin_reports").build());
        }
        if self.is_hidden_group {
            children.push(NodeBuilder::new("hidden_group").build());
        }
        if self.is_incognito {
            children.push(NodeBuilder::new("incognito").build());
        }
        if self.has_group_history {
            children.push(NodeBuilder::new("group_history").build());
        }
        if self.is_auto_add_disabled {
            children.push(NodeBuilder::new("auto_add_disabled").build());
        }
        if self.has_capi {
            children.push(NodeBuilder::new("capi").build());
        }
        if let Some(value) = self.evolution_version {
            children.push(
                NodeBuilder::new("evolution_version")
                    .attr("value", value)
                    .build(),
            );
        }
        if self.has_group_safety_check {
            children.push(NodeBuilder::new("group_safety_check").build());
        }
        if self.participant_label_enabled {
            children.push(NodeBuilder::new("participant_label_enabled").build());
        }
        if self.is_limit_sharing_enabled {
            let mut limit_sharing = NodeBuilder::new("limit_sharing_enabled");
            if let Some(trigger) = self.limit_sharing_trigger {
                limit_sharing = limit_sharing.attr("trigger", trigger);
            }
            children.push(limit_sharing.build());
        }

        let mut builder = NodeBuilder::new("group")
            .attr("id", self.id)
            .attr("addressing_mode", self.addressing_mode.as_str());

        if let Some(subject) = self.subject {
            builder = builder.attr("subject", subject.as_str());
        }

        if let Some(notify) = self.notify {
            builder = builder.attr("notify", notify);
        }
        if let Some(creator) = self.creator {
            builder = builder.attr("creator", creator);
        }
        if let Some(creator_pn) = self.creator_pn {
            builder = builder.attr("creator_pn", creator_pn);
        }
        if let Some(creator_username) = self.creator_username {
            builder = builder.attr("creator_username", creator_username);
        }
        if let Some(creator_country_code) = self.creator_country_code {
            builder = builder.attr("creator_country_code", creator_country_code);
        }
        if let Some(creation_time) = self.creation_time {
            builder = builder.attr("creation", creation_time);
        }
        if let Some(participant_version_id) = self.participant_version_id {
            builder = builder.attr("p_v_id", participant_version_id);
        }
        if let Some(admin_version_id) = self.admin_version_id {
            builder = builder.attr("a_v_id", admin_version_id);
        }
        if let Some(open_thread_id) = self.open_thread_id {
            builder = builder.attr("open_thread_id", open_thread_id);
        }
        if let Some(subject_time) = self.subject_time {
            builder = builder.attr("s_t", subject_time);
        }
        if let Some(subject_owner) = self.subject_owner {
            builder = builder.attr("s_o", subject_owner);
        }
        if let Some(subject_owner_pn) = self.subject_owner_pn {
            builder = builder.attr("s_o_pn", subject_owner_pn);
        }
        if let Some(subject_owner_username) = self.subject_owner_username {
            builder = builder.attr("s_o_username", subject_owner_username);
        }
        if let Some(size) = self.size {
            builder = builder.attr("size", size);
        }

        builder.children(children).build()
    }

    #[inline(never)]
    fn try_from_node_ref(node: &NodeRef<'_>) -> Result<Self, Self::Error> {
        if node.tag != "group" && node.tag != "community" {
            return Err(GroupNodeError::UnexpectedGroupTag(node.tag.to_string()));
        }

        let mut attrs = node.attrs();
        let id_str = attrs
            .optional_string("id")
            .ok_or(GroupNodeError::MissingId)?;
        let id = parse_group_id(id_str.as_ref())?;

        let subject = attrs
            .optional_string("subject")
            .map(|value| GroupSubject::new_unchecked(value.as_ref()));
        let notify = attrs
            .optional_string("notify")
            .map(|value| value.into_owned());

        let addressing_mode = AddressingMode::try_from(
            attrs
                .optional_string("addressing_mode")
                .as_deref()
                .unwrap_or("pn"),
        )?;

        let creator = attrs.optional_jid("creator");
        let creator_pn = attrs.optional_jid("creator_pn");
        let creator_username = attrs
            .optional_string("creator_username")
            .map(|value| value.into_owned());
        let creator_country_code = attrs
            .optional_string("creator_country_code")
            .map(|value| value.into_owned());
        let creation_time = attrs.optional_u64("creation");
        let participant_version_id = attrs
            .optional_string("p_v_id")
            .map(|value| value.into_owned());
        let admin_version_id = attrs
            .optional_string("a_v_id")
            .map(|value| value.into_owned());
        let open_thread_id = attrs
            .optional_string("open_thread_id")
            .map(|value| value.into_owned());
        let has_missing_participant_identification = node
            .get_optional_child_by_tag(&["missing_participant_identification"])
            .is_some();
        let subject_time = attrs.optional_u64("s_t");
        let subject_owner = attrs.optional_jid("s_o");
        let subject_owner_pn = attrs.optional_jid("s_o_pn");
        let subject_owner_username = attrs
            .optional_string("s_o_username")
            .map(|value| value.into_owned());
        let size = optional_bounded_u32_attr(node, "size", GROUP_INFO_PARTICIPANT_LIMIT)?;

        let participants = collect_children::<GroupParticipantResponse>(node, "participant")?;
        if participants.len() > GROUP_INFO_PARTICIPANT_LIMIT as usize {
            return Err(GroupNodeError::TooManyParticipants(participants.len()));
        }

        let is_locked = node.get_optional_child_by_tag(&["locked"]).is_some();
        let is_announcement = node.get_optional_child_by_tag(&["announcement"]).is_some();

        let ephemeral = node
            .get_optional_child_by_tag(&["ephemeral"])
            .map(GroupEphemeralSettings::try_from_node_ref)
            .transpose()?;

        let membership_approval = node
            .get_optional_child_by_tag(&["membership_approval_mode", "group_join"])
            .and_then(|n| n.attrs().optional_string("state"))
            .is_some_and(|s| s == "on");

        let member_add_mode = node
            .get_optional_child_by_tag(&["member_add_mode"])
            .and_then(|n| n.content_as_string())
            .and_then(|s| MemberAddMode::try_from(s.as_str()).ok());

        let member_link_mode = node
            .get_optional_child_by_tag(&["member_link_mode"])
            .and_then(|n| n.content_as_string())
            .and_then(|s| MemberLinkMode::try_from(s.as_str()).ok());

        let description_node = node.get_optional_child_by_tag(&["description"]);
        let description = description_node
            .and_then(|n| n.get_optional_child("body"))
            .and_then(|body| body.content_as_string())
            .map(|s| s.to_string());
        let description_id = description_node
            .and_then(|n| n.attrs().optional_string("id"))
            .map(|s| s.to_string());
        let description_owner =
            description_node.and_then(|n| n.attrs().optional_jid("participant"));
        let description_owner_pn =
            description_node.and_then(|n| n.attrs().optional_jid("participant_pn"));
        let description_owner_username = description_node
            .and_then(|n| n.attrs().optional_string("participant_username"))
            .map(|value| value.into_owned());
        let description_time = description_node
            .and_then(|n| n.attrs().optional_string("t"))
            .and_then(|s| s.parse::<u64>().ok());

        let parent_node = node.get_optional_child_by_tag(&["parent"]);
        let is_parent_group = parent_node.is_some();
        let parent_membership_approval_required = parent_node
            .and_then(|parent| {
                parent
                    .attrs()
                    .optional_string("default_membership_approval_mode")
            })
            .is_some_and(|value| value == "request_required");
        let parent_group_jid = node
            .get_optional_child_by_tag(&["linked_parent"])
            .and_then(|n| n.attrs().optional_jid("jid"));
        let is_default_sub_group = node
            .get_optional_child_by_tag(&["default_sub_group"])
            .is_some();
        let is_general_chat = node.get_optional_child_by_tag(&["general_chat"]).is_some();
        let allow_non_admin_sub_group_creation = node
            .get_optional_child_by_tag(&["allow_non_admin_sub_group_creation"])
            .is_some();

        let no_frequently_forwarded = node
            .get_optional_child_by_tag(&["no_frequently_forwarded"])
            .is_some();

        let member_share_history_mode = node
            .get_optional_child_by_tag(&["member_share_group_history_mode"])
            .and_then(|n| n.content_as_string())
            .and_then(|s| MemberShareHistoryMode::try_from(s.as_str()).ok());

        let growth_locked = node.get_optional_child_by_tag(&["growth_locked"]).map(|n| {
            let mut attrs = n.attrs();
            GrowthLockInfo {
                lock_type: attrs
                    .optional_string("type")
                    .unwrap_or_default()
                    .to_string(),
                expiration: attrs
                    .optional_string("expiration")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0),
            }
        });

        let is_support_group = node.get_optional_child_by_tag(&["support"]).is_some();
        let suspended_node = node.get_optional_child_by_tag(&["suspended"]);
        let is_suspended = suspended_node.is_some();
        let suspension_can_auto_file = match suspended_node {
            None => false,
            Some(suspended) => {
                let mut attrs = suspended.attrs();
                let can_auto_file = attrs.optional_bool("can_auto_file");
                attrs.finish()?;
                can_auto_file
            }
        };
        let appeal_status = node
            .get_optional_child_by_tag(&["appeal_status"])
            .map(|appeal| {
                let value = appeal.attrs().optional_string("type").ok_or(
                    GroupNodeError::MissingNodeAttribute {
                        node: "appeal_status",
                        attribute: "type",
                    },
                )?;
                GroupAppealStatus::try_from(value.as_ref())
                    .map_err(|_| GroupNodeError::InvalidAppealStatus(value.into_owned()))
            })
            .transpose()?;
        let appeal_update_time = node
            .get_optional_child_by_tag(&["appeal_update_time"])
            .map(|appeal| {
                optional_u64_attr(appeal, "value")?.ok_or(GroupNodeError::MissingNodeAttribute {
                    node: "appeal_update_time",
                    attribute: "value",
                })
            })
            .transpose()?;
        let allow_admin_reports = node
            .get_optional_child_by_tag(&["allow_admin_reports"])
            .is_some();
        let is_hidden_group = node.get_optional_child_by_tag(&["hidden_group"]).is_some();
        let is_incognito = node.get_optional_child_by_tag(&["incognito"]).is_some();
        let has_group_history = node.get_optional_child_by_tag(&["group_history"]).is_some();
        let is_auto_add_disabled = node
            .get_optional_child_by_tag(&["auto_add_disabled"])
            .is_some();
        let has_capi = node.get_optional_child_by_tag(&["capi"]).is_some();
        let evolution_version =
            node.get_optional_child_by_tag(&["evolution_version"])
                .map(|evolution| {
                    optional_bounded_u32_attr(evolution, "value", GROUP_EVOLUTION_VERSION_MAX)?
                        .ok_or(GroupNodeError::MissingNodeAttribute {
                            node: "evolution_version",
                            attribute: "value",
                        })
                })
                .transpose()?;
        let has_group_safety_check = node
            .get_optional_child_by_tag(&["group_safety_check"])
            .is_some();
        let participant_label_enabled = node
            .get_optional_child_by_tag(&["participant_label_enabled"])
            .is_some();
        let limit_sharing_node = node.get_optional_child_by_tag(&["limit_sharing_enabled"]);
        let is_limit_sharing_enabled = limit_sharing_node.is_some();
        let limit_sharing_trigger = limit_sharing_node
            .map(|limit| optional_bounded_u32_attr(limit, "trigger", GROUP_SETTING_TRIGGER_MAX))
            .transpose()?
            .flatten();

        Ok(Self {
            id,
            subject,
            notify,
            addressing_mode,
            participants,
            creator,
            creator_pn,
            creator_username,
            creator_country_code,
            creation_time,
            participant_version_id,
            admin_version_id,
            open_thread_id,
            has_missing_participant_identification,
            subject_time,
            subject_owner,
            subject_owner_pn,
            subject_owner_username,
            description,
            description_id,
            description_owner,
            description_owner_pn,
            description_owner_username,
            description_time,
            is_locked,
            is_announcement,
            ephemeral,
            membership_approval,
            member_add_mode,
            member_link_mode,
            size,
            is_parent_group,
            parent_membership_approval_required,
            parent_group_jid,
            is_default_sub_group,
            is_general_chat,
            allow_non_admin_sub_group_creation,
            no_frequently_forwarded,
            member_share_history_mode,
            growth_locked,
            is_suspended,
            suspension_can_auto_file,
            appeal_status,
            appeal_update_time,
            is_support_group,
            allow_admin_reports,
            is_hidden_group,
            is_incognito,
            has_group_history,
            is_auto_add_disabled,
            has_capi,
            evolution_version,
            has_group_safety_check,
            participant_label_enabled,
            is_limit_sharing_enabled,
            limit_sharing_trigger,
        })
    }
}
/// Request to get all groups the user is participating in.
#[derive(Debug, Clone)]
pub struct GroupParticipatingRequest {
    pub include_participants: bool,
    pub include_description: bool,
}

impl GroupParticipatingRequest {
    pub fn new() -> Self {
        Self {
            include_participants: true,
            include_description: true,
        }
    }

    /// Overview projection (WA Web `hasParticipants` / `hasDescription` presence
    /// flags unset): the server omits `<participants>` and `<description>`
    /// children, so an overview list costs wire bytes for neither. Use this for
    /// [`GroupParticipatingOverviewIq`]; full metadata still uses [`Self::new`].
    pub fn overview() -> Self {
        Self {
            include_participants: false,
            include_description: false,
        }
    }
}

impl Default for GroupParticipatingRequest {
    fn default() -> Self {
        Self::new()
    }
}

impl ProtocolNode for GroupParticipatingRequest {
    type Error = GroupNodeError;

    fn tag(&self) -> &'static str {
        "participating"
    }

    fn into_node(self) -> Node {
        let mut children = Vec::new();
        if self.include_participants {
            children.push(NodeBuilder::new("participants").build());
        }
        if self.include_description {
            children.push(NodeBuilder::new("description").build());
        }
        NodeBuilder::new("participating").children(children).build()
    }

    fn try_from_node_ref(node: &NodeRef<'_>) -> Result<Self, Self::Error> {
        if node.tag != "participating" {
            return Err(GroupNodeError::UnexpectedTag {
                expected: "participating",
                actual: node.tag.to_string(),
            });
        }
        Ok(Self {
            include_participants: node.get_optional_child("participants").is_some(),
            include_description: node.get_optional_child("description").is_some(),
        })
    }
}

/// Slim per-group projection of a participating/batch response: identity,
/// subject, size, and the community-hierarchy flags — nothing else.
///
/// The parser deliberately never visits `<participant>`, `<description>`,
/// `<ephemeral>`, or any other detail child, so overview lists never pay to
/// materialize what they discard. A `<group>` carrying a malformed
/// `<participant>` (e.g. missing `jid`) still parses as an overview; the
/// full [`GroupMetadataResponse`] parser rejects it.
///
/// The protocol has an explicit unnamed-subject shape, so absence is
/// distinct from an empty subject.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct GroupOverviewData {
    pub id: Jid,
    pub subject: Option<String>,
    pub size: Option<u32>,
    pub is_parent_group: bool,
    pub parent_group_jid: Option<Jid>,
    pub is_default_sub_group: bool,
    pub is_general_chat: bool,
}

impl ProtocolNode for GroupOverviewData {
    type Error = GroupNodeError;

    fn tag(&self) -> &'static str {
        "group"
    }

    fn into_node(self) -> Node {
        let mut builder = NodeBuilder::new("group").attr("id", self.id);
        if let Some(subject) = self.subject {
            builder = builder.attr("subject", subject);
        }
        if let Some(size) = self.size {
            builder = builder.attr("size", size);
        }
        let mut children = Vec::new();
        if self.is_parent_group {
            children.push(NodeBuilder::new("parent").build());
        }
        if let Some(parent) = self.parent_group_jid {
            children.push(
                NodeBuilder::new("linked_parent")
                    .attr("jid", parent)
                    .build(),
            );
        }
        if self.is_default_sub_group {
            children.push(NodeBuilder::new("default_sub_group").build());
        }
        if self.is_general_chat {
            children.push(NodeBuilder::new("general_chat").build());
        }
        builder.children(children).build()
    }

    #[inline(never)]
    fn try_from_node_ref(node: &NodeRef<'_>) -> Result<Self, Self::Error> {
        if node.tag != "group" && node.tag != "community" {
            return Err(GroupNodeError::UnexpectedGroupTag(node.tag.to_string()));
        }
        let mut attrs = node.attrs();
        let id_str = attrs
            .optional_string("id")
            .ok_or(GroupNodeError::MissingId)?;
        let id = parse_group_id(id_str.as_ref())?;
        let subject = attrs
            .optional_string("subject")
            .map(|value| value.into_owned());
        attrs.finish()?;
        let size = optional_bounded_u32_attr(node, "size", GROUP_INFO_PARTICIPANT_LIMIT)?;
        let is_parent_group = node.get_optional_child_by_tag(&["parent"]).is_some();
        let parent_group_jid = node
            .get_optional_child_by_tag(&["linked_parent"])
            .map(|linked_parent| -> Result<Jid, GroupNodeError> {
                let mut attrs = linked_parent.attrs();
                let jid = attrs.required_jid("jid")?;
                attrs.finish()?;
                Ok(jid)
            })
            .transpose()?;
        let is_default_sub_group = node
            .get_optional_child_by_tag(&["default_sub_group"])
            .is_some();
        let is_general_chat = node.get_optional_child_by_tag(&["general_chat"]).is_some();
        Ok(Self {
            id,
            subject,
            size,
            is_parent_group,
            parent_group_jid,
            is_default_sub_group,
            is_general_chat,
        })
    }
}

/// Response containing all groups the user is participating in.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct GroupParticipatingResponse {
    pub groups: Vec<GroupMetadataResponse>,
}

/// Slim participating response: one [`GroupOverviewData`] per group.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct GroupParticipatingOverviewResponse {
    pub groups: Vec<GroupOverviewData>,
}

impl ProtocolNode for GroupParticipatingOverviewResponse {
    type Error = GroupNodeError;

    fn tag(&self) -> &'static str {
        "groups"
    }

    fn into_node(self) -> Node {
        let children: Vec<Node> = self.groups.into_iter().map(|g| g.into_node()).collect();
        NodeBuilder::new("groups").children(children).build()
    }

    fn try_from_node_ref(node: &NodeRef<'_>) -> Result<Self, Self::Error> {
        let child_tag = match node.tag.as_ref() {
            "groups" => "group",
            "communities" => "community",
            _ => {
                return Err(GroupNodeError::UnexpectedParticipatingTag(
                    node.tag.to_string(),
                ));
            }
        };
        let groups = collect_children::<GroupOverviewData>(node, child_tag)?;
        Ok(Self { groups })
    }
}

impl ProtocolNode for GroupParticipatingResponse {
    type Error = GroupNodeError;

    fn tag(&self) -> &'static str {
        "groups"
    }

    fn into_node(self) -> Node {
        let children: Vec<Node> = self.groups.into_iter().map(|g| g.into_node()).collect();
        NodeBuilder::new("groups").children(children).build()
    }

    fn try_from_node_ref(node: &NodeRef<'_>) -> Result<Self, Self::Error> {
        let child_tag = match node.tag.as_ref() {
            "groups" => "group",
            "communities" => "community",
            _ => {
                return Err(GroupNodeError::UnexpectedParticipatingTag(
                    node.tag.to_string(),
                ));
            }
        };
        let groups = collect_children::<GroupMetadataResponse>(node, child_tag)?;

        Ok(Self { groups })
    }
}
/// Outcome of a [`GroupQueryIq`]. `NotModified` is returned when we sent a
/// participant `phash` that matched the server's, so it omitted `<group>` (WA Web
/// queryGroup phash skip) — the caller should reuse its cached metadata.
#[derive(Debug, Clone)]
pub enum GroupMetadataOutcome {
    Full(Box<GroupMetadataResponse>),
    NotModified,
}

/// IQ specification for querying a specific group's info.
///
/// When `phash` is set, the query carries `<query request="interactive"
/// phash="2:.."/>` so an unchanged group is answered with an absent `<group>`
/// ([`GroupMetadataOutcome::NotModified`]).
#[derive(Debug, Clone)]
pub struct GroupQueryIq {
    pub group_jid: Jid,
    /// A `CompactString` because that is what a phash is everywhere else:
    /// `MessageUtils::participant_list_hash` produces one, the send memos hold
    /// one, and a ten-byte value lives inside it with nothing on the heap. A
    /// `String` here would allocate once to be built and again on the clone
    /// into the node attribute below.
    pub phash: Option<CompactString>,
}

impl GroupQueryIq {
    pub fn new(group_jid: &Jid) -> Self {
        Self {
            group_jid: group_jid.clone(),
            phash: None,
        }
    }

    /// Query carrying the cached participant `phash` so the server can answer
    /// "not-modified" by omitting `<group>`.
    pub fn with_phash(group_jid: &Jid, phash: Option<CompactString>) -> Self {
        Self {
            group_jid: group_jid.clone(),
            phash,
        }
    }
}

impl IqSpec for GroupQueryIq {
    type Response = GroupMetadataOutcome;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        let mut query = GroupQueryRequest::default().into_node();
        if let Some(ref phash) = self.phash {
            query.attrs.insert("phash", phash.clone());
        }
        InfoQuery::get_ref(
            GROUP_IQ_NAMESPACE,
            &self.group_jid,
            Some(NodeContent::Nodes(vec![query])),
        )
    }

    #[inline(never)]
    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        match response
            .get_optional_child("group")
            .or_else(|| response.get_optional_child("community"))
        {
            Some(group_node) => Ok(GroupMetadataOutcome::Full(Box::new(
                GroupMetadataResponse::try_from_node_ref(group_node)?,
            ))),
            None => Ok(GroupMetadataOutcome::NotModified),
        }
    }
}

/// IQ specification for getting all groups the user is participating in.
#[derive(Debug, Clone, Default)]
pub struct GroupParticipatingIq;

impl GroupParticipatingIq {
    pub fn new() -> Self {
        Self
    }
}

impl IqSpec for GroupParticipatingIq {
    type Response = GroupParticipatingResponse;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        build_participating_iq()
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        if has_participating_shape(response, "groups", "group") {
            parse_participating_response(response, "groups", "group")
        } else {
            parse_community_participating_response(response)
        }
    }
}

/// Bulk participating-groups query for roster refresh callers.
///
/// Sends the same request as [`GroupParticipatingIq`], but returns
/// [`BatchGroupMetadataResult`] rows so a truncated entry stays visible as
/// [`BatchGroupMetadataResult::Truncated`] instead of being parsed as a full
/// group with an empty roster. Callers that publish rosters refetch the
/// truncated rows in batches. Generic callers keep [`GroupParticipatingIq`]
/// and its semantics unchanged.
#[derive(Debug, Clone, Default)]
pub struct GroupParticipatingRefreshIq;

impl GroupParticipatingRefreshIq {
    pub fn new() -> Self {
        Self
    }
}

impl IqSpec for GroupParticipatingRefreshIq {
    type Response = Vec<BatchGroupMetadataResult>;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        build_participating_iq()
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        parse_participating_refresh_response(response)
    }
}

fn parse_participating_refresh_response(
    response: &NodeRef<'_>,
) -> Result<Vec<BatchGroupMetadataResult>, GroupNodeError> {
    // Every container occurrence and every direct row is collected: a
    // second container or a direct row beside a container must not hide
    // rows from the caller's duplicate validation. Identical duplicates
    // are the caller's to dedupe; contradictions fail there.
    let mut groups = Vec::new();
    let mut seen_shape = false;
    if response.tag == "groups" || response.tag == "communities" {
        let (child_tag, is_community) = if response.tag == "groups" {
            ("group", false)
        } else {
            ("community", true)
        };
        groups.extend(parse_refresh_entries(response, child_tag, is_community)?);
        seen_shape = true;
    } else {
        let mut direct_group = false;
        let mut direct_community = false;
        for child in response.children().unwrap_or_default() {
            match child.tag.as_ref() {
                "groups" => {
                    seen_shape = true;
                    groups.extend(parse_refresh_entries(child, "group", false)?);
                }
                "communities" => {
                    seen_shape = true;
                    groups.extend(parse_refresh_entries(child, "community", true)?);
                }
                "group" => direct_group = true,
                "community" => direct_community = true,
                _ => {}
            }
        }
        if direct_group {
            seen_shape = true;
            groups.extend(parse_refresh_entries(response, "group", false)?);
        }
        if direct_community {
            seen_shape = true;
            groups.extend(parse_refresh_entries(response, "community", true)?);
        }
    }
    if !seen_shape {
        return Err(GroupNodeError::MissingParticipating {
            container: "groups",
            child: "group",
        });
    }
    Ok(groups)
}

fn batch_group_result(
    node: &NodeRef<'_>,
    is_community: bool,
) -> Result<BatchGroupMetadataResult, GroupNodeError> {
    Ok(match batch_group_shape(node)? {
        BatchGroupShape::Full => {
            let mut full = GroupMetadataResponse::try_from_node_ref(node)?;
            if is_community {
                full.is_parent_group = true;
            }
            BatchGroupMetadataResult::Full(Box::new(full))
        }
        BatchGroupShape::Truncated { id, size } => BatchGroupMetadataResult::Truncated {
            id,
            size,
            is_parent_group: is_community,
        },
        BatchGroupShape::Forbidden(id) => BatchGroupMetadataResult::Forbidden(id),
        BatchGroupShape::NotFound(id) => BatchGroupMetadataResult::NotFound(id),
    })
}

fn collect_batch_group_rows(
    parent: &NodeRef<'_>,
    child_tag: &'static str,
    is_community: bool,
) -> Result<Vec<BatchGroupMetadataResult>, GroupNodeError> {
    parent
        .get_children_by_tag(child_tag)
        .map(|node| batch_group_result(node, is_community))
        .collect()
}

fn parse_refresh_entries(
    parent: &NodeRef<'_>,
    child_tag: &'static str,
    is_community: bool,
) -> Result<Vec<BatchGroupMetadataResult>, GroupNodeError> {
    // A list container carrying bytes or text instead of child nodes is
    // malformed, not empty: reading it as an empty roster would clean the
    // groups bit on the strength of content nobody parsed.
    if matches!(
        parent.content,
        Some(wacore_binary::NodeContentRef::Bytes(_) | wacore_binary::NodeContentRef::String(_))
    ) {
        return Err(GroupNodeError::MissingParticipating {
            container: if is_community {
                "communities"
            } else {
                "groups"
            },
            child: child_tag,
        });
    }
    let rows = collect_batch_group_rows(parent, child_tag, is_community)?;
    // A populated container with no recognized rows is malformed, not an
    // empty roster. A genuinely empty container (no children) stays empty.
    let populated = matches!(
        &parent.content,
        Some(wacore_binary::NodeContentRef::Nodes(nodes)) if !nodes.is_empty()
    );
    if populated && rows.is_empty() {
        return Err(GroupNodeError::MissingParticipating {
            container: if is_community {
                "communities"
            } else {
                "groups"
            },
            child: child_tag,
        });
    }
    Ok(rows)
}

/// IQ specification for getting slim overviews of all groups the user is
/// participating in.
///
/// Sends the overview projection ([`GroupParticipatingRequest::overview`], no
/// `<participants>` / `<description>` children) and parses each `<group>`
/// with the slim [`GroupOverviewData`] parser — participants are never
/// collected, so a malformed `<participant>` cannot fail the list.
#[derive(Debug, Clone, Default)]
pub struct GroupParticipatingOverviewIq;

impl GroupParticipatingOverviewIq {
    pub fn new() -> Self {
        Self
    }
}

impl IqSpec for GroupParticipatingOverviewIq {
    type Response = GroupParticipatingOverviewResponse;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        InfoQuery::get(
            GROUP_IQ_NAMESPACE,
            Jid::new("", Server::Group),
            Some(NodeContent::Nodes(vec![
                GroupParticipatingRequest::overview().into_node(),
            ])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        // A response can carry BOTH `<groups>` and `<communities>` (the
        // shape `participating_iqs_select_their_own_container` covers):
        // combine both containers instead of returning after the first, or
        // every parent community would be silently dropped from a list that
        // promises every group. `<communities>` entries are marked as
        // parent groups, matching the full parser's overlay.
        let mut groups = Vec::new();
        let mut seen_groups_shape = false;
        if has_participating_shape(response, "groups", "group") {
            groups
                .extend(parse_participating_overview_response(response, "groups", "group")?.groups);
            seen_groups_shape = true;
        }
        if has_participating_shape(response, "communities", "community") {
            groups.extend(parse_community_participating_overview_response(response)?.groups);
            seen_groups_shape = true;
        }
        if seen_groups_shape {
            return Ok(GroupParticipatingOverviewResponse { groups });
        }
        parse_community_participating_overview_response(response)
    }
}

/// IQ specification for getting slim overviews of all parent communities the
/// user participates in. Overview projection on the wire, slim parse locally.
#[derive(Debug, Clone, Default)]
pub struct CommunityParticipatingOverviewIq;

impl CommunityParticipatingOverviewIq {
    pub fn new() -> Self {
        Self
    }
}

impl IqSpec for CommunityParticipatingOverviewIq {
    type Response = GroupParticipatingOverviewResponse;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        InfoQuery::get(
            GROUP_IQ_NAMESPACE,
            Jid::new("", Server::Group),
            Some(NodeContent::Nodes(vec![
                GroupParticipatingRequest::overview().into_node(),
            ])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        if has_participating_shape(response, "communities", "community") {
            return parse_community_participating_overview_response(response);
        }
        let mut result = parse_participating_overview_response(response, "groups", "group")?;
        result.groups.retain(|group| group.is_parent_group);
        Ok(result)
    }
}

/// IQ specification for getting all parent groups the user participates in.
#[derive(Debug, Clone, Default)]
pub struct CommunityParticipatingIq;

impl CommunityParticipatingIq {
    pub fn new() -> Self {
        Self
    }
}

impl IqSpec for CommunityParticipatingIq {
    type Response = GroupParticipatingResponse;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        build_participating_iq()
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        if has_participating_shape(response, "communities", "community") {
            return parse_community_participating_response(response);
        }

        let mut result = parse_participating_response(response, "groups", "group")?;
        result.groups.retain(|group| group.is_parent_group);
        Ok(result)
    }
}

fn parse_community_participating_response(
    response: &NodeRef<'_>,
) -> Result<GroupParticipatingResponse, GroupNodeError> {
    let mut result = parse_participating_response(response, "communities", "community")?;
    for community in &mut result.groups {
        community.is_parent_group = true;
    }
    Ok(result)
}

fn parse_community_participating_overview_response(
    response: &NodeRef<'_>,
) -> Result<GroupParticipatingOverviewResponse, GroupNodeError> {
    let mut result = parse_participating_overview_response(response, "communities", "community")?;
    for community in &mut result.groups {
        community.is_parent_group = true;
    }
    Ok(result)
}

fn parse_participating_overview_response(
    response: &NodeRef<'_>,
    container_tag: &'static str,
    child_tag: &'static str,
) -> Result<GroupParticipatingOverviewResponse, GroupNodeError> {
    if response.tag == container_tag {
        return GroupParticipatingOverviewResponse::try_from_node_ref(response);
    }

    if let Some(container) = response.get_optional_child(container_tag) {
        return GroupParticipatingOverviewResponse::try_from_node_ref(container);
    }

    let groups = collect_children::<GroupOverviewData>(response, child_tag)?;
    if groups.is_empty() {
        return Err(GroupNodeError::MissingParticipating {
            container: container_tag,
            child: child_tag,
        });
    }
    Ok(GroupParticipatingOverviewResponse { groups })
}

fn build_participating_iq() -> InfoQuery<'static> {
    InfoQuery::get(
        GROUP_IQ_NAMESPACE,
        Jid::new("", Server::Group),
        Some(NodeContent::Nodes(vec![
            GroupParticipatingRequest::new().into_node(),
        ])),
    )
}

fn has_participating_shape(
    response: &NodeRef<'_>,
    container_tag: &'static str,
    child_tag: &'static str,
) -> bool {
    response.tag == container_tag
        || response.get_optional_child(container_tag).is_some()
        || response.get_optional_child(child_tag).is_some()
}

fn parse_participating_response(
    response: &NodeRef<'_>,
    container_tag: &'static str,
    child_tag: &'static str,
) -> Result<GroupParticipatingResponse, GroupNodeError> {
    if response.tag == container_tag {
        return GroupParticipatingResponse::try_from_node_ref(response);
    }

    if let Some(container) = response.get_optional_child(container_tag) {
        return GroupParticipatingResponse::try_from_node_ref(container);
    }

    let groups = collect_children::<GroupMetadataResponse>(response, child_tag)?;
    if groups.is_empty() {
        return Err(GroupNodeError::MissingParticipating {
            container: container_tag,
            child: child_tag,
        });
    }
    Ok(GroupParticipatingResponse { groups })
}

/// Community creation without plain-group defaults. The request builder is
/// generated from whatspec; the existing metadata and IQ error parsers are shared.
#[derive(Debug, Clone)]
pub struct CommunityCreateIq<'a> {
    subject: &'a GroupSubject,
    closed: bool,
    allow_non_admin_sub_group_creation: bool,
    create_general_chat: bool,
}

impl<'a> CommunityCreateIq<'a> {
    pub fn new(
        subject: &'a GroupSubject,
        closed: bool,
        allow_non_admin_sub_group_creation: bool,
        create_general_chat: bool,
    ) -> Self {
        Self {
            subject,
            closed,
            allow_non_admin_sub_group_creation,
            create_general_chat,
        }
    }
}

impl IqSpec for CommunityCreateIq<'_> {
    type Response = GroupMetadataResponse;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        super::community_create::build_community_create(
            super::community_create::CommunityCreateRequest {
                any_subject: self.subject.as_str(),
                has_parent_group_default_membership_approval_mode: self.closed.then_some(()),
                has_allow_non_admin_sub_group_creation: self.allow_non_admin_sub_group_creation,
                has_create_general_chat: self.create_general_chat,
            },
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let mut info = parse_create_group_response(response)?;
        if info.parent_group_jid.is_none() {
            info.is_parent_group = true;
            info.parent_membership_approval_required |= self.closed;
            info.allow_non_admin_sub_group_creation |= self.allow_non_admin_sub_group_creation;
        }
        Ok(info)
    }
}

fn parse_create_group_response(
    response: &NodeRef<'_>,
) -> Result<GroupMetadataResponse, GroupNodeError> {
    let group_node = response
        .get_optional_child("group")
        .or_else(|| response.get_optional_child("community"))
        .ok_or(GroupNodeError::MissingCreateResult)?;
    GroupMetadataResponse::try_from_node_ref(group_node)
}

/// IQ specification for creating a new group.
#[derive(Debug, Clone)]
pub struct GroupCreateIq {
    pub options: GroupCreateOptions,
}

impl GroupCreateIq {
    pub fn new(options: GroupCreateOptions) -> Self {
        Self { options }
    }
}

impl IqSpec for GroupCreateIq {
    // Server's `<create>` reply carries the full `<group>` node, so callers
    // can skip a follow-up `fetch_metadata` IQ. Mirrors WA Web's CreateJob.
    type Response = GroupMetadataResponse;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        InfoQuery::set(
            GROUP_IQ_NAMESPACE,
            Jid::new("", Server::Group),
            Some(NodeContent::Nodes(vec![build_create_group_node(
                &self.options,
            )])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let mut info = parse_create_group_response(response)?;

        // Server may omit `<parent>` from a community-create reply; overlay
        // request flags so metadata hierarchy classifies without a follow-up query.
        // A `linked_parent` (in request or response) means this is a subgroup,
        // so don't promote it to parent even if `is_parent` was requested.
        let is_linked_subgroup =
            info.parent_group_jid.is_some() || self.options.linked_parent.is_some();
        if self.options.is_parent && !is_linked_subgroup {
            info.is_parent_group = true;
            info.parent_membership_approval_required |= self.options.closed;
            info.allow_non_admin_sub_group_creation |=
                self.options.allow_non_admin_sub_group_creation;
        }
        info.is_hidden_group |= self.options.hidden_group;

        Ok(info)
    }
}

// ---------------------------------------------------------------------------
// Group Management IQ Specs
// ---------------------------------------------------------------------------

/// V4 invite token returned in `<participant error="403">` when privacy
/// blocks a direct add; lets callers fall back to a `GroupInviteMessage`.
/// Wire: `<add_request code="..." expiration="N"/>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddRequestInfo {
    pub code: String,
    pub expiration: u64,
}

/// Response for participant change operations. Success: `error` is None;
/// `type` is often omitted by the server. On `error == "403"` the
/// `<add_request>` child (`add_request` field) carries the V4 invite token.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ParticipantChangeResponse {
    pub jid: Jid,
    pub status: Option<String>,
    pub error: Option<String>,
    pub phone_number: Option<Jid>,
    pub username: Option<String>,
    pub add_request: Option<AddRequestInfo>,
}

impl ParticipantChangeResponse {
    pub fn is_ok(&self) -> bool {
        self.error.is_none()
    }
}

impl ProtocolNode for ParticipantChangeResponse {
    type Error = GroupNodeError;

    fn tag(&self) -> &'static str {
        "participant"
    }

    fn into_node(self) -> ::wacore_binary::node::Node {
        let mut builder =
            ::wacore_binary::builder::NodeBuilder::new("participant").attr("jid", &self.jid);
        if let Some(s) = self.status {
            builder = builder.attr("type", s);
        }
        if let Some(e) = self.error {
            builder = builder.attr("error", e);
        }
        if let Some(ref pn) = self.phone_number {
            builder = builder.attr("phone_number", pn);
        }
        if let Some(u) = self.username {
            builder = builder.attr("username", u);
        }
        if let Some(ar) = self.add_request {
            builder = builder.children([::wacore_binary::builder::NodeBuilder::new("add_request")
                .attr("code", ar.code)
                .attr("expiration", ar.expiration)
                .build()]);
        }
        builder.build()
    }

    fn try_from_node_ref(node: &::wacore_binary::node::NodeRef<'_>) -> Result<Self, Self::Error> {
        if node.tag != "participant" {
            return Err(GroupNodeError::UnexpectedTag {
                expected: "participant",
                actual: node.tag.to_string(),
            });
        }
        let mut attrs = node.attrs();
        let jid = attrs
            .optional_jid("jid")
            .ok_or(GroupNodeError::MissingParticipantJid)?;
        let status = attrs.optional_string("type").map(|c| c.into_owned());
        let error = attrs.optional_string("error").map(|c| c.into_owned());
        let phone_number = attrs.optional_jid("phone_number");
        let username = attrs.optional_string("username").map(|c| c.into_owned());

        // Absent → None. Present but malformed → hard error so a server-side
        // drop of the V4 invite token doesn't silently disappear.
        let add_request = node
            .get_optional_child("add_request")
            .map(|n| -> Result<AddRequestInfo, GroupNodeError> {
                let mut a = n.attrs();
                let code = a
                    .optional_string("code")
                    .ok_or(GroupNodeError::MissingAddRequestAttribute("code"))?
                    .into_owned();
                let expiration = a
                    .optional_string("expiration")
                    .ok_or(GroupNodeError::MissingAddRequestAttribute("expiration"))?
                    .parse::<u64>()
                    .map_err(GroupNodeError::InvalidAddRequestExpiration)?;
                Ok(AddRequestInfo { code, expiration })
            })
            .transpose()?;

        Ok(Self {
            jid,
            status,
            error,
            phone_number,
            username,
            add_request,
        })
    }
}

/// IQ specification for setting a group's subject.
///
/// Wire format:
/// ```xml
/// <iq type="set" xmlns="w:g2" to="{group_jid}">
///   <subject>{text}</subject>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct SetGroupSubjectIq {
    pub group_jid: Jid,
    pub subject: GroupSubject,
}

impl SetGroupSubjectIq {
    pub fn new(group_jid: &Jid, subject: GroupSubject) -> Self {
        Self {
            group_jid: group_jid.clone(),
            subject,
        }
    }
}

impl IqSpec for SetGroupSubjectIq {
    type Response = ();
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        super::pilots::build_set_subject(super::pilots::SetSubjectRequest {
            iq_to: &self.group_jid,
            subject_element_value: self.subject.as_str(),
        })
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        match super::pilots::parse_set_subject_payload(response) {
            super::pilots::SetSubjectSuccess::Success => Ok(()),
        }
    }

    fn uses_contextual_response(&self) -> bool {
        true
    }

    fn handles_iq_errors(&self) -> bool {
        true
    }

    fn parse_response_with_context(
        &self,
        response: &NodeRef<'_>,
        request: &NodeRef<'_>,
    ) -> Result<Self::Response, Self::Error> {
        use super::contextual::w_g2::{MakeSetSubjectRequestResponse, MakeSetSubjectRequestSpec};
        match MakeSetSubjectRequestSpec::parse_sent_response(response, request)? {
            MakeSetSubjectRequestResponse::Success(_) => Ok(()),
            _ => Err(super::spec::contextual_rejection(response).into()),
        }
    }
}

/// IQ specification for setting a group's description.
///
/// Wire format:
/// ```xml
/// <iq type="set" xmlns="w:g2" to="{group_jid}">
///   <description id="{new_id}" prev="{prev_id}"><body>{text}</body></description>
/// </iq>
/// ```
///
/// - `id`: random 8-char hex, generated automatically.
/// - `prev`: the current description ID (from group metadata), used for conflict detection.
/// - To delete the description, pass `None` as the description.
#[derive(Debug, Clone)]
pub struct SetGroupDescriptionIq {
    pub group_jid: Jid,
    pub description: Option<GroupDescription>,
    /// New description ID (random 8-char hex).
    pub id: String,
    /// Previous description ID from group metadata, for conflict detection.
    pub prev: Option<String>,
}

impl SetGroupDescriptionIq {
    pub fn new(group_jid: &Jid, description: Option<GroupDescription>, prev: Option<&str>) -> Self {
        let id = generate_description_id();
        Self {
            group_jid: group_jid.clone(),
            description,
            id,
            // Owned because build_iq runs after the spec is moved into execute().
            prev: prev.map(str::to_string),
        }
    }
}

impl IqSpec for SetGroupDescriptionIq {
    type Response = ();
    type Error = std::convert::Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        let desc_node = if let Some(ref desc) = self.description {
            let mut builder = NodeBuilder::new("description").attr("id", &self.id);
            if let Some(ref prev) = self.prev {
                builder = builder.attr("prev", prev);
            }
            builder
                .children([NodeBuilder::new("body")
                    .string_content(desc.as_str())
                    .build()])
                .build()
        } else {
            let mut builder = NodeBuilder::new("description")
                .attr("id", &self.id)
                .attr("delete", "true");
            if let Some(ref prev) = self.prev {
                builder = builder.attr("prev", prev);
            }
            builder.build()
        };

        InfoQuery::set_ref(
            GROUP_IQ_NAMESPACE,
            &self.group_jid,
            Some(NodeContent::Nodes(vec![desc_node])),
        )
    }

    fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        Ok(())
    }
}

/// IQ specification for leaving a group.
///
/// Wire format:
/// ```xml
/// <iq type="set" xmlns="w:g2" to="g.us">
///   <leave><group id="{group_jid}"/></leave>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct LeaveGroupIq {
    pub group_jid: Jid,
}

impl LeaveGroupIq {
    pub fn new(group_jid: &Jid) -> Self {
        Self {
            group_jid: group_jid.clone(),
        }
    }
}

impl IqSpec for LeaveGroupIq {
    type Response = ();
    type Error = std::convert::Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        let group_node = NodeBuilder::new("group")
            .attr("id", &self.group_jid)
            .build();
        let leave_node = NodeBuilder::new("leave").children([group_node]).build();

        InfoQuery::set(
            GROUP_IQ_NAMESPACE,
            Jid::new("", Server::Group),
            Some(NodeContent::Nodes(vec![leave_node])),
        )
    }

    fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        Ok(())
    }
}

/// Outlined body for `define_group_participant_iq!` impls, so the generated
/// types share one instantiation instead of each duplicating it.
fn build_participant_action_iq(
    group_jid: &Jid,
    action: &'static str,
    participants: &[Jid],
    include_linked_groups: bool,
) -> InfoQuery<'static> {
    let children: Vec<Node> = participants
        .iter()
        .map(|jid| NodeBuilder::new("participant").attr("jid", jid).build())
        .collect();

    let mut action_node = NodeBuilder::new(action);
    if include_linked_groups {
        action_node = action_node.attr("linked_groups", "true");
    }
    let action_node = action_node.children(children).build();

    InfoQuery::set_ref(
        GROUP_IQ_NAMESPACE,
        group_jid,
        Some(NodeContent::Nodes(vec![action_node])),
    )
}

/// Macro to generate group participant IQ specs that share the same structure:
/// a `set` IQ to `{group_jid}` with `<{action}><participant jid="..."/>...</{action}>`.
macro_rules! define_group_participant_iq {
    (
        $(#[$meta:meta])*
        $name:ident, action = $action:literal, response = Vec<ParticipantChangeResponse>
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone)]
        pub struct $name {
            pub group_jid: Jid,
            pub participants: Vec<Jid>,
        }

        impl $name {
            pub fn new(group_jid: &Jid, participants: &[Jid]) -> Self {
                Self {
                    group_jid: group_jid.clone(),
                    participants: participants.to_vec(),
                }
            }
        }

        impl IqSpec for $name {
            type Response = Vec<ParticipantChangeResponse>;
            type Error = GroupNodeError;

            fn build_iq(&self) -> InfoQuery<'static> {
                build_participant_action_iq(&self.group_jid, $action, &self.participants, false)
            }

            fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
                let action_node = required_child(response, $action)?;
                collect_children::<ParticipantChangeResponse>(action_node, "participant")
            }
        }
    };
    (
        $(#[$meta:meta])*
        $name:ident, action = $action:literal, response = ()
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone)]
        pub struct $name {
            pub group_jid: Jid,
            pub participants: Vec<Jid>,
        }

        impl $name {
            pub fn new(group_jid: &Jid, participants: &[Jid]) -> Self {
                Self {
                    group_jid: group_jid.clone(),
                    participants: participants.to_vec(),
                }
            }
        }

        impl IqSpec for $name {
            type Response = ();
            type Error = std::convert::Infallible;

            fn build_iq(&self) -> InfoQuery<'static> {
                build_participant_action_iq(&self.group_jid, $action, &self.participants, false)
            }

            fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
                Ok(())
            }
        }
    };
}

/// IQ specification for adding participants to a group, with optional
/// per-participant privacy tokens.
#[derive(Debug, Clone)]
pub struct AddParticipantsIq {
    pub group_jid: Jid,
    pub participants: Vec<GroupParticipantOptions>,
}

impl AddParticipantsIq {
    /// Create from plain JIDs (no privacy tokens). Backwards compatible.
    pub fn new(group_jid: &Jid, participants: &[Jid]) -> Self {
        Self {
            group_jid: group_jid.clone(),
            participants: participants
                .iter()
                .map(|jid| GroupParticipantOptions::new(jid.clone()))
                .collect(),
        }
    }

    /// Create with full participant options (JID + optional phone_number + optional privacy token).
    pub fn with_options(group_jid: &Jid, participants: Vec<GroupParticipantOptions>) -> Self {
        Self {
            group_jid: group_jid.clone(),
            participants,
        }
    }
}

impl IqSpec for AddParticipantsIq {
    type Response = Vec<ParticipantChangeResponse>;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        let children: Vec<Node> = self
            .participants
            .iter()
            .map(|p| {
                let mut attrs = vec![("jid", p.jid.to_string())];
                // phone_number is only meaningful for LID JIDs
                if p.jid.is_lid()
                    && let Some(pn) = &p.phone_number
                {
                    attrs.push(("phone_number", pn.to_string()));
                }
                if let Some(privacy_bytes) = &p.privacy {
                    NodeBuilder::new("participant")
                        .attrs(attrs)
                        .children([NodeBuilder::new("privacy")
                            .string_content(hex::encode(privacy_bytes))
                            .build()])
                        .build()
                } else {
                    NodeBuilder::new("participant").attrs(attrs).build()
                }
            })
            .collect();

        let action_node = NodeBuilder::new("add").children(children).build();

        InfoQuery::set_ref(
            GROUP_IQ_NAMESPACE,
            &self.group_jid,
            Some(NodeContent::Nodes(vec![action_node])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let action_node = required_child(response, "add")?;
        collect_children::<ParticipantChangeResponse>(action_node, "participant")
    }
}

define_group_participant_iq!(
    /// IQ specification for removing participants from a group.
    ///
    /// Wire format:
    /// ```xml
    /// <iq type="set" xmlns="w:g2" to="{group_jid}">
    ///   <remove><participant jid="{user_jid}"/></remove>
    /// </iq>
    /// ```
    RemoveParticipantsIq, action = "remove", response = Vec<ParticipantChangeResponse>
);

/// IQ specification for removing participants from a parent group and all of
/// its linked groups in the same server operation.
#[derive(Debug, Clone)]
pub struct RemoveParticipantsIncludingLinkedGroupsIq {
    pub group_jid: Jid,
    pub participants: Vec<Jid>,
}

impl RemoveParticipantsIncludingLinkedGroupsIq {
    pub fn new(group_jid: &Jid, participants: &[Jid]) -> Self {
        Self {
            group_jid: group_jid.clone(),
            participants: participants.to_vec(),
        }
    }
}

impl IqSpec for RemoveParticipantsIncludingLinkedGroupsIq {
    type Response = Vec<ParticipantChangeResponse>;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        build_participant_action_iq(&self.group_jid, "remove", &self.participants, true)
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let action_node = required_child(response, "remove")?;
        collect_children::<ParticipantChangeResponse>(action_node, "participant")
    }
}

define_group_participant_iq!(
    /// IQ specification for promoting participants to admin.
    ///
    /// Wire format:
    /// ```xml
    /// <iq type="set" xmlns="w:g2" to="{group_jid}">
    ///   <promote><participant jid="{user_jid}"/></promote>
    /// </iq>
    /// ```
    PromoteParticipantsIq, action = "promote", response = Vec<ParticipantChangeResponse>
);

define_group_participant_iq!(
    /// IQ specification for demoting participants from admin.
    ///
    /// Wire format:
    /// ```xml
    /// <iq type="set" xmlns="w:g2" to="{group_jid}">
    ///   <demote><participant jid="{user_jid}"/></demote>
    /// </iq>
    /// ```
    DemoteParticipantsIq, action = "demote", response = Vec<ParticipantChangeResponse>
);

/// IQ specification for getting (or resetting) a group's invite link.
///
/// - `reset: false` (GET) fetches the existing link.
/// - `reset: true` (SET) revokes the old link and generates a new one.
///
/// Response: `<invite code="XXXX"/>`
#[derive(Debug, Clone)]
pub struct GetGroupInviteLinkIq {
    pub group_jid: Jid,
    pub reset: bool,
}

impl GetGroupInviteLinkIq {
    pub fn new(group_jid: &Jid, reset: bool) -> Self {
        Self {
            group_jid: group_jid.clone(),
            reset,
        }
    }
}

impl IqSpec for GetGroupInviteLinkIq {
    type Response = String;
    type Error = crate::iq::node::IqParseError;

    fn build_iq(&self) -> InfoQuery<'static> {
        let content = Some(NodeContent::Nodes(vec![NodeBuilder::new("invite").build()]));
        if self.reset {
            InfoQuery::set_ref(GROUP_IQ_NAMESPACE, &self.group_jid, content)
        } else {
            InfoQuery::get_ref(GROUP_IQ_NAMESPACE, &self.group_jid, content)
        }
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let invite_node = required_child(response, "invite")?;
        let code = required_attr(invite_node, "code")?;
        Ok(format!("https://chat.whatsapp.com/{code}"))
    }
}

// ---------------------------------------------------------------------------
// Group property setters (SetProperty RPC)
// ---------------------------------------------------------------------------

/// IQ specification for locking or unlocking a group (only admins can change group info).
///
/// Wire format:
///  - Lock group:
/// ```xml
/// <iq type="set" xmlns="w:g2" to="{group_jid}">
///   <locked/>
/// </iq>
/// ```
///  - Unlock group:
/// ```xml
/// <iq type="set" xmlns="w:g2" to="{group_jid}">
///   <unlocked/>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct SetGroupLockedIq {
    pub group_jid: Jid,
    pub locked: bool,
}

impl SetGroupLockedIq {
    pub fn lock(group_jid: &Jid) -> Self {
        Self {
            group_jid: group_jid.clone(),
            locked: true,
        }
    }

    pub fn unlock(group_jid: &Jid) -> Self {
        Self {
            group_jid: group_jid.clone(),
            locked: false,
        }
    }
}

impl IqSpec for SetGroupLockedIq {
    type Response = ();
    type Error = std::convert::Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        build_property_toggle_iq(
            &self.group_jid,
            if self.locked { "locked" } else { "unlocked" },
        )
    }

    fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        Ok(())
    }
}

/// IQ specification for setting announcement mode (only admins can send messages).
///
/// Wire format:
/// ```xml
/// <iq type="set" xmlns="w:g2" to="{group_jid}">
///   <announcement/>
///   <!-- or -->
///   <not_announcement/>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct SetGroupAnnouncementIq {
    pub group_jid: Jid,
    pub announce: bool,
}

impl SetGroupAnnouncementIq {
    pub fn announce(group_jid: &Jid) -> Self {
        Self {
            group_jid: group_jid.clone(),
            announce: true,
        }
    }

    pub fn unannounce(group_jid: &Jid) -> Self {
        Self {
            group_jid: group_jid.clone(),
            announce: false,
        }
    }
}

impl IqSpec for SetGroupAnnouncementIq {
    type Response = ();
    type Error = std::convert::Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        build_property_toggle_iq(
            &self.group_jid,
            if self.announce {
                "announcement"
            } else {
                "not_announcement"
            },
        )
    }

    fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        Ok(())
    }
}

/// IQ specification for setting ephemeral (disappearing) messages on a group.
///
/// Wire format:
/// ```xml
/// <iq type="set" xmlns="w:g2" to="{group_jid}">
///   <ephemeral expiration="86400"/>
///   <!-- or to disable: -->
///   <not_ephemeral/>
/// </iq>
/// ```
///
/// Common expiration values (seconds):
///
/// - 86400 (24 hours)
/// - 604800 (7 days)
/// - 7776000 (90 days)
/// - 0 or `not_ephemeral` to disable
#[derive(Debug, Clone)]
pub struct SetGroupEphemeralIq {
    pub group_jid: Jid,
    /// Expiration in seconds. `None` means disable.
    pub expiration: Option<NonZeroU32>,
    /// `trigger` attr on `<ephemeral>` (0..=[`EPHEMERAL_TRIGGER_MAX`]);
    /// identifies the disappearing-mode source. `None` omits the attr.
    pub trigger: Option<u32>,
}

impl SetGroupEphemeralIq {
    /// Enable ephemeral messages with the given expiration in seconds.
    pub fn enable(group_jid: &Jid, expiration: NonZeroU32) -> Self {
        Self {
            group_jid: group_jid.clone(),
            expiration: Some(expiration),
            trigger: None,
        }
    }

    /// Enable ephemeral messages with an explicit `trigger`.
    ///
    /// # Panics
    /// If `trigger > EPHEMERAL_TRIGGER_MAX`.
    pub fn enable_with_trigger(group_jid: &Jid, expiration: NonZeroU32, trigger: u32) -> Self {
        assert!(
            trigger <= EPHEMERAL_TRIGGER_MAX,
            "ephemeral trigger must be in 0..={EPHEMERAL_TRIGGER_MAX}, got {trigger}"
        );
        Self {
            group_jid: group_jid.clone(),
            expiration: Some(expiration),
            trigger: Some(trigger),
        }
    }

    /// Disable ephemeral messages.
    pub fn disable(group_jid: &Jid) -> Self {
        Self {
            group_jid: group_jid.clone(),
            expiration: None,
            trigger: None,
        }
    }
}

impl IqSpec for SetGroupEphemeralIq {
    type Response = ();
    type Error = std::convert::Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        let node = match self.expiration {
            Some(exp) => {
                let mut b = NodeBuilder::new("ephemeral").attr("expiration", exp.get());
                // Skip out-of-range triggers instead of emitting them; the
                // constructor asserts on misuse, this is the defence-in-depth
                // path for direct field assignment.
                if let Some(trigger) = self.trigger
                    && trigger <= EPHEMERAL_TRIGGER_MAX
                {
                    b = b.attr("trigger", trigger);
                }
                b.build()
            }
            None => NodeBuilder::new("not_ephemeral").build(),
        };
        InfoQuery::set_ref(
            GROUP_IQ_NAMESPACE,
            &self.group_jid,
            Some(NodeContent::Nodes(vec![node])),
        )
    }

    fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        Ok(())
    }
}

/// IQ specification for setting the membership approval mode on a group.
///
/// When enabled, new members must be approved by an admin before joining.
///
/// Wire format:
/// ```xml
/// <iq type="set" xmlns="w:g2" to="{group_jid}">
///   <membership_approval_mode>
///     <group_join state="on"/>
///   </membership_approval_mode>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct SetGroupMembershipApprovalIq {
    pub group_jid: Jid,
    pub mode: MembershipApprovalMode,
}

impl SetGroupMembershipApprovalIq {
    pub fn new(group_jid: &Jid, mode: MembershipApprovalMode) -> Self {
        Self {
            group_jid: group_jid.clone(),
            mode,
        }
    }
}

impl IqSpec for SetGroupMembershipApprovalIq {
    type Response = ();
    type Error = std::convert::Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        let node = NodeBuilder::new("membership_approval_mode")
            .children([NodeBuilder::new("group_join")
                .attr("state", self.mode.as_str())
                .build()])
            .build();
        InfoQuery::set_ref(
            GROUP_IQ_NAMESPACE,
            &self.group_jid,
            Some(NodeContent::Nodes(vec![node])),
        )
    }

    fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        Ok(())
    }
}

fn validate_group_target(jid: &Jid) -> Result<(), GroupNodeError> {
    if !jid.is_group() || jid.user.is_empty() || jid.device != 0 {
        return Err(GroupNodeError::InvalidGroupTarget);
    }
    Ok(())
}

/// Outlined body for `define_group_property_toggle_iq!` impls, so the generated
/// types share one instantiation instead of each duplicating it.
fn build_property_toggle_iq(group_jid: &Jid, tag: &'static str) -> InfoQuery<'static> {
    InfoQuery::set_ref(
        GROUP_IQ_NAMESPACE,
        group_jid,
        Some(NodeContent::Nodes(vec![NodeBuilder::new(tag).build()])),
    )
}

/// Macro for boolean group property toggle IQs (on_tag / off_tag pattern).
macro_rules! define_group_property_toggle_iq {
    (
        $(#[$meta:meta])*
        $name:ident, on_tag = $on:literal, off_tag = $off:literal
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone)]
        pub struct $name {
            group_jid: Jid,
            enabled: bool,
        }

        impl $name {
            pub fn new(group_jid: &Jid, enabled: bool) -> Result<Self, GroupNodeError> {
                validate_group_target(group_jid)?;
                Ok(Self {
                    group_jid: group_jid.clone(),
                    enabled,
                })
            }
        }

        impl IqSpec for $name {
            type Response = ();
            type Error = GroupNodeError;

            fn build_iq(&self) -> InfoQuery<'static> {
                build_property_toggle_iq(&self.group_jid, if self.enabled { $on } else { $off })
            }

            fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
                Ok(())
            }
        }
    };
}

define_group_property_toggle_iq!(
    /// Set whether frequently-forwarded messages are restricted in the group.
    SetNoFrequentlyForwardedIq,
    on_tag = "no_frequently_forwarded",
    off_tag = "frequently_forwarded_ok"
);

define_group_property_toggle_iq!(
    /// Set whether admin reports are allowed in the group.
    SetAllowAdminReportsIq,
    on_tag = "allow_admin_reports",
    off_tag = "not_allow_admin_reports"
);

define_group_property_toggle_iq!(
    /// Enable or disable group history sharing.
    SetGroupHistoryIq,
    on_tag = "group_history",
    off_tag = "no_group_history"
);

// ---------------------------------------------------------------------------
// Community IQ Specs
// ---------------------------------------------------------------------------

define_group_property_toggle_iq!(
    /// Allow or disallow subgroup suggestions from community members.
    SetAllowSubgroupSuggestionsIq,
    on_tag = "allow_non_admin_sub_group_creation",
    off_tag = "not_allow_non_admin_sub_group_creation"
);

/// Leave a community and its linked groups as a member (WAWebGroupExitJob).
#[derive(Debug, Clone)]
pub struct LeaveCommunityIq {
    parent: Jid,
}

impl LeaveCommunityIq {
    pub fn new(parent: &Jid) -> Result<Self, GroupNodeError> {
        validate_group_target(parent)?;
        Ok(Self {
            parent: parent.clone(),
        })
    }
}

impl IqSpec for LeaveCommunityIq {
    // A successful IQ can still carry a per-community refusal.
    type Response = u32;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        let linked = NodeBuilder::new("linked_groups")
            .attr("parent_group_jid", &self.parent)
            .build();
        let leave = NodeBuilder::new("leave").children([linked]).build();
        InfoQuery::set(
            GROUP_IQ_NAMESPACE,
            Jid::new("", Server::Group),
            Some(NodeContent::Nodes(vec![leave])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<u32, GroupNodeError> {
        let leave = required_child(response, "leave")?;
        let result = leave
            .children()
            .unwrap_or_default()
            .iter()
            .find(|row| row.attrs().optional_jid("parent_group_jid").as_ref() == Some(&self.parent))
            .ok_or(GroupNodeError::InvalidCommunityLeaveResult)?;
        match result.attrs().optional_string("error") {
            None => Ok(200),
            Some(code) => code
                .parse()
                .map_err(|_| GroupNodeError::InvalidCommunityLeaveResult),
        }
    }
}

/// Response for a single group in a link/unlink operation.
///
/// Parsed by hand in the link/unlink specs. Each row reports its own outcome,
/// so an `error` attribute that does not parse as `u32` reads as `None` on
/// that row instead of discarding every other result with it.
#[derive(Debug, Clone)]
pub struct LinkedGroupResult {
    pub jid: Jid,
    /// Error code if the operation failed for this group (e.g. 406 = community full).
    pub error: Option<u32>,
}

/// A group and its visibility when it is linked to a community.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSubgroup {
    pub jid: Jid,
    /// Emit `<hidden_group/>` inside this group's link node.
    pub hidden_group: bool,
}

impl LinkSubgroup {
    /// Create a visible link entry.
    pub fn visible(jid: Jid) -> Self {
        Self {
            jid,
            hidden_group: false,
        }
    }

    /// Create a hidden link entry.
    pub fn hidden(jid: Jid) -> Self {
        Self {
            jid,
            hidden_group: true,
        }
    }
}

/// Response from linking subgroups to a community.
#[derive(Debug, Clone)]
pub struct LinkSubgroupsResponse {
    pub groups: Vec<LinkedGroupResult>,
}

/// Response from unlinking subgroups from a community.
#[derive(Debug, Clone)]
pub struct UnlinkSubgroupsResponse {
    pub groups: Vec<LinkedGroupResult>,
}

/// IQ specification for linking subgroups to a community parent group.
///
/// Wire format:
/// ```xml
/// <iq type="set" xmlns="w:g2" to="{parent_jid}">
///   <links>
///     <link link_type="sub_group">
///       <group jid="{subgroup_jid}"/>
///     </link>
///   </links>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct LinkSubgroupsIq {
    pub parent_jid: Jid,
    pub groups: Vec<LinkSubgroup>,
}

impl LinkSubgroupsIq {
    /// Build a visible-only link request for backwards compatibility.
    pub fn new(parent_jid: &Jid, subgroup_jids: &[Jid]) -> Self {
        Self::new_with_groups(
            parent_jid,
            &subgroup_jids
                .iter()
                .cloned()
                .map(LinkSubgroup::visible)
                .collect::<Vec<_>>(),
        )
    }

    /// Build a link request with per-group visibility.
    pub fn new_with_groups(parent_jid: &Jid, groups: &[LinkSubgroup]) -> Self {
        Self {
            parent_jid: parent_jid.clone(),
            groups: groups.to_vec(),
        }
    }
}

impl IqSpec for LinkSubgroupsIq {
    type Response = LinkSubgroupsResponse;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        let group_nodes: Vec<Node> = self
            .groups
            .iter()
            .map(|group| {
                let mut builder = NodeBuilder::new("group").attr("jid", &group.jid);
                if group.hidden_group {
                    builder = builder.children([NodeBuilder::new("hidden_group").build()]);
                }
                builder.build()
            })
            .collect();

        let link_node = NodeBuilder::new("link")
            .attr("link_type", "sub_group")
            .children(group_nodes)
            .build();

        let links_node = NodeBuilder::new("links").children([link_node]).build();

        InfoQuery::set_ref(
            GROUP_IQ_NAMESPACE,
            &self.parent_jid,
            Some(NodeContent::Nodes(vec![links_node])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let links_node = required_child(response, "links")?;
        let link_node = required_child(links_node, "link")?;

        let mut groups = Vec::new();
        for child in link_node.get_children_by_tag("group") {
            let jid_str = required_attr(child, "jid")?;
            let jid: Jid = jid_str.parse()?;
            let error = child
                .attrs()
                .optional_string("error")
                .and_then(|s| s.parse::<u32>().ok());
            groups.push(LinkedGroupResult { jid, error });
        }

        Ok(LinkSubgroupsResponse { groups })
    }
}

/// IQ specification for unlinking subgroups from a community parent group.
///
/// Wire format:
/// ```xml
/// <iq type="set" xmlns="w:g2" to="{parent_jid}">
///   <unlink unlink_type="sub_group">
///     <group jid="{subgroup_jid}"/>
///   </unlink>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct UnlinkSubgroupsIq {
    pub parent_jid: Jid,
    pub subgroup_jids: Vec<Jid>,
    pub remove_orphan_members: bool,
}

impl UnlinkSubgroupsIq {
    pub fn new(parent_jid: &Jid, subgroup_jids: &[Jid], remove_orphan_members: bool) -> Self {
        Self {
            parent_jid: parent_jid.clone(),
            subgroup_jids: subgroup_jids.to_vec(),
            remove_orphan_members,
        }
    }
}

impl IqSpec for UnlinkSubgroupsIq {
    type Response = UnlinkSubgroupsResponse;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        let group_nodes: Vec<Node> = self
            .subgroup_jids
            .iter()
            .map(|jid| {
                let mut builder = NodeBuilder::new("group").attr("jid", jid);
                if self.remove_orphan_members {
                    builder = builder.attr("remove_orphaned_members", "true");
                }
                builder.build()
            })
            .collect();

        let unlink_node = NodeBuilder::new("unlink")
            .attr("unlink_type", "sub_group")
            .children(group_nodes)
            .build();

        InfoQuery::set_ref(
            GROUP_IQ_NAMESPACE,
            &self.parent_jid,
            Some(NodeContent::Nodes(vec![unlink_node])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let unlink_node = required_child(response, "unlink")?;

        let mut groups = Vec::new();
        for child in unlink_node.get_children_by_tag("group") {
            let jid_str = required_attr(child, "jid")?;
            let jid: Jid = jid_str.parse()?;
            let error = child
                .attrs()
                .optional_string("error")
                .and_then(|s| s.parse::<u32>().ok());
            groups.push(LinkedGroupResult { jid, error });
        }

        Ok(UnlinkSubgroupsResponse { groups })
    }
}

/// IQ specification for deleting (deactivating) a community.
///
/// Wire format:
/// ```xml
/// <iq type="set" xmlns="w:g2" to="{parent_jid}">
///   <delete_parent/>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct DeleteCommunityIq {
    pub parent_jid: Jid,
}

impl DeleteCommunityIq {
    pub fn new(parent_jid: &Jid) -> Self {
        Self {
            parent_jid: parent_jid.clone(),
        }
    }
}

impl IqSpec for DeleteCommunityIq {
    type Response = ();
    type Error = std::convert::Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        InfoQuery::set_ref(
            GROUP_IQ_NAMESPACE,
            &self.parent_jid,
            Some(NodeContent::Nodes(vec![
                NodeBuilder::new("delete_parent").build(),
            ])),
        )
    }

    fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        Ok(())
    }
}

/// IQ specification for querying a linked subgroup's info from the parent community.
///
/// Wire format:
/// ```xml
/// <iq type="get" xmlns="w:g2" to="{parent_jid}">
///   <query_linked type="sub_group" jid="{subgroup_jid}"/>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct QueryLinkedGroupIq {
    pub parent_jid: Jid,
    pub subgroup_jid: Jid,
}

impl QueryLinkedGroupIq {
    pub fn new(parent_jid: &Jid, subgroup_jid: &Jid) -> Self {
        Self {
            parent_jid: parent_jid.clone(),
            subgroup_jid: subgroup_jid.clone(),
        }
    }
}

impl IqSpec for QueryLinkedGroupIq {
    type Response = GroupMetadataResponse;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        let query_node = NodeBuilder::new("query_linked")
            .attr("type", "sub_group")
            .attr("jid", &self.subgroup_jid)
            .build();

        InfoQuery::get_ref(
            GROUP_IQ_NAMESPACE,
            &self.parent_jid,
            Some(NodeContent::Nodes(vec![query_node])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let linked_node = required_child(response, "linked_group")?;
        let group_node = required_child(linked_node, "group")?;
        GroupMetadataResponse::try_from_node_ref(group_node)
    }
}

/// IQ specification for joining a linked subgroup via the parent community.
///
/// Wire format:
/// ```xml
/// <iq type="set" xmlns="w:g2" to="{parent_jid}">
///   <join_linked_group jid="{subgroup_jid}"/>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct JoinLinkedGroupIq {
    pub parent_jid: Jid,
    pub subgroup_jid: Jid,
}

impl JoinLinkedGroupIq {
    pub fn new(parent_jid: &Jid, subgroup_jid: &Jid) -> Self {
        Self {
            parent_jid: parent_jid.clone(),
            subgroup_jid: subgroup_jid.clone(),
        }
    }
}

/// The linked group to join within a community.
#[derive(Debug, Clone, Copy, PartialEq, Eq, WireEnum)]
pub enum LinkedGroupJoinKind {
    /// An ordinary subgroup.
    #[wire = "sub_group"]
    Regular,
    /// The community's default announcement group.
    #[wire = "default_sub_group"]
    Announcement,
}

/// A linked group join with the explicit type sent by WAWebGroupJoinSubgroupJob.
#[derive(Debug, Clone)]
pub struct TypedJoinLinkedGroupIq {
    join: JoinLinkedGroupIq,
    kind: LinkedGroupJoinKind,
}

impl JoinLinkedGroupIq {
    fn build_join_iq(&self, kind: Option<LinkedGroupJoinKind>) -> InfoQuery<'static> {
        let mut node = NodeBuilder::new("join_linked_group").attr("jid", &self.subgroup_jid);
        if let Some(kind) = kind {
            node = node.attr("type", kind.as_str());
        }
        InfoQuery::set_ref(
            GROUP_IQ_NAMESPACE,
            &self.parent_jid,
            Some(NodeContent::Nodes(vec![node.build()])),
        )
    }

    /// Select the subgroup type explicitly without changing legacy untyped joins.
    pub fn with_kind(
        self,
        kind: LinkedGroupJoinKind,
    ) -> Result<TypedJoinLinkedGroupIq, GroupNodeError> {
        validate_group_target(&self.parent_jid)?;
        validate_group_target(&self.subgroup_jid)?;
        Ok(TypedJoinLinkedGroupIq { join: self, kind })
    }
}

impl IqSpec for TypedJoinLinkedGroupIq {
    type Response = JoinGroupResult;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        self.join.build_join_iq(Some(self.kind))
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        self.join.parse_response(response)
    }

    fn uses_contextual_response(&self) -> bool {
        true
    }

    fn handles_iq_errors(&self) -> bool {
        true
    }

    fn parse_response_with_context(
        &self,
        response: &NodeRef<'_>,
        request: &NodeRef<'_>,
    ) -> Result<Self::Response, Self::Error> {
        self.join.parse_response_with_context(response, request)
    }
}

impl IqSpec for JoinLinkedGroupIq {
    type Response = JoinGroupResult;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        self.build_join_iq(None)
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        // Bare joins the request's own subgroup (same shape pair as the V4
        // accept — see the generated shapes).
        if response.content.is_none() {
            return Ok(JoinGroupResult::Joined(self.subgroup_jid.clone()));
        }
        // Compatibility allowance, not a bundle shape: some servers answer
        // with the query-shaped `<linked_group><group id/></linked_group>`
        // metadata instead of the bare result. It carries a real group
        // identity (the same `id` the query parser reads), so joining it
        // cannot misreport a non-joined state — but only as the complete
        // shape: siblings beside the wrapper (an approval request, unknown
        // nodes) fall through to the strict parser below instead of being
        // silently ignored.
        //
        // TODO: drop this allowance once servers answer the bare result and
        // re-tighten to bare-or-approval only; the wrapper exists for a
        // transitional server behavior, not the protocol.
        if let Some([linked]) = response.children()
            && linked.tag.as_ref() == "linked_group"
            && let Some([group]) = linked.children()
            && group.tag.as_ref() == "group"
            && let Ok(id_str) = required_attr(group, "id")
            && let Ok(jid) = parse_group_id(&id_str)
        {
            return Ok(JoinGroupResult::Joined(jid));
        }
        parse_join_group_response(response)
    }

    fn uses_contextual_response(&self) -> bool {
        true
    }

    fn handles_iq_errors(&self) -> bool {
        true
    }

    fn parse_response_with_context(
        &self,
        response: &NodeRef<'_>,
        request: &NodeRef<'_>,
    ) -> Result<Self::Response, Self::Error> {
        use super::contextual::w_g2::{
            MakeJoinLinkedGroupRequestResponse, MakeJoinLinkedGroupRequestSpec,
        };
        match MakeJoinLinkedGroupRequestSpec::parse_sent_response(response, request)? {
            MakeJoinLinkedGroupRequestResponse::GroupJoinRequestSuccess(_) => {
                Ok(JoinGroupResult::PendingApproval(self.subgroup_jid.clone()))
            }
            MakeJoinLinkedGroupRequestResponse::Success(_) => self.parse_response(response),
            _ => Err(super::spec::contextual_rejection(response).into()),
        }
    }
}

/// IQ specification for getting all participants across linked groups.
///
/// Wire format:
/// ```xml
/// <iq type="get" xmlns="w:g2" to="{parent_jid}">
///   <linked_groups_participants/>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct GetLinkedGroupsParticipantsIq {
    pub parent_jid: Jid,
}

impl GetLinkedGroupsParticipantsIq {
    pub fn new(parent_jid: &Jid) -> Self {
        Self {
            parent_jid: parent_jid.clone(),
        }
    }
}

impl IqSpec for GetLinkedGroupsParticipantsIq {
    type Response = Vec<GroupParticipantResponse>;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        InfoQuery::get_ref(
            GROUP_IQ_NAMESPACE,
            &self.parent_jid,
            Some(NodeContent::Nodes(vec![
                NodeBuilder::new("linked_groups_participants").build(),
            ])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let container = required_child(response, "linked_groups_participants")?;

        // Participants may be direct children or nested inside <group> nodes.
        let direct = collect_children::<GroupParticipantResponse>(container, "participant")?;
        if !direct.is_empty() {
            return Ok(direct);
        }

        // Nested: <linked_groups_participants><group><participant/></group></linked_groups_participants>
        let mut all = Vec::new();
        for group_node in container.get_children_by_tag("group") {
            let participants =
                collect_children::<GroupParticipantResponse>(group_node, "participant")?;
            all.extend(participants);
        }
        Ok(all)
    }
}

// ---------------------------------------------------------------------------
// Accept group invite (join via code)
// ---------------------------------------------------------------------------

/// Result of joining a group via invite code.
#[derive(Debug, Clone, PartialEq)]
pub enum JoinGroupResult {
    Joined(Jid),
    PendingApproval(Jid),
}

impl JoinGroupResult {
    pub fn group_jid(&self) -> &Jid {
        match self {
            JoinGroupResult::Joined(jid) | JoinGroupResult::PendingApproval(jid) => jid,
        }
    }
}

fn parse_group_id(id_str: &str) -> Result<Jid, wacore_binary::jid::JidError> {
    let id: Jid = if id_str.contains('@') {
        id_str.parse()?
    } else {
        Jid::group(id_str)
    };
    // A group row naming a phone-number (or any non-group) JID is
    // malformed: publishing it would store a roster under a key no
    // group lookup owns.
    if !id.is_group() {
        return Err(wacore_binary::jid::JidError::InvalidFormat(
            id_str.to_string(),
        ));
    }
    Ok(id)
}

/// Child tags of the join-response shapes, shared by the strict parser and
/// the bare-result fallbacks below so the two cannot drift apart.
const JOIN_GROUP_CHILD: &str = "group";
const JOIN_COMMUNITY_CHILD: &str = "community";
const JOIN_APPROVAL_CHILD: &str = "membership_approval_request";

/// Shared response parser for group join IQs (both code-based and V4 invite).
fn parse_join_group_response(response: &NodeRef<'_>) -> Result<JoinGroupResult, GroupNodeError> {
    if let Some(group_node) = response
        .get_optional_child(JOIN_GROUP_CHILD)
        .or_else(|| response.get_optional_child(JOIN_COMMUNITY_CHILD))
    {
        let jid_str = required_attr(group_node, "jid")?;
        let jid: Jid = jid_str.parse().map_err(GroupNodeError::InvalidGroupJid)?;
        return Ok(JoinGroupResult::Joined(jid));
    }
    if let Some(approval_node) = response.get_optional_child(JOIN_APPROVAL_CHILD) {
        let jid_str = required_attr(approval_node, "jid")?;
        let jid: Jid = jid_str.parse().map_err(GroupNodeError::InvalidGroupJid)?;
        return Ok(JoinGroupResult::PendingApproval(jid));
    }
    // NOTE: this message is matched downstream (bridge/baileyrs surfaces it);
    // keep it byte-identical when touching the tags above.
    Err(GroupNodeError::MissingJoinResult)
}

/// ```xml
/// <iq type="set" xmlns="w:g2" to="@g.us">
///   <invite code="{code}"/>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct AcceptGroupInviteIq {
    pub code: String,
}

impl AcceptGroupInviteIq {
    pub fn new(code: impl Into<String>) -> Self {
        Self { code: code.into() }
    }
}

impl IqSpec for AcceptGroupInviteIq {
    type Response = JoinGroupResult;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        let to = Jid::new("", Server::Group);
        InfoQuery::set_ref(
            GROUP_IQ_NAMESPACE,
            &to,
            Some(NodeContent::Nodes(vec![
                NodeBuilder::new("invite").attr("code", &self.code).build(),
            ])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        parse_join_group_response(response)
    }
}

// ---------------------------------------------------------------------------
// Accept group invite V4 (via invite message)
// ---------------------------------------------------------------------------

/// Accepts a V4 invite (sent as a GroupInviteMessage, not a link).
/// Sends `<accept>` to the group JID with code, expiration, and admin.
pub struct AcceptGroupInviteV4Iq {
    pub group_jid: Jid,
    pub code: String,
    pub expiration: i64,
    pub admin_jid: Jid,
}

impl AcceptGroupInviteV4Iq {
    pub fn new(group_jid: &Jid, code: &str, expiration: i64, admin_jid: &Jid) -> Self {
        Self {
            group_jid: group_jid.clone(),
            code: code.to_string(),
            expiration,
            admin_jid: admin_jid.clone(),
        }
    }
}

impl IqSpec for AcceptGroupInviteV4Iq {
    type Response = JoinGroupResult;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        super::pilots::build_accept_group_add(super::pilots::AcceptGroupAddRequest {
            iq_to: &self.group_jid,
            accept_code: &self.code,
            accept_expiration: self.expiration,
            accept_admin: &self.admin_jid,
        })
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        // Retain the SDK's explicit group/community result extension and its
        // errors. The official V4 contract has no group payload in either
        // success outcome; its approval child is only a presence gate.
        if response.get_optional_child(JOIN_GROUP_CHILD).is_some()
            || response.get_optional_child(JOIN_COMMUNITY_CHILD).is_some()
        {
            return parse_join_group_response(response);
        }
        match super::pilots::parse_accept_group_add_payload(response) {
            super::pilots::AcceptGroupAddSuccess::GroupJoinRequestSuccess => {
                Ok(JoinGroupResult::PendingApproval(self.group_jid.clone()))
            }
            super::pilots::AcceptGroupAddSuccess::Success => {
                Ok(JoinGroupResult::Joined(self.group_jid.clone()))
            }
        }
    }

    fn uses_contextual_response(&self) -> bool {
        true
    }

    fn handles_iq_errors(&self) -> bool {
        true
    }

    fn parse_response_with_context(
        &self,
        response: &NodeRef<'_>,
        request: &NodeRef<'_>,
    ) -> Result<Self::Response, Self::Error> {
        use super::contextual::w_g2::{
            MakeAcceptGroupAddRequestResponse, MakeAcceptGroupAddRequestSpec,
        };
        match MakeAcceptGroupAddRequestSpec::parse_sent_response(response, request)? {
            // An approval outcome already won the official ordered cascade;
            // compatibility metadata cannot turn it into a joined result.
            MakeAcceptGroupAddRequestResponse::GroupJoinRequestSuccess(_) => {
                Ok(JoinGroupResult::PendingApproval(self.group_jid.clone()))
            }
            MakeAcceptGroupAddRequestResponse::Success(_) => self.parse_response(response),
            _ => Err(super::spec::contextual_rejection(response).into()),
        }
    }
}

// ---------------------------------------------------------------------------
// Get group info by invite code
// ---------------------------------------------------------------------------

/// Get group metadata from an invite code without joining.
///
/// ```xml
/// <iq type="get" xmlns="w:g2" to="@g.us">
///   <invite code="{code}"/>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct GetGroupInviteInfoIq {
    pub code: String,
}

impl GetGroupInviteInfoIq {
    pub fn new(code: impl Into<String>) -> Self {
        Self { code: code.into() }
    }
}

impl IqSpec for GetGroupInviteInfoIq {
    type Response = GroupMetadataResponse;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        let to = Jid::new("", Server::Group);
        InfoQuery::get_ref(
            GROUP_IQ_NAMESPACE,
            &to,
            Some(NodeContent::Nodes(vec![
                NodeBuilder::new("invite").attr("code", &self.code).build(),
            ])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let group_node = response
            .get_optional_child("group")
            .or_else(|| response.get_optional_child("community"))
            .ok_or(GroupNodeError::MissingInviteResult)?;
        GroupMetadataResponse::try_from_node_ref(group_node)
    }
}

// ---------------------------------------------------------------------------
// Membership approval requests
// ---------------------------------------------------------------------------

/// Get pending membership approval requests for a group.
///
/// ```xml
/// <iq type="get" xmlns="w:g2" to="{group_jid}">
///   <membership_approval_requests/>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct GetMembershipRequestsIq {
    pub group_jid: Jid,
}

impl GetMembershipRequestsIq {
    pub fn new(jid: &Jid) -> Self {
        Self {
            group_jid: jid.clone(),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct MembershipRequest {
    pub jid: Jid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_time: Option<u64>,
}

impl IqSpec for GetMembershipRequestsIq {
    type Response = Vec<MembershipRequest>;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        InfoQuery::get_ref(
            GROUP_IQ_NAMESPACE,
            &self.group_jid,
            Some(NodeContent::Nodes(vec![
                NodeBuilder::new("membership_approval_requests").build(),
            ])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let requests_node = response
            .get_optional_child("membership_approval_requests")
            .ok_or(GroupNodeError::MissingMembershipRequests)?;

        let mut requests = Vec::new();
        for child in requests_node.get_children_by_tag("membership_approval_request") {
            let jid_str = required_attr(child, "jid")?;
            let jid: Jid = jid_str
                .parse()
                .map_err(GroupNodeError::InvalidMembershipJid)?;
            let request_time = child
                .attrs()
                .optional_string("request_time")
                .and_then(|s| s.parse::<u64>().ok());
            requests.push(MembershipRequest { jid, request_time });
        }
        Ok(requests)
    }
}

/// Approve or reject pending membership requests.
///
/// ```xml
/// <iq type="set" xmlns="w:g2" to="{group_jid}">
///   <membership_requests_action>
///     <approve> or <reject>
///       <participant jid="{jid}"/>
///     </approve>
///   </membership_requests_action>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct MembershipRequestActionIq {
    pub group_jid: Jid,
    pub participants: Vec<Jid>,
    pub approve: bool,
}

impl MembershipRequestActionIq {
    pub fn approve(group_jid: &Jid, participants: &[Jid]) -> Self {
        Self {
            group_jid: group_jid.clone(),
            participants: participants.to_vec(),
            approve: true,
        }
    }

    pub fn reject(group_jid: &Jid, participants: &[Jid]) -> Self {
        Self {
            group_jid: group_jid.clone(),
            participants: participants.to_vec(),
            approve: false,
        }
    }
}

impl IqSpec for MembershipRequestActionIq {
    type Response = Vec<ParticipantChangeResponse>;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        let action_tag = if self.approve { "approve" } else { "reject" };
        let participant_nodes: Vec<Node> = self
            .participants
            .iter()
            .map(|jid| NodeBuilder::new("participant").attr("jid", jid).build())
            .collect();

        InfoQuery::set_ref(
            GROUP_IQ_NAMESPACE,
            &self.group_jid,
            Some(NodeContent::Nodes(vec![
                NodeBuilder::new("membership_requests_action")
                    .children(vec![
                        NodeBuilder::new(action_tag)
                            .children(participant_nodes)
                            .build(),
                    ])
                    .build(),
            ])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let action_node = required_child(response, "membership_requests_action")?;
        let action_tag = if self.approve { "approve" } else { "reject" };
        let inner = required_child(action_node, action_tag)?;
        collect_children::<ParticipantChangeResponse>(inner, "participant")
    }
}

// ---------------------------------------------------------------------------
// Member add mode
// ---------------------------------------------------------------------------

/// Set who can add members to the group.
///
/// ```xml
/// <iq type="set" xmlns="w:g2" to="{group_jid}">
///   <member_add_mode>admin_add|all_member_add</member_add_mode>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct SetMemberAddModeIq {
    pub group_jid: Jid,
    pub mode: MemberAddMode,
}

impl SetMemberAddModeIq {
    pub fn new(jid: &Jid, mode: MemberAddMode) -> Self {
        Self {
            group_jid: jid.clone(),
            mode,
        }
    }
}

impl IqSpec for SetMemberAddModeIq {
    type Response = ();
    type Error = std::convert::Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        InfoQuery::set_ref(
            GROUP_IQ_NAMESPACE,
            &self.group_jid,
            Some(NodeContent::Nodes(vec![
                NodeBuilder::new("member_add_mode")
                    .string_content(self.mode.as_str())
                    .build(),
            ])),
        )
    }

    fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Cancel membership requests (user cancels own pending request)
// ---------------------------------------------------------------------------

define_group_participant_iq!(
    /// Cancel pending membership requests (from the requesting user's side).
    ///
    /// ```xml
    /// <iq type="set" xmlns="w:g2" to="{group_jid}">
    ///   <cancel_membership_requests>
    ///     <participant jid="{user_jid}"/>
    ///   </cancel_membership_requests>
    /// </iq>
    /// ```
    CancelMembershipRequestsIq,
    action = "cancel_membership_requests",
    response = Vec<ParticipantChangeResponse>
);

// ---------------------------------------------------------------------------
// Revoke request codes from participants (admin operation)
// ---------------------------------------------------------------------------

define_group_participant_iq!(
    /// Revoke invitation codes from specific participants.
    ///
    /// ```xml
    /// <iq type="set" xmlns="w:g2" to="{group_jid}">
    ///   <revoke><participant jid="{user_jid}"/></revoke>
    /// </iq>
    /// ```
    RevokeRequestCodeIq,
    action = "revoke",
    response = Vec<ParticipantChangeResponse>
);

// ---------------------------------------------------------------------------
// Acknowledge group
// ---------------------------------------------------------------------------

/// Acknowledge a group (used for group notification acknowledgement).
///
/// ```xml
/// <iq type="set" xmlns="w:g2" to="{group_jid}">
///   <ack/>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct AcknowledgeGroupIq {
    pub group_jid: Jid,
}

impl AcknowledgeGroupIq {
    pub fn new(group_jid: &Jid) -> Self {
        Self {
            group_jid: group_jid.clone(),
        }
    }
}

impl IqSpec for AcknowledgeGroupIq {
    type Response = ();
    type Error = std::convert::Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        InfoQuery::set_ref(
            GROUP_IQ_NAMESPACE,
            &self.group_jid,
            Some(NodeContent::Nodes(vec![NodeBuilder::new("ack").build()])),
        )
    }

    fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Batch get group info
// ---------------------------------------------------------------------------

enum BatchGroupShape {
    Full,
    Truncated { id: Jid, size: u32 },
    Forbidden(Jid),
    NotFound(Jid),
}

fn batch_group_shape(group: &NodeRef<'_>) -> Result<BatchGroupShape, GroupNodeError> {
    let mut attrs = group.attrs();
    if let Some(code) = attrs.optional_string("error") {
        let id = parse_group_id(&required_attr(group, "id")?)?;
        // The wire union only defines GroupForbidden and GroupNotExist.
        return match code.as_ref() {
            "403" => Ok(BatchGroupShape::Forbidden(id)),
            "404" => Ok(BatchGroupShape::NotFound(id)),
            _ => Err(GroupNodeError::UnexpectedBatchError(code.into_owned())),
        };
    }

    let truncated = match attrs.optional_string("truncated") {
        Some(value) if value.as_ref() == "true" => true,
        Some(value) => return Err(GroupNodeError::InvalidTruncated(value.into_owned())),
        None => false,
    };
    attrs.finish()?;
    if !truncated {
        return Ok(BatchGroupShape::Full);
    }
    let id = parse_group_id(&required_attr(group, "id")?)?;
    let size = optional_bounded_u32_attr(group, "size", GROUP_INFO_PARTICIPANT_LIMIT)?
        .ok_or(GroupNodeError::MissingTruncatedSize)?;
    Ok(BatchGroupShape::Truncated { id, size })
}

fn batch_group_iq(group_jids: &[Jid]) -> InfoQuery<'static> {
    let children: Vec<Node> = group_jids
        .iter()
        .map(|jid| NodeBuilder::new("group").attr("jid", jid).build())
        .collect();

    let query_node = NodeBuilder::new("query").children(children).build();

    InfoQuery::get(
        GROUP_IQ_NAMESPACE,
        Jid::new("", Server::Group),
        Some(NodeContent::Nodes(vec![query_node])),
    )
}

/// Result for a single group in a batch query.
#[derive(Debug, Clone)]
pub enum BatchGroupMetadataResult {
    Full(Box<GroupMetadataResponse>),
    /// Truncated response (only id and required size available).
    /// `is_parent_group` carries the container the row arrived in
    /// (`<communities>` vs `<groups>`): a refetch answers as a regular
    /// group, so without it a truncated community parent would lose the
    /// bit a full community row keeps.
    Truncated {
        id: Jid,
        size: u32,
        is_parent_group: bool,
    },
    Forbidden(Jid),
    NotFound(Jid),
}

/// Slim result for a single group in a batch overview query: the full case
/// carries only [`GroupOverviewData`], parsed without ever visiting
/// `<participant>` or detail children.
#[derive(Debug, Clone)]
pub enum BatchGroupOverviewResult {
    Full(Box<GroupOverviewData>),
    /// Truncated response (only id and required size available).
    Truncated {
        id: Jid,
        size: u32,
    },
    Forbidden(Jid),
    NotFound(Jid),
}

/// Batch query group info for up to 10,000 groups.
///
/// ```xml
/// <iq type="get" xmlns="w:g2" to="@g.us">
///   <query>
///     <group jid="{jid1}"/>
///     <group jid="{jid2}"/>
///   </query>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct BatchGetGroupInfoIq {
    pub group_jids: Vec<Jid>,
}

impl BatchGetGroupInfoIq {
    pub fn new(group_jids: &[Jid]) -> Self {
        Self {
            group_jids: group_jids.to_vec(),
        }
    }
}

impl IqSpec for BatchGetGroupInfoIq {
    type Response = Vec<BatchGroupMetadataResult>;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        batch_group_iq(&self.group_jids)
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        // Collect every container, not just the first: a contradictory row
        // in a later container must reach the caller's duplicate check
        // instead of hiding behind a full row in the first one.
        required_child(response, "groups")?;
        let mut rows = Vec::new();
        for container in response.get_children_by_tag("groups") {
            // Same container validation as the participating parser: a
            // container carrying text instead of rows is malformed, not
            // empty, even beside a container with the requested roster.
            rows.extend(parse_refresh_entries(container, "group", false)?);
        }
        Ok(rows)
    }
}

/// Batch query group overviews for up to 10,000 groups.
///
/// Same wire shape as [`BatchGetGroupInfoIq`] — the batch request carries no
/// overview projection flags, so the server answers full `<group>` nodes —
/// but each node is parsed with the slim [`GroupOverviewData`] parser, so
/// `<participant>` and detail children are skipped instead of materialized.
#[derive(Debug, Clone)]
pub struct BatchGetGroupOverviewIq {
    pub group_jids: Vec<Jid>,
}

impl BatchGetGroupOverviewIq {
    pub fn new(group_jids: &[Jid]) -> Self {
        Self {
            group_jids: group_jids.to_vec(),
        }
    }
}

impl IqSpec for BatchGetGroupOverviewIq {
    type Response = Vec<BatchGroupOverviewResult>;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        batch_group_iq(&self.group_jids)
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        use BatchGroupOverviewResult as Item;

        required_child(response, "groups")?
            .get_children_by_tag("group")
            .map(|group| {
                Ok(match batch_group_shape(group)? {
                    BatchGroupShape::Full => {
                        Item::Full(Box::new(GroupOverviewData::try_from_node_ref(group)?))
                    }
                    BatchGroupShape::Truncated { id, size } => Item::Truncated { id, size },
                    BatchGroupShape::Forbidden(id) => Item::Forbidden(id),
                    BatchGroupShape::NotFound(id) => Item::NotFound(id),
                })
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Get group profile pictures (batch)
// ---------------------------------------------------------------------------

/// Detailed outcome of a single group profile picture entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupProfilePictureOutcome {
    /// Found group profile picture.
    Found {
        url: String,
        direct_path: Option<String>,
        photo_id: Option<String>,
    },
    /// Picture unchanged (status 304).
    Unchanged,
    /// Picture not found / no picture set (status 204 or missing).
    NotFound,
    /// Server or permission error for this item (status 500, 405, etc.).
    Error { code: u16 },
}

/// Profile picture information for a group in a batch query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupProfilePicture {
    pub group_jid: Jid,
    /// Direct URL to the picture.
    pub url: Option<String>,
    /// Direct path for the picture.
    pub direct_path: Option<String>,
    /// Photo ID / version tag.
    pub photo_id: Option<String>,
    /// HTTP-like status code returned by the server for this entry (e.g. 200, 304, 204, 500, 405).
    pub status: Option<u16>,
}

impl GroupProfilePicture {
    /// Returns `true` if the server returned status 304 (picture unchanged).
    pub fn is_unchanged(&self) -> bool {
        self.status == Some(304)
    }

    /// Returns `true` if the server returned status 204 (picture not found).
    pub fn is_not_found(&self) -> bool {
        self.status == Some(204)
    }

    /// Returns `true` if a picture URL was returned.
    pub fn is_found(&self) -> bool {
        self.url.is_some()
    }

    /// Converts this item into a typed outcome.
    pub fn outcome(&self) -> GroupProfilePictureOutcome {
        if self.status == Some(304) {
            GroupProfilePictureOutcome::Unchanged
        } else if self.status == Some(204) {
            GroupProfilePictureOutcome::NotFound
        } else if let Some(code) = self.status
            && code >= 400
        {
            GroupProfilePictureOutcome::Error { code }
        } else if let Some(url) = &self.url {
            GroupProfilePictureOutcome::Found {
                url: url.clone(),
                direct_path: self.direct_path.clone(),
                photo_id: self.photo_id.clone(),
            }
        } else {
            GroupProfilePictureOutcome::NotFound
        }
    }
}

/// Profile picture query type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureType {
    Preview,
    Image,
}

/// Single group request item in a batch profile picture query.
#[derive(Debug, Clone)]
pub struct GroupPictureEntry {
    pub jid: Jid,
    pub picture_type: PictureType,
    pub existing_id: Option<String>,
    pub is_parent_group: bool,
}

impl GroupPictureEntry {
    pub fn new(jid: &Jid, picture_type: PictureType) -> Self {
        Self {
            jid: jid.clone(),
            picture_type,
            existing_id: None,
            is_parent_group: false,
        }
    }

    pub fn with_existing_id(mut self, id: impl Into<String>) -> Self {
        self.existing_id = Some(id.into());
        self
    }

    pub fn as_parent_group(mut self, is_parent_group: bool) -> Self {
        self.is_parent_group = is_parent_group;
        self
    }
}

/// Batch fetch group profile pictures.
///
/// In WhatsApp Web (`WASmaxOutGroupsGetGroupProfilePicturesRequest`):
/// ```xml
/// <iq type="get" xmlns="w:g2" to="@g.us">
///   <pictures>
///     <picture sub_group_jid="{group_jid}" type="preview" query="url"/>
///   </pictures>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct GetGroupProfilePicturesIq {
    pub entries: Vec<GroupPictureEntry>,
    /// Target destination: either the group server `@g.us` or a community parent JID.
    pub to_jid: Option<Jid>,
    /// Optional linked groups membership hint on `<pictures>`.
    pub membership_hint: Option<Jid>,
}

impl GetGroupProfilePicturesIq {
    pub fn new(group_jids: &[Jid]) -> Self {
        Self {
            entries: group_jids
                .iter()
                .map(|jid| GroupPictureEntry::new(jid, PictureType::Preview))
                .collect(),
            to_jid: None,
            membership_hint: None,
        }
    }

    pub fn with_type(groups: &[(Jid, PictureType)]) -> Self {
        Self {
            entries: groups
                .iter()
                .map(|(jid, pic_type)| GroupPictureEntry::new(jid, *pic_type))
                .collect(),
            to_jid: None,
            membership_hint: None,
        }
    }

    pub fn with_entries(entries: Vec<GroupPictureEntry>) -> Self {
        Self {
            entries,
            to_jid: None,
            membership_hint: None,
        }
    }

    /// Set the destination JID (e.g. community parent JID). Defaults to `@g.us`.
    pub fn with_to_jid(mut self, to: Jid) -> Self {
        self.to_jid = Some(to);
        self
    }

    /// Set the linked groups membership hint.
    pub fn with_membership_hint(mut self, hint: Jid) -> Self {
        self.membership_hint = Some(hint);
        self
    }
}

impl IqSpec for GetGroupProfilePicturesIq {
    type Response = Vec<GroupProfilePicture>;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        let children: Vec<Node> = self
            .entries
            .iter()
            .map(|entry| {
                let type_str = match entry.picture_type {
                    PictureType::Preview => "preview",
                    PictureType::Image => "image",
                };
                let mut b = NodeBuilder::new("picture")
                    .attr("type", type_str)
                    .attr("query", "url");

                if entry.is_parent_group {
                    b = b.attr("parent_group_jid", &entry.jid);
                } else {
                    b = b.attr("sub_group_jid", &entry.jid);
                }

                if let Some(id) = &entry.existing_id {
                    b = b.attr("id", id);
                }

                b.build()
            })
            .collect();

        let mut pictures_builder = NodeBuilder::new("pictures").children(children);
        if let Some(hint) = &self.membership_hint {
            pictures_builder = pictures_builder.attr("linked_groups_membership_hint", hint);
        }

        let to_jid = self
            .to_jid
            .clone()
            .unwrap_or_else(|| Jid::new("", Server::Group));

        InfoQuery::get(
            GROUP_IQ_NAMESPACE,
            to_jid,
            Some(NodeContent::Nodes(vec![pictures_builder.build()])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let pictures_node = required_child(response, "pictures")?;
        let mut results = Vec::new();

        for pic_node in pictures_node.get_children_by_tag("picture") {
            let mut attrs = pic_node.attrs();
            // Protocol ground truth: WhatsApp Web uses sub_group_jid or parent_group_jid,
            // with jid supported as a legacy/compatibility fallback.
            let group_jid = attrs
                .optional_string("sub_group_jid")
                .or_else(|| attrs.optional_string("parent_group_jid"))
                .or_else(|| attrs.optional_string("jid"))
                .map(|jid_str| parse_group_id(&jid_str))
                .transpose()?;

            if let Some(jid) = group_jid {
                let status = attrs
                    .optional_string("status")
                    .and_then(|s| s.parse::<u16>().ok());
                let url = attrs.optional_string("url").map(|s| s.to_string());
                let direct_path = attrs.optional_string("direct_path").map(|s| s.to_string());
                let photo_id = attrs.optional_string("id").map(|s| s.to_string());

                results.push(GroupProfilePicture {
                    group_jid: jid,
                    url,
                    direct_path,
                    photo_id,
                    status,
                });
            }
        }

        Ok(results)
    }
}

// ---------------------------------------------------------------------------
// Report-to-admin IQ Specs
// ---------------------------------------------------------------------------

/// One account that reported a message to a group's admins.
///
/// The identity attributes are a mixin the server may attach to the same node,
/// so a `<reporter>` addressed by LID can also carry the reporter's phone
/// number and username. Both are absent as often as not, and neither is
/// verified here beyond parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupMessageReporter {
    /// The reporting account, in whatever addressing the response declares.
    pub jid: Jid,
    /// When the report was filed, in seconds since the Unix epoch.
    pub timestamp: u64,
    /// The reporter's phone-number JID, when the identity mixin carries one.
    pub phone_number: Option<Jid>,
    /// The reporter's username, when the identity mixin carries one.
    pub username: Option<String>,
}

/// One reported message and everyone who reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportedGroupMessage {
    /// The reported message's stanza id. Nothing guarantees this device holds
    /// the message it names.
    pub message_id: String,
    pub reporters: Vec<GroupMessageReporter>,
}

/// The outstanding reports an admin can see for a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportedGroupMessages {
    /// The addressing the server used for the JIDs in this response, when it
    /// declared one.
    pub addressing_mode: Option<AddressingMode>,
    pub reports: Vec<ReportedGroupMessage>,
}

/// Report messages to a group's admins.
///
/// Distinct from the `spam` IQ in [`crate::iq::spam_report`], which reports to
/// WhatsApp: this one stays inside the group and is what the group's own
/// `allow_admin_reports` property gates (see [`SetAllowAdminReportsIq`]).
///
/// ```xml
/// <iq type="set" xmlns="w:g2" to="{group_jid}">
///   <reports><report message_id="{id}"/></reports>
/// </iq>
/// ```
///
/// The server answers an empty result, so nothing here reports which of the
/// listed ids it accepted. A refusal arrives as an IQ error instead: 403
/// (`forbidden`) for a group that does not allow admin reports or a sender who
/// may not report in it, 429 (`rate-overlimit`) for too many reports in
/// sequence, 404 (`item-not-found`) for an unknown group or message, 423
/// (`locked`) for a locked group, 400 (`bad-request`) for a malformed list.
#[derive(Debug, Clone)]
pub struct ReportGroupMessagesIq {
    pub group_jid: Jid,
    pub message_ids: Vec<String>,
}

impl ReportGroupMessagesIq {
    pub fn new(group_jid: &Jid, message_ids: &[String]) -> Self {
        Self {
            group_jid: group_jid.clone(),
            message_ids: message_ids.to_vec(),
        }
    }
}

impl IqSpec for ReportGroupMessagesIq {
    type Response = ();
    type Error = std::convert::Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        let reports = NodeBuilder::new("reports")
            .children(self.message_ids.iter().map(|id| {
                NodeBuilder::new("report")
                    .attr("message_id", id.as_str())
                    .build()
            }))
            .build();

        InfoQuery::set_ref(
            GROUP_IQ_NAMESPACE,
            &self.group_jid,
            Some(NodeContent::Nodes(vec![reports])),
        )
    }

    fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        Ok(())
    }
}

/// Fetch the messages already reported to a group's admins.
///
/// ```xml
/// <iq type="get" xmlns="w:g2" to="{group_jid}"><reports/></iq>
/// ```
#[derive(Debug, Clone)]
pub struct GetReportedGroupMessagesIq {
    pub group_jid: Jid,
}

impl GetReportedGroupMessagesIq {
    pub fn new(group_jid: &Jid) -> Self {
        Self {
            group_jid: group_jid.clone(),
        }
    }
}

impl IqSpec for GetReportedGroupMessagesIq {
    type Response = ReportedGroupMessages;
    type Error = GroupNodeError;

    fn build_iq(&self) -> InfoQuery<'static> {
        InfoQuery::get_ref(
            GROUP_IQ_NAMESPACE,
            &self.group_jid,
            Some(NodeContent::Nodes(vec![
                NodeBuilder::new("reports").build(),
            ])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let addressing_mode = response
            .attrs()
            .optional_string("addressing_mode")
            .and_then(|s| AddressingMode::try_from(s.as_ref()).ok());

        let reports_node = required_child(response, "reports")?;
        let mut reports = Vec::new();
        for report in reports_node.get_children_by_tag("report") {
            let message_id = required_attr(report, "message_id")?;
            let mut reporters = Vec::new();
            for reporter in report.get_children_by_tag("reporter") {
                let mut attrs = reporter.attrs();
                let jid = attrs.optional_jid("jid").ok_or_else(|| {
                    GroupNodeError::MissingReporterAttribute {
                        message_id: message_id.clone(),
                        attribute: "jid",
                    }
                })?;
                let timestamp = attrs.optional_u64("timestamp").ok_or_else(|| {
                    GroupNodeError::MissingReporterAttribute {
                        message_id: message_id.clone(),
                        attribute: "timestamp",
                    }
                })?;
                reporters.push(GroupMessageReporter {
                    jid,
                    timestamp,
                    phone_number: attrs.optional_jid("phone_number"),
                    username: attrs.optional_string("username").map(|s| s.into_owned()),
                });
            }
            reports.push(ReportedGroupMessage {
                message_id,
                reporters,
            });
        }

        Ok(ReportedGroupMessages {
            addressing_mode,
            reports,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request::InfoQueryType;

    /// Whether a `w:g2` request is addressed to the group server or to one
    /// group's own JID, checked against what the whatspec IR resolves for each
    /// upstream builder.
    ///
    /// The IR only started answering this in schema 4: before it, every `w:g2`
    /// stanza reported the namespace's base target of `s.whatsapp.net`, so a
    /// request sent to the wrong one of the two looked exactly like a request
    /// sent to the right one. It now splits them (26 `group_jid`, 6 `g.us`),
    /// and a mistake here is otherwise silent -- the server ignores the IQ and
    /// the caller waits out its timeout.
    ///
    /// This is a regression lock, not a derivation: the expectations below were
    /// read off the IR by hand, since the IR is not available at test time.
    #[test]
    fn group_requests_are_addressed_the_way_the_ir_resolves_them() {
        use crate::iq::targets::{self, IqTarget};

        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let server = Jid::new("", Server::Group);

        // The expectation comes from the generated constants, so a request
        // upstream moves between the two targets flips the constant on the next
        // sync and fails here, rather than turning into a silent timeout.
        let expect = |actual: Jid, want: IqTarget, spec: &str| {
            let addressed = match want {
                IqTarget::GroupServer => server.clone(),
                IqTarget::GroupJid => group.clone(),
                IqTarget::MainServer => Jid::new("", Server::Pn),
            };
            assert_eq!(actual, addressed, "{spec} is addressed to the wrong target");
        };

        expect(
            LeaveGroupIq::new(&group).build_iq().to,
            targets::LEAVE_GROUP,
            "LeaveGroupIq",
        );
        expect(
            GroupParticipatingIq::new().build_iq().to,
            targets::GROUP_PARTICIPATING,
            "GroupParticipatingIq",
        );
        expect(
            BatchGetGroupInfoIq::new(std::slice::from_ref(&group))
                .build_iq()
                .to,
            targets::BATCH_GET_GROUP_INFO,
            "BatchGetGroupInfoIq",
        );
        expect(
            GetGroupInviteInfoIq::new("ABC123").build_iq().to,
            targets::GET_GROUP_INVITE_INFO,
            "GetGroupInviteInfoIq",
        );
        expect(
            GroupQueryIq::new(&group).build_iq().to,
            targets::GROUP_QUERY,
            "GroupQueryIq",
        );
        expect(
            SetGroupSubjectIq::new(&group, GroupSubject::new("x").unwrap())
                .build_iq()
                .to,
            targets::SET_GROUP_SUBJECT,
            "SetGroupSubjectIq",
        );
        expect(
            SetGroupDescriptionIq::new(&group, None, None).build_iq().to,
            targets::SET_GROUP_DESCRIPTION,
            "SetGroupDescriptionIq",
        );
        expect(
            SetGroupLockedIq::lock(&group).build_iq().to,
            targets::SET_GROUP_LOCKED,
            "SetGroupLockedIq",
        );
        expect(
            ReportGroupMessagesIq::new(&group, &["M1".to_string()])
                .build_iq()
                .to,
            targets::REPORT_GROUP_MESSAGES,
            "ReportGroupMessagesIq",
        );
        expect(
            GetReportedGroupMessagesIq::new(&group).build_iq().to,
            targets::GET_REPORTED_GROUP_MESSAGES,
            "GetReportedGroupMessagesIq",
        );
        expect(
            GetMembershipRequestsIq::new(&group).build_iq().to,
            targets::GET_MEMBERSHIP_REQUESTS,
            "GetMembershipRequestsIq",
        );
        expect(
            MembershipRequestActionIq::approve(&group, &[])
                .build_iq()
                .to,
            targets::MEMBERSHIP_REQUEST_ACTION,
            "MembershipRequestActionIq",
        );

        // Still hand-asserted: `resetGroupInviteCode` has two entries in
        // `WAWebGroupInviteJob` resolving to different targets, so the emitter
        // refuses to pin either. Ours is the `group_jid` overload, the one with
        // an empty `<invite/>`; the `g.us` overload carries a code and is a call
        // this repository does not make.
        assert_eq!(
            GetGroupInviteLinkIq::new(&group, false).build_iq().to,
            group
        );
        assert_eq!(GetGroupInviteLinkIq::new(&group, true).build_iq().to, group);
    }

    #[test]
    fn report_messages_iq_matches_the_group_report_shape() {
        let jid: Jid = "120363000000000001@g.us".parse().unwrap();
        let iq = ReportGroupMessagesIq::new(&jid, &["MSG-AAA".to_string(), "MSG-BBB".to_string()])
            .build_iq();

        assert_eq!(iq.namespace, GROUP_IQ_NAMESPACE);
        assert_eq!(iq.query_type, InfoQueryType::Set);
        assert_eq!(iq.to, jid, "a group report is addressed to the group");

        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("expected NodeContent::Nodes");
        };
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].tag, "reports");
        let Some(NodeContent::Nodes(reports)) = &nodes[0].content else {
            panic!("expected <report> children");
        };
        let ids: Vec<_> = reports
            .iter()
            .map(|report| {
                assert_eq!(report.tag, "report");
                report.attrs.get("message_id").expect("message_id").as_str()
            })
            .collect();
        assert_eq!(ids, ["MSG-AAA", "MSG-BBB"]);
    }

    #[test]
    fn get_reported_messages_iq_is_an_empty_reports_get() {
        let jid: Jid = "120363000000000001@g.us".parse().unwrap();
        let iq = GetReportedGroupMessagesIq::new(&jid).build_iq();

        assert_eq!(iq.namespace, GROUP_IQ_NAMESPACE);
        assert_eq!(iq.query_type, InfoQueryType::Get);
        assert_eq!(iq.to, jid);
        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("expected NodeContent::Nodes");
        };
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].tag, "reports");
        assert!(nodes[0].content.is_none(), "the get carries no children");
    }

    #[test]
    fn reported_messages_response_parses_repeats_and_the_identity_mixin() {
        let jid: Jid = "120363000000000001@g.us".parse().unwrap();
        let spec = GetReportedGroupMessagesIq::new(&jid);

        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("addressing_mode", "lid")
            .children([NodeBuilder::new("reports")
                .children([
                    NodeBuilder::new("report")
                        .attr("message_id", "MSG-AAA")
                        .children([
                            NodeBuilder::new("reporter")
                                .attr("jid", "100000000000001@lid")
                                .attr("timestamp", "1777415965")
                                .attr("phone_number", "559980000001@s.whatsapp.net")
                                .attr("username", "reporter.one")
                                .build(),
                            NodeBuilder::new("reporter")
                                .attr("jid", "100000000000002@lid")
                                .attr("timestamp", "1777415999")
                                .build(),
                        ])
                        .build(),
                    NodeBuilder::new("report")
                        .attr("message_id", "MSG-BBB")
                        .children([NodeBuilder::new("reporter")
                            .attr("jid", "100000000000003@lid")
                            .attr("timestamp", "1777416100")
                            .build()])
                        .build(),
                ])
                .build()])
            .build();

        let parsed = spec
            .parse_response(&response.as_node_ref())
            .expect("a well-formed reports response should parse");

        assert_eq!(parsed.addressing_mode, Some(AddressingMode::Lid));
        assert_eq!(parsed.reports.len(), 2);
        assert_eq!(parsed.reports[0].message_id, "MSG-AAA");
        assert_eq!(parsed.reports[0].reporters.len(), 2);

        let first = &parsed.reports[0].reporters[0];
        assert_eq!(first.jid.user, "100000000000001");
        assert_eq!(first.timestamp, 1_777_415_965);
        assert_eq!(
            first.phone_number.as_ref().map(|pn| pn.user.as_str()),
            Some("559980000001"),
            "the identity mixin is the LID to PN mapping this response carries"
        );
        assert_eq!(first.username.as_deref(), Some("reporter.one"));

        let second = &parsed.reports[0].reporters[1];
        assert_eq!(second.phone_number, None);
        assert_eq!(second.username, None);

        assert_eq!(parsed.reports[1].message_id, "MSG-BBB");
        assert_eq!(parsed.reports[1].reporters.len(), 1);
    }

    #[test]
    fn reported_messages_response_without_reports_is_rejected() {
        let jid: Jid = "120363000000000001@g.us".parse().unwrap();
        let spec = GetReportedGroupMessagesIq::new(&jid);
        let response = NodeBuilder::new("iq").attr("type", "result").build();
        assert!(spec.parse_response(&response.as_node_ref()).is_err());
    }

    #[test]
    fn group_query_iq_with_phash_emits_attr() {
        let jid: Jid = "120363000000000001@g.us".parse().unwrap();
        let iq = GroupQueryIq::with_phash(&jid, Some(CompactString::from("2:abc123"))).build_iq();
        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("expected NodeContent::Nodes");
        };
        let query = &nodes[0];
        assert_eq!(query.tag, "query");
        assert!(
            query
                .attrs
                .get("request")
                .is_some_and(|s| s == "interactive")
        );
        assert!(query.attrs.get("phash").is_some_and(|s| s == "2:abc123"));
    }

    #[test]
    fn group_query_iq_without_phash_has_no_attr() {
        let jid: Jid = "120363000000000001@g.us".parse().unwrap();
        let iq = GroupQueryIq::new(&jid).build_iq();
        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("expected NodeContent::Nodes");
        };
        assert!(nodes[0].attrs.get("phash").is_none());
    }

    #[test]
    fn group_query_parse_full_vs_not_modified() {
        let jid: Jid = "120363000000000001@g.us".parse().unwrap();
        let spec = GroupQueryIq::new(&jid);

        // Present <group> → Full.
        let full = NodeBuilder::new("iq")
            .children([NodeBuilder::new("group")
                .attr("id", "120363000000000001@g.us")
                .build()])
            .build();
        assert!(matches!(
            spec.parse_response(&full.as_node_ref()).unwrap(),
            GroupMetadataOutcome::Full(_)
        ));

        // Absent <group> → NotModified (server confirmed the phash matched).
        let nm = NodeBuilder::new("iq").build();
        assert!(matches!(
            spec.parse_response(&nm.as_node_ref()).unwrap(),
            GroupMetadataOutcome::NotModified
        ));
    }

    #[test]
    fn participating_iqs_select_their_own_container() {
        let response = NodeBuilder::new("iq")
            .children([
                NodeBuilder::new("groups")
                    .children([NodeBuilder::new("group")
                        .attr("id", "120363000000000001@g.us")
                        .attr("subject", "Regular group")
                        .build()])
                    .build(),
                NodeBuilder::new("communities")
                    .children([NodeBuilder::new("community")
                        .attr("id", "120363000000000002@g.us")
                        .attr("subject", "Parent group")
                        .build()])
                    .build(),
            ])
            .build();

        let groups = GroupParticipatingIq::new()
            .parse_response(&response.as_node_ref())
            .unwrap();
        let communities = CommunityParticipatingIq::new()
            .parse_response(&response.as_node_ref())
            .unwrap();

        assert_eq!(groups.groups.len(), 1);
        assert_eq!(
            groups.groups[0].subject.as_ref().map(GroupSubject::as_str),
            Some("Regular group")
        );
        assert_eq!(communities.groups.len(), 1);
        assert_eq!(
            communities.groups[0]
                .subject
                .as_ref()
                .map(GroupSubject::as_str),
            Some("Parent group")
        );
        assert!(communities.groups[0].is_parent_group);
    }

    #[test]
    fn community_container_marks_entries_as_parent_groups() {
        let response = NodeBuilder::new("iq")
            .children([NodeBuilder::new("communities")
                .children([NodeBuilder::new("community")
                    .attr("id", "120363000000000003@g.us")
                    .attr("subject", "Parent without redundant marker")
                    .build()])
                .build()])
            .build();

        let groups = GroupParticipatingIq::new()
            .parse_response(&response.as_node_ref())
            .unwrap();
        let communities = CommunityParticipatingIq::new()
            .parse_response(&response.as_node_ref())
            .unwrap();

        assert!(groups.groups[0].is_parent_group);
        assert!(communities.groups[0].is_parent_group);
    }

    #[test]
    fn participating_iqs_accept_direct_group_children() {
        let response = NodeBuilder::new("iq")
            .children([
                NodeBuilder::new("group")
                    .attr("id", "120363000000000001@g.us")
                    .attr("subject", "Regular group")
                    .build(),
                NodeBuilder::new("group")
                    .attr("id", "120363000000000002@g.us")
                    .attr("subject", "Parent group")
                    .children([NodeBuilder::new("parent").build()])
                    .build(),
            ])
            .build();

        let groups = GroupParticipatingIq::new()
            .parse_response(&response.as_node_ref())
            .unwrap();
        let communities = CommunityParticipatingIq::new()
            .parse_response(&response.as_node_ref())
            .unwrap();

        assert_eq!(groups.groups.len(), 2);
        assert_eq!(communities.groups.len(), 1);
        assert_eq!(
            communities.groups[0]
                .subject
                .as_ref()
                .map(GroupSubject::as_str),
            Some("Parent group")
        );
    }

    #[test]
    fn participating_iqs_preserve_errors_from_the_selected_shape() {
        let malformed_groups = NodeBuilder::new("iq")
            .children([
                NodeBuilder::new("groups")
                    .children([NodeBuilder::new("group")
                        .attr("id", "120363000000000001@g.us")
                        .attr("size", GROUP_INFO_PARTICIPANT_LIMIT + 1)
                        .build()])
                    .build(),
                NodeBuilder::new("communities")
                    .children([NodeBuilder::new("community")
                        .attr("id", "120363000000000002@g.us")
                        .build()])
                    .build(),
            ])
            .build();
        let error = GroupParticipatingIq::new()
            .parse_response(&malformed_groups.as_node_ref())
            .unwrap_err();
        assert!(error.to_string().contains("'size' attribute exceeds"));

        let malformed_direct_community = NodeBuilder::new("iq")
            .children([
                NodeBuilder::new("groups")
                    .children([NodeBuilder::new("group")
                        .attr("id", "120363000000000003@g.us")
                        .build()])
                    .build(),
                NodeBuilder::new("community")
                    .attr("id", "120363000000000004@g.us")
                    .children([NodeBuilder::new("evolution_version")
                        .attr("value", GROUP_EVOLUTION_VERSION_MAX + 1)
                        .build()])
                    .build(),
            ])
            .build();
        let error = CommunityParticipatingIq::new()
            .parse_response(&malformed_direct_community.as_node_ref())
            .unwrap_err();
        assert!(error.to_string().contains("'value' attribute exceeds"));
    }

    #[test]
    fn test_group_subject_validation() {
        let subject = GroupSubject::new("Test Group").unwrap();
        assert_eq!(subject.as_str(), "Test Group");

        let at_limit = "a".repeat(GROUP_SUBJECT_MAX_LENGTH);
        assert!(GroupSubject::new(&at_limit).is_ok());

        let over_limit = "a".repeat(GROUP_SUBJECT_MAX_LENGTH + 1);
        assert!(GroupSubject::new(&over_limit).is_err());

        let unicode = "é".repeat(GROUP_SUBJECT_MAX_LENGTH);
        assert!(GroupSubject::new(&unicode).is_ok());
        let error = GroupSubject::new(format!("{unicode}é")).unwrap_err();
        assert_eq!(error.max, GROUP_SUBJECT_MAX_LENGTH);
        assert_eq!(error.actual, GROUP_SUBJECT_MAX_LENGTH + 1);
        assert_eq!(
            error.to_string(),
            format!("Group subject exceeds {GROUP_SUBJECT_MAX_LENGTH} characters")
        );
    }

    #[test]
    fn test_group_description_validation() {
        let desc = GroupDescription::new("Test Description").unwrap();
        assert_eq!(desc.as_str(), "Test Description");

        let at_limit = "a".repeat(GROUP_DESCRIPTION_MAX_LENGTH);
        assert!(GroupDescription::new(&at_limit).is_ok());

        let over_limit = "a".repeat(GROUP_DESCRIPTION_MAX_LENGTH + 1);
        assert!(GroupDescription::new(&over_limit).is_err());
    }

    #[test]
    fn test_string_enum_member_add_mode() {
        assert_eq!(MemberAddMode::AdminAdd.as_str(), "admin_add");
        assert_eq!(MemberAddMode::AllMemberAdd.as_str(), "all_member_add");
        assert_eq!(
            MemberAddMode::try_from("admin_add").unwrap(),
            MemberAddMode::AdminAdd
        );
        assert!(MemberAddMode::try_from("invalid").is_err());
    }

    #[test]
    fn test_string_enum_member_link_mode() {
        assert_eq!(MemberLinkMode::AdminLink.as_str(), "admin_link");
        assert_eq!(MemberLinkMode::AllMemberLink.as_str(), "all_member_link");
        assert_eq!(
            MemberLinkMode::try_from("admin_link").unwrap(),
            MemberLinkMode::AdminLink
        );
    }

    #[test]
    fn test_participant_type_is_admin() {
        assert!(!ParticipantType::Member.is_admin());
        assert!(ParticipantType::Admin.is_admin());
        assert!(ParticipantType::SuperAdmin.is_admin());
    }

    #[test]
    fn test_normalize_participants_drops_phone_for_pn() {
        let pn_jid: Jid = "15551234567@s.whatsapp.net".parse().unwrap();
        let lid_jid: Jid = "100000000000001@lid".parse().unwrap();
        let phone_jid: Jid = "15550000001@s.whatsapp.net".parse().unwrap();

        let participants = vec![
            GroupParticipantOptions::new(pn_jid.clone()).with_phone_number(phone_jid.clone()),
            GroupParticipantOptions::new(lid_jid.clone()).with_phone_number(phone_jid.clone()),
        ];

        let normalized = normalize_participants(&participants);
        assert!(normalized[0].phone_number.is_none());
        assert_eq!(normalized[0].jid, pn_jid);
        assert_eq!(normalized[1].phone_number.as_ref(), Some(&phone_jid));
    }

    #[test]
    fn test_build_create_group_node() {
        let pn_jid: Jid = "15551234567@s.whatsapp.net".parse().unwrap();
        let options = GroupCreateOptions::new("Test Subject")
            .with_participant(GroupParticipantOptions::from_phone(pn_jid))
            .with_member_link_mode(MemberLinkMode::AllMemberLink)
            .with_member_add_mode(MemberAddMode::AdminAdd);

        let node = build_create_group_node(&options);
        assert_eq!(node.tag, "create");
        assert_eq!(
            node.attrs().optional_string("subject").as_deref(),
            Some("Test Subject")
        );

        let link_mode = node.get_children_by_tag("member_link_mode").next().unwrap();
        assert_eq!(
            link_mode.content.as_ref().and_then(|c| match c {
                NodeContent::String(s) => Some(s.as_str()),
                _ => None,
            }),
            Some("all_member_link")
        );
    }

    #[test]
    fn test_create_group_hidden_presence_is_direct_child() {
        let visible = build_create_group_node(&GroupCreateOptions::new("Visible"));
        assert!(
            visible
                .get_optional_child_by_tag(&["hidden_group"])
                .is_none()
        );

        let parent: Jid = "120363000000000001@g.us".parse().unwrap();
        let hidden = GroupCreateOptions {
            linked_parent: Some(parent.clone()),
            hidden_group: true,
            ..GroupCreateOptions::new("Hidden")
        };
        let node = build_create_group_node(&hidden);
        assert!(node.get_optional_child_by_tag(&["linked_parent"]).is_some());
        assert!(node.get_optional_child_by_tag(&["hidden_group"]).is_some());
        assert_eq!(node.get_children_by_tag("hidden_group").count(), 1);
    }

    #[test]
    fn test_typed_builder() {
        let options: GroupCreateOptions = GroupCreateOptions::builder()
            .subject("My Group")
            .member_add_mode(MemberAddMode::AdminAdd)
            .build();

        assert_eq!(options.subject, "My Group");
        assert_eq!(options.member_add_mode, Some(MemberAddMode::AdminAdd));
    }

    #[test]
    fn test_set_group_description_with_id_and_prev() {
        let jid: Jid = "120363000000000001@g.us".parse().unwrap();
        let desc = GroupDescription::new("New description").unwrap();
        let spec = SetGroupDescriptionIq::new(&jid, Some(desc), Some("AABBCCDD"));
        let iq = spec.build_iq();

        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            let desc_node = &nodes[0];
            assert_eq!(desc_node.tag, "description");
            // id is random hex, just check it exists and is 8 chars
            let id = desc_node.attrs().optional_string("id").unwrap();
            assert_eq!(id.len(), 8);
            assert_eq!(
                desc_node.attrs().optional_string("prev").as_deref(),
                Some("AABBCCDD")
            );
            // Should have a <body> child
            assert!(desc_node.get_children_by_tag("body").next().is_some());
        } else {
            panic!("expected nodes content");
        }
    }

    #[test]
    fn test_set_group_description_delete() {
        let jid: Jid = "120363000000000001@g.us".parse().unwrap();
        let spec = SetGroupDescriptionIq::new(&jid, None, Some("PREV1234"));
        let iq = spec.build_iq();

        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            let desc_node = &nodes[0];
            assert_eq!(desc_node.tag, "description");
            assert_eq!(
                desc_node.attrs().optional_string("delete").as_deref(),
                Some("true")
            );
            assert_eq!(
                desc_node.attrs().optional_string("prev").as_deref(),
                Some("PREV1234")
            );
            // id should still be present
            assert!(desc_node.attrs().optional_string("id").is_some());
        } else {
            panic!("expected nodes content");
        }
    }

    #[test]
    fn test_set_group_description_without_prev_omits_the_attr() {
        let jid: Jid = "120363000000000001@g.us".parse().unwrap();
        let desc = GroupDescription::new("First description").unwrap();
        let iq = SetGroupDescriptionIq::new(&jid, Some(desc), None).build_iq();

        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("expected nodes content");
        };
        let desc_node = &nodes[0];
        assert_eq!(desc_node.attrs().optional_string("id").unwrap().len(), 8);
        assert!(
            desc_node.attrs().optional_string("prev").is_none(),
            "a group with no description must not carry a prev token"
        );
        assert!(desc_node.get_children_by_tag("body").next().is_some());
    }

    #[test]
    fn test_set_group_description_delete_without_prev_omits_the_attr() {
        let jid: Jid = "120363000000000001@g.us".parse().unwrap();
        let iq = SetGroupDescriptionIq::new(&jid, None, None).build_iq();

        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("expected nodes content");
        };
        let desc_node = &nodes[0];
        assert_eq!(
            desc_node.attrs().optional_string("delete").as_deref(),
            Some("true")
        );
        assert!(desc_node.attrs().optional_string("prev").is_none());
    }

    #[test]
    fn test_set_group_description_ids_are_distinct_per_request() {
        let jid: Jid = "120363000000000001@g.us".parse().unwrap();
        let desc = GroupDescription::new("Description").unwrap();
        let first = SetGroupDescriptionIq::new(&jid, Some(desc.clone()), Some("AABBCCDD"));
        let second = SetGroupDescriptionIq::new(&jid, Some(desc), Some("AABBCCDD"));

        assert_ne!(
            first.id, second.id,
            "each update must mint a new description id"
        );
        assert_ne!(
            first.id,
            first.prev.clone().unwrap(),
            "the new id must not reuse the token it replaces"
        );
    }

    #[test]
    fn community_leave_uses_the_requested_parents_result_in_a_batch() {
        let parent = Jid::group("123");
        let spec = LeaveCommunityIq::new(&parent).unwrap();
        for (error, expected) in [
            (None, Some(200)),
            (Some("403"), Some(403)),
            (Some("bad"), None),
        ] {
            let other = NodeBuilder::new("linked_groups")
                .attr("parent_group_jid", Jid::group("456"))
                .attr("error", "500")
                .build();
            let mut row = NodeBuilder::new("linked_groups").attr("parent_group_jid", &parent);
            if let Some(code) = error {
                row = row.attr("error", code);
            }
            let leave = NodeBuilder::new("leave")
                .children([other, row.build()])
                .build();
            let iq = result_iq("g.us", vec![leave]);
            let result = spec.parse_response(&iq.as_node_ref());
            match expected {
                Some(code) => assert_eq!(result.unwrap(), code),
                None => assert!(matches!(
                    result,
                    Err(GroupNodeError::InvalidCommunityLeaveResult)
                )),
            }
        }
    }

    #[test]
    fn community_request_types_reject_non_group_targets() {
        let user = Jid::lid("123");
        let group = Jid::group("123");
        assert!(matches!(
            LeaveCommunityIq::new(&user),
            Err(GroupNodeError::InvalidGroupTarget)
        ));
        assert!(matches!(
            SetAllowSubgroupSuggestionsIq::new(&user, true),
            Err(GroupNodeError::InvalidGroupTarget)
        ));
        assert!(matches!(
            JoinLinkedGroupIq::new(&group, &user).with_kind(LinkedGroupJoinKind::Regular),
            Err(GroupNodeError::InvalidGroupTarget)
        ));
        assert!(matches!(
            JoinLinkedGroupIq::new(&user, &group).with_kind(LinkedGroupJoinKind::Regular),
            Err(GroupNodeError::InvalidGroupTarget)
        ));
    }

    #[test]
    fn test_leave_group_iq() {
        let jid: Jid = "120363000000000001@g.us".parse().unwrap();
        let spec = LeaveGroupIq::new(&jid);
        let iq = spec.build_iq();

        assert_eq!(iq.namespace, GROUP_IQ_NAMESPACE);
        assert_eq!(iq.query_type, InfoQueryType::Set);
        // Leave goes to g.us, not the group JID
        assert_eq!(iq.to.server, Server::Group);
    }

    #[test]
    fn test_add_participants_iq() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let p1: Jid = "1234567890@s.whatsapp.net".parse().unwrap();
        let p2: Jid = "9876543210@s.whatsapp.net".parse().unwrap();
        let spec = AddParticipantsIq::new(&group, &[p1, p2]);
        let iq = spec.build_iq();

        assert_eq!(iq.namespace, GROUP_IQ_NAMESPACE);
        assert_eq!(iq.to, group);

        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            let add_node = &nodes[0];
            assert_eq!(add_node.tag, "add");
            let participants: Vec<_> = add_node.get_children_by_tag("participant").collect();
            assert_eq!(participants.len(), 2);
        } else {
            panic!("expected nodes content");
        }
    }

    #[test]
    fn test_add_participants_with_options_privacy() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let p1 = GroupParticipantOptions {
            jid: "1234567890@s.whatsapp.net".parse().unwrap(),
            phone_number: None,
            privacy: Some(vec![0xDE, 0xAD, 0xBE, 0xEF]),
        };
        let spec = AddParticipantsIq::with_options(&group, vec![p1]);
        let iq = spec.build_iq();

        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            let add_node = &nodes[0];
            assert_eq!(add_node.tag, "add");

            let participants: Vec<_> = add_node.get_children_by_tag("participant").collect();
            assert_eq!(participants.len(), 1);

            let privacy_children: Vec<_> = participants[0].get_children_by_tag("privacy").collect();
            assert_eq!(privacy_children.len(), 1, "expected a <privacy> child node");

            match &privacy_children[0].content {
                Some(NodeContent::String(s)) => assert_eq!(s, "deadbeef"),
                other => panic!("expected String content in <privacy>, got: {:?}", other),
            }
        } else {
            panic!("expected nodes content");
        }
    }

    #[test]
    fn test_add_participants_with_options_no_privacy() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let p1 = GroupParticipantOptions {
            jid: "1234567890@s.whatsapp.net".parse().unwrap(),
            phone_number: None,
            privacy: None,
        };
        let spec = AddParticipantsIq::with_options(&group, vec![p1]);
        let iq = spec.build_iq();

        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            let add_node = &nodes[0];
            assert_eq!(add_node.tag, "add");

            let participants: Vec<_> = add_node.get_children_by_tag("participant").collect();
            assert_eq!(participants.len(), 1);

            let privacy_children: Vec<_> = participants[0].get_children_by_tag("privacy").collect();
            assert!(
                privacy_children.is_empty(),
                "expected no <privacy> child when privacy is None"
            );
        } else {
            panic!("expected nodes content");
        }
    }

    #[test]
    fn test_add_participants_strips_phone_number_for_pn_jid() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let pn_jid: Jid = "1234567890@s.whatsapp.net".parse().unwrap();
        // PN JID with phone_number set: build_iq should strip it
        let p1 = GroupParticipantOptions::new(pn_jid.clone())
            .with_phone_number("9876543210@s.whatsapp.net".parse().unwrap());
        let spec = AddParticipantsIq::with_options(&group, vec![p1]);
        let iq = spec.build_iq();

        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            let add_node = &nodes[0];
            let participants: Vec<_> = add_node.get_children_by_tag("participant").collect();
            assert_eq!(participants.len(), 1);
            assert!(
                participants[0]
                    .attrs()
                    .optional_string("phone_number")
                    .is_none(),
                "phone_number should be stripped for non-LID JIDs"
            );
        } else {
            panic!("expected nodes content");
        }
    }

    #[test]
    fn test_remove_participants_including_linked_groups_iq() {
        let parent: Jid = "120363000000000001@g.us".parse().unwrap();
        let participant: Jid = "1234567890@s.whatsapp.net".parse().unwrap();
        let spec = RemoveParticipantsIncludingLinkedGroupsIq::new(&parent, &[participant]);
        let iq = spec.build_iq();

        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes[0].tag, "remove");
            assert_eq!(
                nodes[0].attrs().optional_string("linked_groups").as_deref(),
                Some("true")
            );
            assert_eq!(nodes[0].get_children_by_tag("participant").count(), 1);
        } else {
            panic!("expected nodes content");
        }
    }

    #[test]
    fn test_promote_demote_iq() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let p1: Jid = "1234567890@s.whatsapp.net".parse().unwrap();

        let promote = PromoteParticipantsIq::new(&group, std::slice::from_ref(&p1));
        let iq = promote.build_iq();
        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes[0].tag, "promote");
        } else {
            panic!("expected nodes content");
        }

        let promote_response = NodeBuilder::new("iq")
            .children([NodeBuilder::new("promote")
                .children([NodeBuilder::new("participant")
                    .attr("jid", &p1)
                    .attr("type", "admin")
                    .build()])
                .build()])
            .build();
        let promoted = promote
            .parse_response(&promote_response.as_node_ref())
            .unwrap();
        assert_eq!(promoted.len(), 1);
        assert_eq!(promoted[0].jid, p1);
        assert_eq!(promoted[0].status.as_deref(), Some("admin"));

        let demote = DemoteParticipantsIq::new(&group, std::slice::from_ref(&p1));
        let iq = demote.build_iq();
        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes[0].tag, "demote");
        } else {
            panic!("expected nodes content");
        }

        let demote_response = NodeBuilder::new("iq")
            .children([NodeBuilder::new("demote")
                .children([NodeBuilder::new("participant").attr("jid", &p1).build()])
                .build()])
            .build();
        let demoted = demote
            .parse_response(&demote_response.as_node_ref())
            .unwrap();
        assert_eq!(demoted.len(), 1);
        assert!(demoted[0].is_ok());
    }

    #[test]
    fn test_get_group_invite_link_iq() {
        let jid: Jid = "120363000000000001@g.us".parse().unwrap();
        let spec = GetGroupInviteLinkIq::new(&jid, false);
        let iq = spec.build_iq();

        assert_eq!(iq.query_type, InfoQueryType::Get);
        assert_eq!(iq.to, jid);

        // With reset=true it should be a SET
        let reset_spec = GetGroupInviteLinkIq::new(&jid, true);
        assert_eq!(reset_spec.build_iq().query_type, InfoQueryType::Set);
    }

    #[test]
    fn test_get_group_invite_link_parse_response() {
        let jid: Jid = "120363000000000001@g.us".parse().unwrap();
        let spec = GetGroupInviteLinkIq::new(&jid, false);

        let response = NodeBuilder::new("response")
            .children([NodeBuilder::new("invite")
                .attr("code", "AbCdEfGhIjKl")
                .build()])
            .build();

        let result = spec.parse_response(&response.as_node_ref()).unwrap();
        assert_eq!(result, "https://chat.whatsapp.com/AbCdEfGhIjKl");
    }

    #[test]
    fn test_participant_change_response_parse_with_type() {
        let node = NodeBuilder::new("participant")
            .attr("jid", "1234567890@s.whatsapp.net")
            .attr("type", "200")
            .build();

        let result = ParticipantChangeResponse::try_from_node(&node).unwrap();
        assert_eq!(result.jid.user, "1234567890");
        assert_eq!(result.status, Some("200".to_string()));
        assert!(result.is_ok());
    }

    #[test]
    fn test_participant_change_response_parse_without_type() {
        let node = NodeBuilder::new("participant")
            .attr("jid", "1234567890@s.whatsapp.net")
            .build();

        let result = ParticipantChangeResponse::try_from_node(&node).unwrap();
        assert_eq!(result.status, None);
        assert_eq!(result.error, None);
        assert!(result.is_ok());
    }

    #[test]
    fn test_participant_change_response_parse_error() {
        let node = NodeBuilder::new("participant")
            .attr("jid", "1234567890@s.whatsapp.net")
            .attr("error", "403")
            .build();

        let result = ParticipantChangeResponse::try_from_node(&node).unwrap();
        assert_eq!(result.error.as_deref(), Some("403"));
        assert!(!result.is_ok());
    }

    #[test]
    fn test_participant_change_response_parse_mixins() {
        let node = NodeBuilder::new("participant")
            .attr("jid", "100000000000001@lid")
            .attr("phone_number", "15555550100@s.whatsapp.net")
            .attr("username", "example_user")
            .build();

        let result = ParticipantChangeResponse::try_from_node(&node).unwrap();
        assert!(result.is_ok());
        assert_eq!(
            result.phone_number.as_ref().map(|j| j.user.as_str()),
            Some("15555550100")
        );
        assert_eq!(result.username.as_deref(), Some("example_user"));
    }

    #[test]
    fn test_participant_change_response_parses_add_request_on_403() {
        // WAWebInGroupsParticipantRequestCodeCanBeSentMixin: on error="403"
        // the server returns the V4 invite token in <add_request code=... expiration=N/>.
        let node = NodeBuilder::new("participant")
            .attr("jid", "5511999999999@s.whatsapp.net")
            .attr("error", "403")
            .children([NodeBuilder::new("add_request")
                .attr("code", "ABC123DEF")
                .attr("expiration", "1735689600")
                .build()])
            .build();

        let result = ParticipantChangeResponse::try_from_node(&node).unwrap();
        assert_eq!(result.error.as_deref(), Some("403"));
        let ar = result
            .add_request
            .expect("403 response must carry the add_request token");
        assert_eq!(ar.code, "ABC123DEF");
        assert_eq!(ar.expiration, 1735689600);
    }

    #[test]
    fn test_participant_change_response_no_add_request_on_success() {
        let node = NodeBuilder::new("participant")
            .attr("jid", "5511999999999@s.whatsapp.net")
            .build();
        let result = ParticipantChangeResponse::try_from_node(&node).unwrap();
        assert!(result.add_request.is_none());
    }

    #[test]
    fn test_participant_change_response_rejects_missing_jid() {
        let node = NodeBuilder::new("participant").attr("error", "403").build();
        let err = ParticipantChangeResponse::try_from_node(&node)
            .expect_err("missing jid must be a hard error");
        assert!(err.to_string().contains("missing required 'jid' attribute"));
    }

    #[test]
    fn test_participant_change_response_rejects_malformed_add_request() {
        // <add_request> present but no code → hard error.
        let node = NodeBuilder::new("participant")
            .attr("jid", "5511999999999@s.whatsapp.net")
            .attr("error", "403")
            .children([NodeBuilder::new("add_request")
                .attr("expiration", "1735689600")
                .build()])
            .build();
        let err = ParticipantChangeResponse::try_from_node(&node)
            .expect_err("missing add_request code must be a hard error");
        assert!(err.to_string().contains("missing required 'code'"));

        // <add_request> with non-numeric expiration → hard error.
        let node = NodeBuilder::new("participant")
            .attr("jid", "5511999999999@s.whatsapp.net")
            .attr("error", "403")
            .children([NodeBuilder::new("add_request")
                .attr("code", "ABC")
                .attr("expiration", "not-a-number")
                .build()])
            .build();
        let err = ParticipantChangeResponse::try_from_node(&node)
            .expect_err("non-u64 expiration must be a hard error");
        assert!(err.to_string().contains("'expiration' is not a u64"));
    }

    #[test]
    fn test_set_group_locked_iq() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();

        let lock = SetGroupLockedIq::lock(&group);
        let iq = lock.build_iq();
        assert_eq!(iq.query_type, InfoQueryType::Set);
        assert_eq!(iq.to, group);
        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes[0].tag, "locked");
        } else {
            panic!("expected nodes content");
        }

        let unlock = SetGroupLockedIq::unlock(&group);
        let iq = unlock.build_iq();
        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes[0].tag, "unlocked");
        } else {
            panic!("expected nodes content");
        }
    }

    #[test]
    fn test_set_group_announcement_iq() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();

        let announce = SetGroupAnnouncementIq::announce(&group);
        let iq = announce.build_iq();
        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes[0].tag, "announcement");
        } else {
            panic!("expected nodes content");
        }

        let not_announce = SetGroupAnnouncementIq::unannounce(&group);
        let iq = not_announce.build_iq();
        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes[0].tag, "not_announcement");
        } else {
            panic!("expected nodes content");
        }
    }

    #[test]
    fn test_set_group_ephemeral_iq() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();

        let enable = SetGroupEphemeralIq::enable(&group, NonZeroU32::new(86400).unwrap());
        let iq = enable.build_iq();
        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes[0].tag, "ephemeral");
            assert_eq!(
                nodes[0].attrs().optional_string("expiration").as_deref(),
                Some("86400")
            );
        } else {
            panic!("expected nodes content");
        }

        let disable = SetGroupEphemeralIq::disable(&group);
        let iq = disable.build_iq();
        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes[0].tag, "not_ephemeral");
        } else {
            panic!("expected nodes content");
        }
    }

    #[test]
    fn test_set_group_ephemeral_iq_with_trigger() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let with_trigger =
            SetGroupEphemeralIq::enable_with_trigger(&group, NonZeroU32::new(604800).unwrap(), 7);
        let iq = with_trigger.build_iq();
        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("expected nodes content");
        };
        let mut attrs = nodes[0].attrs();
        assert_eq!(
            attrs.optional_string("expiration").as_deref(),
            Some("604800")
        );
        assert_eq!(attrs.optional_string("trigger").as_deref(), Some("7"));
    }

    #[test]
    fn test_set_group_ephemeral_iq_accepts_trigger_at_max() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        // Boundary: trigger == EPHEMERAL_TRIGGER_MAX must succeed.
        let _iq = SetGroupEphemeralIq::enable_with_trigger(
            &group,
            NonZeroU32::new(86400).unwrap(),
            EPHEMERAL_TRIGGER_MAX,
        );
    }

    #[test]
    #[should_panic(expected = "ephemeral trigger must be in 0..=20")]
    fn test_set_group_ephemeral_iq_rejects_trigger_above_max() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let _ = SetGroupEphemeralIq::enable_with_trigger(
            &group,
            NonZeroU32::new(86400).unwrap(),
            EPHEMERAL_TRIGGER_MAX + 1,
        );
    }

    #[test]
    fn test_set_group_ephemeral_iq_without_trigger_omits_attr() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let iq = SetGroupEphemeralIq::enable(&group, NonZeroU32::new(86400).unwrap()).build_iq();
        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("expected nodes content");
        };
        assert!(
            nodes[0].attrs().optional_string("trigger").is_none(),
            "default enable() must not emit a trigger attribute"
        );
    }

    #[test]
    fn test_set_group_ephemeral_iq_skips_out_of_range_trigger_in_build_iq() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        // Bypass the constructor and write directly to mimic a caller that
        // sets the public field to an invalid value.
        let mut iq_spec = SetGroupEphemeralIq::enable(&group, NonZeroU32::new(86400).unwrap());
        iq_spec.trigger = Some(EPHEMERAL_TRIGGER_MAX + 1);
        let iq = iq_spec.build_iq();
        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("expected nodes content");
        };
        assert!(
            nodes[0].attrs().optional_string("trigger").is_none(),
            "out-of-range trigger must be dropped on the wire"
        );
    }

    #[test]
    fn test_set_group_membership_approval_iq() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();

        let spec = SetGroupMembershipApprovalIq::new(&group, MembershipApprovalMode::On);
        let iq = spec.build_iq();
        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes[0].tag, "membership_approval_mode");
            let join = nodes[0].get_children_by_tag("group_join").next().unwrap();
            assert!(join.attrs.get("state").is_some_and(|v| v == "on"));
        } else {
            panic!("expected nodes content");
        }
    }

    // -----------------------------------------------------------------------
    // Community IQ spec tests
    // -----------------------------------------------------------------------

    #[test]
    fn overview_participating_request_omits_participants_and_description() {
        let node = GroupParticipatingRequest::overview().into_node();
        assert!(node.get_optional_child("participants").is_none());
        assert!(node.get_optional_child("description").is_none());
        let full = GroupParticipatingRequest::new().into_node();
        assert!(full.get_optional_child("participants").is_some());
        assert!(full.get_optional_child("description").is_some());
    }

    #[test]
    fn overview_parser_rejects_malformed_linked_parent() {
        for linked_parent in [
            NodeBuilder::new("linked_parent").build(),
            NodeBuilder::new("linked_parent")
                .attr("jid", "not-a-jid")
                .build(),
        ] {
            let node = NodeBuilder::new("group")
                .attr("id", "120363000000000041@g.us")
                .children([linked_parent])
                .build();
            assert!(
                GroupOverviewData::try_from_node(&node).is_err(),
                "malformed linked_parent must not be treated as standalone"
            );
        }
    }

    #[test]
    fn overview_parser_ignores_malformed_participants() {
        // A `<participant>` without `jid`: the full parser rejects it, the
        // slim overview parser skips it and still succeeds.
        let node = NodeBuilder::new("group")
            .attr("id", "120363000000000041@g.us")
            .attr("subject", "Overview probe")
            .children([NodeBuilder::new("participant").build()])
            .build();
        let overview = GroupOverviewData::try_from_node(&node).unwrap();
        assert_eq!(overview.subject.as_deref(), Some("Overview probe"));
        let full_err = GroupMetadataResponse::try_from_node(&node).unwrap_err();
        assert!(full_err.to_string().contains("jid"));
    }

    #[test]
    fn overview_participating_combines_groups_and_communities() {
        // Both containers present: the overview list must contain both,
        // with `<communities>` entries marked as parent groups.
        let response = NodeBuilder::new("iq")
            .children([
                NodeBuilder::new("groups")
                    .children([NodeBuilder::new("group")
                        .attr("id", "120363000000000041@g.us")
                        .attr("subject", "Regular group")
                        .build()])
                    .build(),
                NodeBuilder::new("communities")
                    .children([NodeBuilder::new("community")
                        .attr("id", "120363000000000042@g.us")
                        .attr("subject", "Parent group")
                        .build()])
                    .build(),
            ])
            .build();
        let overviews = GroupParticipatingOverviewIq::new()
            .parse_response(&response.as_node_ref())
            .unwrap()
            .groups;
        assert_eq!(overviews.len(), 2);
        assert_eq!(overviews[0].subject.as_deref(), Some("Regular group"));
        assert!(!overviews[0].is_parent_group);
        assert_eq!(overviews[1].subject.as_deref(), Some("Parent group"));
        assert!(overviews[1].is_parent_group);
    }

    #[test]
    fn batch_group_parsers_reject_unexpected_error_codes() {
        let response = NodeBuilder::new("iq")
            .children([NodeBuilder::new("groups")
                .children([NodeBuilder::new("group")
                    .attr("id", "120363000000000041@g.us")
                    .attr("error", "500")
                    .build()])
                .build()])
            .build();
        let response = response.as_node_ref();

        let metadata_error = BatchGetGroupInfoIq::new(&[])
            .parse_response(&response)
            .unwrap_err();
        assert!(
            metadata_error
                .to_string()
                .contains("unexpected batch group error code '500'")
        );

        let overview_error = BatchGetGroupOverviewIq::new(&[])
            .parse_response(&response)
            .unwrap_err();
        assert!(
            overview_error
                .to_string()
                .contains("unexpected batch group error code '500'")
        );
    }

    #[test]
    fn both_group_batches_require_protocol_truncated_size() {
        let parse = |truncated: &str, size: Option<&str>| {
            let mut group = NodeBuilder::new("group")
                .attr("id", "120363000000000042@g.us")
                .attr("truncated", truncated);
            if let Some(size) = size {
                group = group.attr("size", size);
            }
            let response = NodeBuilder::new("iq")
                .children([NodeBuilder::new("groups").children([group.build()]).build()])
                .build();
            let node = response.as_node_ref();
            let overview = BatchGetGroupOverviewIq::new(&[]).parse_response(&node);
            let metadata = BatchGetGroupInfoIq::new(&[]).parse_response(&node);
            assert_eq!(overview.is_ok(), metadata.is_ok());
            if let Ok(items) = &metadata {
                assert!(matches!(
                    items.as_slice(),
                    [BatchGroupMetadataResult::Truncated { size: 42, .. }]
                ));
            }
            overview
        };

        let results = parse("true", Some("42")).unwrap();
        assert!(matches!(
            results.as_slice(),
            [BatchGroupOverviewResult::Truncated { size: 42, .. }]
        ));
        assert!(parse("true", None).is_err());
        assert!(parse("not-a-boolean", None).is_err());
        assert!(parse("true", Some("not-a-number")).is_err());
        assert!(
            parse(
                "true",
                Some(&(GROUP_INFO_PARTICIPANT_LIMIT + 1).to_string())
            )
            .is_err()
        );
    }

    #[test]
    fn overview_batch_parses_slim_without_participants() {
        let response = NodeBuilder::new("iq")
            .children([NodeBuilder::new("groups")
                .children([NodeBuilder::new("group")
                    .attr("id", "120363000000000041@g.us")
                    .attr("subject", "Batch probe")
                    .attr("size", "5")
                    .children([NodeBuilder::new("participant").build()])
                    .build()])
                .build()])
            .build();
        let results = BatchGetGroupOverviewIq::new(&[])
            .parse_response(&response.as_node_ref())
            .unwrap();
        assert_eq!(results.len(), 1);
        match &results[0] {
            BatchGroupOverviewResult::Full(info) => {
                assert_eq!(info.subject.as_deref(), Some("Batch probe"));
                assert_eq!(info.size, Some(5));
            }
            other => panic!("expected Full, got {other:?}"),
        }
    }

    #[test]
    fn participating_groups_accepts_current_and_legacy_envelopes() {
        let spec = GroupParticipatingIq::new();
        for (container_tag, item_tag) in [("groups", "group"), ("communities", "community")] {
            let response = NodeBuilder::new("iq")
                .children([NodeBuilder::new(container_tag)
                    .children([NodeBuilder::new(item_tag)
                        .attr("id", "120363000000000041@g.us")
                        .attr("subject", "Fictitious parent")
                        .children([NodeBuilder::new("parent").build()])
                        .build()])
                    .build()])
                .build();

            let groups = spec.parse_response(&response.as_node_ref()).unwrap().groups;
            assert_eq!(groups.len(), 1);
            assert!(groups[0].is_parent_group);
        }
    }

    #[test]
    fn participating_refresh_keeps_truncated_entries_truncated() {
        let response = NodeBuilder::new("iq")
            .children([NodeBuilder::new("groups")
                .children([
                    NodeBuilder::new("group")
                        .attr("id", "120363000000000043@g.us")
                        .attr("subject", "Full group")
                        .children([NodeBuilder::new("participant")
                            .attr("jid", "1555000043@s.whatsapp.net")
                            .build()])
                        .build(),
                    NodeBuilder::new("group")
                        .attr("id", "120363000000000044@g.us")
                        .attr("truncated", "true")
                        .attr("size", "42")
                        .build(),
                ])
                .build()])
            .build();

        let entries = GroupParticipatingRefreshIq::new()
            .parse_response(&response.as_node_ref())
            .unwrap();
        assert_eq!(entries.len(), 2);
        match &entries[0] {
            BatchGroupMetadataResult::Full(info) => {
                assert_eq!(info.participants.len(), 1);
            }
            other => panic!("expected Full, got {other:?}"),
        }
        assert!(matches!(
            &entries[1],
            BatchGroupMetadataResult::Truncated {
                size: 42,
                is_parent_group: false,
                ..
            }
        ));

        // The generic participating parser still folds the truncated entry
        // into a full group; the refresh spec is the only one that keeps the
        // truncation visible.
        let generic = GroupParticipatingIq::new()
            .parse_response(&response.as_node_ref())
            .unwrap();
        assert_eq!(generic.groups.len(), 2);
        assert!(generic.groups[1].participants.is_empty());
    }

    #[test]
    fn participating_refresh_requires_the_protocol_truncated_size() {
        let parse = |size: Option<u32>| {
            let mut group = NodeBuilder::new("group")
                .attr("id", "120363000000000045@g.us")
                .attr("truncated", "true");
            if let Some(size) = size {
                group = group.attr("size", size.to_string());
            }
            let response = NodeBuilder::new("iq")
                .children([NodeBuilder::new("groups").children([group.build()]).build()])
                .build();
            GroupParticipatingRefreshIq::new().parse_response(&response.as_node_ref())
        };

        assert!(matches!(
            parse(Some(42)).unwrap().as_slice(),
            [BatchGroupMetadataResult::Truncated { size: 42, .. }]
        ));
        assert!(parse(None).is_err(), "truncated without size must fail");
        assert!(
            parse(Some(GROUP_INFO_PARTICIPANT_LIMIT + 1)).is_err(),
            "an oversized truncated size must fail like the batch parser"
        );
    }

    #[test]
    fn participating_refresh_combines_groups_and_communities() {
        let response = NodeBuilder::new("iq")
            .children([
                NodeBuilder::new("groups")
                    .children([NodeBuilder::new("group")
                        .attr("id", "120363000000000046@g.us")
                        .attr("subject", "Regular group")
                        .build()])
                    .build(),
                NodeBuilder::new("communities")
                    .children([NodeBuilder::new("community")
                        .attr("id", "120363000000000047@g.us")
                        .attr("subject", "Parent group")
                        .build()])
                    .build(),
            ])
            .build();

        let entries = GroupParticipatingRefreshIq::new()
            .parse_response(&response.as_node_ref())
            .unwrap();
        assert_eq!(entries.len(), 2);
        match &entries[1] {
            BatchGroupMetadataResult::Full(info) => {
                assert!(info.is_parent_group, "communities are parent groups");
            }
            other => panic!("expected Full, got {other:?}"),
        }
    }

    #[test]
    fn participating_refresh_truncated_community_keeps_parent_flag() {
        let response = NodeBuilder::new("iq")
            .children([NodeBuilder::new("communities")
                .children([NodeBuilder::new("community")
                    .attr("id", "120363000000000048@g.us")
                    .attr("truncated", "true")
                    .attr("size", "42")
                    .build()])
                .build()])
            .build();
        let entries = GroupParticipatingRefreshIq::new()
            .parse_response(&response.as_node_ref())
            .unwrap();
        assert!(matches!(
            entries.as_slice(),
            [BatchGroupMetadataResult::Truncated {
                size: 42,
                is_parent_group: true,
                ..
            }]
        ));
    }

    #[test]
    fn participating_refresh_empty_container_is_an_empty_list() {
        let response = NodeBuilder::new("iq")
            .children([NodeBuilder::new("groups").build()])
            .build();
        let entries = GroupParticipatingRefreshIq::new()
            .parse_response(&response.as_node_ref())
            .unwrap();
        assert!(entries.is_empty());
    }

    #[test]
    fn participating_refresh_rejects_non_node_list_content() {
        for container in [
            NodeBuilder::new("groups")
                .bytes(b"not nodes".to_vec())
                .build(),
            NodeBuilder::new("groups")
                .string_content("not nodes")
                .build(),
            NodeBuilder::new("communities")
                .bytes(b"not nodes".to_vec())
                .build(),
        ] {
            let response = NodeBuilder::new("iq").children([container]).build();
            let error = GroupParticipatingRefreshIq::new()
                .parse_response(&response.as_node_ref())
                .unwrap_err();
            assert!(
                error.to_string().contains("missing <"),
                "non-node list content must not read as an empty list: {error}"
            );
        }
    }

    #[test]
    fn participating_refresh_returns_rows_from_every_container() {
        // Duplicate containers and mixed direct/container forms must not
        // hide rows from the caller's duplicate validation.
        let duplicate_containers = NodeBuilder::new("iq")
            .children([
                NodeBuilder::new("groups")
                    .children([NodeBuilder::new("group")
                        .attr("id", "120363000000000050@g.us")
                        .attr("subject", "First")
                        .build()])
                    .build(),
                NodeBuilder::new("groups")
                    .children([NodeBuilder::new("group")
                        .attr("id", "120363000000000050@g.us")
                        .attr("subject", "Second")
                        .build()])
                    .build(),
            ])
            .build();
        let entries = GroupParticipatingRefreshIq::new()
            .parse_response(&duplicate_containers.as_node_ref())
            .unwrap();
        assert_eq!(entries.len(), 2, "both container rows are returned");

        let mixed_forms = NodeBuilder::new("iq")
            .children([
                NodeBuilder::new("group")
                    .attr("id", "120363000000000051@g.us")
                    .attr("subject", "Direct")
                    .build(),
                NodeBuilder::new("groups")
                    .children([NodeBuilder::new("group")
                        .attr("id", "120363000000000052@g.us")
                        .attr("subject", "Container")
                        .build()])
                    .build(),
            ])
            .build();
        let entries = GroupParticipatingRefreshIq::new()
            .parse_response(&mixed_forms.as_node_ref())
            .unwrap();
        assert_eq!(
            entries.len(),
            2,
            "direct and container rows are both returned"
        );
    }

    #[test]
    fn participating_refresh_rejects_populated_container_without_recognized_rows() {
        for container in [
            NodeBuilder::new("groups")
                .children([NodeBuilder::new("unexpected").build()])
                .build(),
            NodeBuilder::new("communities")
                .children([NodeBuilder::new("unexpected").build()])
                .build(),
        ] {
            let response = NodeBuilder::new("iq").children([container]).build();
            let error = GroupParticipatingRefreshIq::new()
                .parse_response(&response.as_node_ref())
                .unwrap_err();
            assert!(
                error.to_string().contains("missing <"),
                "a populated container with no recognized rows is not an empty list: {error}"
            );
        }
    }

    #[test]
    fn participating_refresh_without_a_participating_shape_fails() {
        let response = NodeBuilder::new("iq").build();
        let error = GroupParticipatingRefreshIq::new()
            .parse_response(&response.as_node_ref())
            .unwrap_err();
        assert!(
            error.to_string().contains("missing <groups>"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn batch_get_group_info_collects_rows_from_every_groups_container() {
        let group = "120363000000000060@g.us";
        let forbidden = NodeBuilder::new("group")
            .attr("id", group)
            .attr("error", "403")
            .build();
        let response = NodeBuilder::new("iq")
            .children([
                NodeBuilder::new("groups")
                    .children([NodeBuilder::new("group")
                        .attr("id", group)
                        .attr("subject", "Full group")
                        .build()])
                    .build(),
                NodeBuilder::new("groups").children([forbidden]).build(),
            ])
            .build();

        let spec = BatchGetGroupInfoIq::new(&[]);
        let entries = spec.parse_response(&response.as_node_ref()).unwrap();
        assert_eq!(entries.len(), 2, "both container rows are returned");
        assert!(matches!(entries[0], BatchGroupMetadataResult::Full(_)));
        assert!(matches!(
            &entries[1],
            BatchGroupMetadataResult::Forbidden(id) if id.to_string() == group
        ));

        let single = NodeBuilder::new("iq")
            .children([NodeBuilder::new("groups")
                .children([NodeBuilder::new("group").attr("id", group).build()])
                .build()])
            .build();
        let entries = spec.parse_response(&single.as_node_ref()).unwrap();
        assert_eq!(entries.len(), 1, "a single container stays valid");
    }

    #[test]
    fn test_build_create_community_node() {
        let options = GroupCreateOptions {
            subject: "My Community".to_string(),
            is_parent: true,
            closed: true,
            allow_non_admin_sub_group_creation: true,
            create_general_chat: true,
            ..GroupCreateOptions::new("My Community")
        };

        let node = build_create_group_node(&options);
        assert_eq!(node.tag, "create");

        // Should have <parent default_membership_approval_mode="request_required"/>
        let parent = node.get_children_by_tag("parent").next().unwrap();
        assert_eq!(
            parent
                .attrs()
                .optional_string("default_membership_approval_mode")
                .as_deref(),
            Some("request_required")
        );

        assert!(
            node.get_children_by_tag("allow_non_admin_sub_group_creation")
                .next()
                .is_some()
        );
        assert!(
            node.get_children_by_tag("create_general_chat")
                .next()
                .is_some()
        );
    }

    #[test]
    fn test_build_create_non_community_omits_parent() {
        let options = GroupCreateOptions {
            subject: "Regular Group".to_string(),
            is_parent: false,
            ..GroupCreateOptions::new("Regular Group")
        };

        let node = build_create_group_node(&options);
        assert!(
            node.get_children_by_tag("parent").next().is_none(),
            "non-community group should not have <parent>"
        );
    }

    #[test]
    fn test_link_subgroups_iq_build() {
        let parent: Jid = "120363000000000001@g.us".parse().unwrap();
        let sub: Jid = "120363000000000002@g.us".parse().unwrap();

        let spec = LinkSubgroupsIq::new(&parent, std::slice::from_ref(&sub));
        let iq = spec.build_iq();

        assert_eq!(iq.to, parent);
        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            let links = &nodes[0];
            assert_eq!(links.tag, "links");
            let link = links.get_children_by_tag("link").next().unwrap();
            assert_eq!(
                link.attrs().optional_string("link_type").as_deref(),
                Some("sub_group")
            );
            let group = link.get_children_by_tag("group").next().unwrap();
            assert_eq!(group.attrs().optional_jid("jid"), Some(sub));
        } else {
            panic!("expected nodes content");
        }
    }

    #[test]
    fn test_link_subgroups_iq_build_mixes_visibility_per_group() {
        let parent: Jid = "120363000000000001@g.us".parse().unwrap();
        let visible: Jid = "120363000000000002@g.us".parse().unwrap();
        let hidden: Jid = "120363000000000003@g.us".parse().unwrap();
        let spec = LinkSubgroupsIq::new_with_groups(
            &parent,
            &[
                LinkSubgroup::visible(visible.clone()),
                LinkSubgroup::hidden(hidden.clone()),
            ],
        );
        let iq = spec.build_iq();
        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("expected nodes content");
        };
        let link = nodes[0].get_children_by_tag("link").next().unwrap();
        let mut groups = link.get_children_by_tag("group");
        let visible_node = groups.next().unwrap();
        let hidden_node = groups.next().unwrap();
        assert_eq!(visible_node.attrs().optional_jid("jid"), Some(visible));
        assert!(
            visible_node
                .get_optional_child_by_tag(&["hidden_group"])
                .is_none()
        );
        assert_eq!(hidden_node.attrs().optional_jid("jid"), Some(hidden));
        assert!(
            hidden_node
                .get_optional_child_by_tag(&["hidden_group"])
                .is_some()
        );
    }

    #[test]
    fn test_link_subgroups_iq_parse_response() {
        let parent: Jid = "120363000000000001@g.us".parse().unwrap();
        let sub: Jid = "120363000000000002@g.us".parse().unwrap();

        let response = NodeBuilder::new("iq")
            .children([NodeBuilder::new("links")
                .children([NodeBuilder::new("link")
                    .attr("link_type", "sub_group")
                    .children([NodeBuilder::new("group")
                        .attr("jid", sub.to_string())
                        .build()])
                    .build()])
                .build()])
            .build();

        let spec = LinkSubgroupsIq::new(&parent, std::slice::from_ref(&sub));
        let result = spec.parse_response(&response.as_node_ref()).unwrap();
        assert_eq!(result.groups.len(), 1);
        assert_eq!(result.groups[0].jid, sub);
        assert!(result.groups[0].error.is_none());
    }

    #[test]
    fn link_subgroups_missing_links_preserves_parser_cause() {
        let parent = Jid::new("120363000000000001", Server::Group);
        let response = NodeBuilder::new("iq").build();
        let error = LinkSubgroupsIq::new(&parent, &[])
            .parse_response(&response.as_node_ref())
            .unwrap_err();
        let source = std::error::Error::source(&error).unwrap();
        assert!(matches!(
            source.downcast_ref::<crate::iq::node::IqParseError>(),
            Some(crate::iq::node::IqParseError::MissingChild { tag }) if tag == "links"
        ));
        let binary = GroupNodeError::from(wacore_binary::BinaryError::MissingAttr("id".into()));
        assert!(
            std::error::Error::source(&binary)
                .unwrap()
                .is::<wacore_binary::BinaryError>()
        );
        let context =
            GroupNodeError::from(super::super::contextual::IqResponseError::MissingChild {
                tag: "group",
            });
        assert!(
            std::error::Error::source(&context)
                .unwrap()
                .is::<super::super::contextual::IqResponseError>()
        );
    }

    #[test]
    fn test_unlink_subgroups_iq_build() {
        let parent: Jid = "120363000000000001@g.us".parse().unwrap();
        let sub: Jid = "120363000000000002@g.us".parse().unwrap();

        let spec = UnlinkSubgroupsIq::new(&parent, std::slice::from_ref(&sub), true);
        let iq = spec.build_iq();

        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            let unlink = &nodes[0];
            assert_eq!(unlink.tag, "unlink");
            assert_eq!(
                unlink.attrs().optional_string("unlink_type").as_deref(),
                Some("sub_group")
            );
            let group = unlink.get_children_by_tag("group").next().unwrap();
            assert_eq!(group.attrs().optional_jid("jid"), Some(sub));
            assert_eq!(
                group
                    .attrs()
                    .optional_string("remove_orphaned_members")
                    .as_deref(),
                Some("true")
            );
        } else {
            panic!("expected nodes content");
        }
    }

    #[test]
    fn test_unlink_subgroups_iq_parse_response_with_error() {
        let parent: Jid = "120363000000000001@g.us".parse().unwrap();
        let sub: Jid = "120363000000000002@g.us".parse().unwrap();

        let response = NodeBuilder::new("iq")
            .children([NodeBuilder::new("unlink")
                .attr("unlink_type", "sub_group")
                .children([NodeBuilder::new("group")
                    .attr("jid", sub.to_string())
                    .attr("error", "406")
                    .build()])
                .build()])
            .build();

        let spec = UnlinkSubgroupsIq::new(&parent, std::slice::from_ref(&sub), false);
        let result = spec.parse_response(&response.as_node_ref()).unwrap();
        assert_eq!(result.groups.len(), 1);
        assert_eq!(result.groups[0].jid, sub);
        assert_eq!(result.groups[0].error, Some(406));
    }

    #[test]
    fn linked_group_oversized_error_code_keeps_sibling_rows() {
        // Each row reports its own outcome. An error code that does not fit
        // u32 reads as None on that row and must not discard the valid rows.
        let parent: Jid = "120363000000000001@g.us".parse().unwrap();
        let oversized: Jid = "120363000000000002@g.us".parse().unwrap();
        let valid: Jid = "120363000000000003@g.us".parse().unwrap();

        let group_row = |jid: &Jid, error: &str| {
            NodeBuilder::new("group")
                .attr("jid", jid.to_string())
                .attr("error", error)
                .build()
        };

        let link_response = NodeBuilder::new("iq")
            .children([NodeBuilder::new("links")
                .children([NodeBuilder::new("link")
                    .attr("link_type", "sub_group")
                    .children([
                        group_row(&oversized, "4294967296"),
                        group_row(&valid, "406"),
                    ])
                    .build()])
                .build()])
            .build();
        let linked = LinkSubgroupsIq::new(&parent, &[oversized.clone(), valid.clone()])
            .parse_response(&link_response.as_node_ref())
            .unwrap();
        assert_eq!(linked.groups.len(), 2);
        assert_eq!(linked.groups[0].jid, oversized);
        assert_eq!(linked.groups[0].error, None);
        assert_eq!(linked.groups[1].jid, valid);
        assert_eq!(linked.groups[1].error, Some(406));

        let unlink_response = NodeBuilder::new("iq")
            .children([NodeBuilder::new("unlink")
                .attr("unlink_type", "sub_group")
                .children([
                    group_row(&oversized, "4294967296"),
                    group_row(&valid, "406"),
                ])
                .build()])
            .build();
        let unlinked = UnlinkSubgroupsIq::new(&parent, &[oversized.clone(), valid.clone()], false)
            .parse_response(&unlink_response.as_node_ref())
            .unwrap();
        assert_eq!(unlinked.groups.len(), 2);
        assert_eq!(unlinked.groups[0].jid, oversized);
        assert_eq!(unlinked.groups[0].error, None);
        assert_eq!(unlinked.groups[1].jid, valid);
        assert_eq!(unlinked.groups[1].error, Some(406));
    }

    #[test]
    fn test_delete_community_iq_build() {
        let parent: Jid = "120363000000000001@g.us".parse().unwrap();
        let spec = DeleteCommunityIq::new(&parent);
        let iq = spec.build_iq();

        assert_eq!(iq.to, parent);
        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes[0].tag, "delete_parent");
        } else {
            panic!("expected nodes content");
        }
    }

    #[test]
    fn test_query_linked_group_iq_build() {
        let parent: Jid = "120363000000000001@g.us".parse().unwrap();
        let sub: Jid = "120363000000000002@g.us".parse().unwrap();

        let spec = QueryLinkedGroupIq::new(&parent, &sub);
        let iq = spec.build_iq();

        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            let query = &nodes[0];
            assert_eq!(query.tag, "query_linked");
            assert_eq!(
                query.attrs().optional_string("type").as_deref(),
                Some("sub_group")
            );
            assert_eq!(query.attrs().optional_jid("jid"), Some(sub));
        } else {
            panic!("expected nodes content");
        }
    }

    #[test]
    fn test_join_linked_group_iq_build() {
        let parent: Jid = "120363000000000001@g.us".parse().unwrap();
        let sub: Jid = "120363000000000002@g.us".parse().unwrap();

        let spec = JoinLinkedGroupIq::new(&parent, &sub);
        let iq = spec.build_iq();

        assert_eq!(iq.to, parent);
        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            let join = &nodes[0];
            assert_eq!(join.tag, "join_linked_group");
            assert_eq!(join.attrs().optional_jid("jid"), Some(sub));
        } else {
            panic!("expected nodes content");
        }
    }

    #[test]
    fn test_get_linked_groups_participants_iq_build() {
        let parent: Jid = "120363000000000001@g.us".parse().unwrap();
        let spec = GetLinkedGroupsParticipantsIq::new(&parent);
        let iq = spec.build_iq();

        assert_eq!(iq.to, parent);
        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes[0].tag, "linked_groups_participants");
        } else {
            panic!("expected nodes content");
        }
    }

    #[test]
    fn test_group_info_response_parses_community_fields() {
        let node = NodeBuilder::new("group")
            .attr("id", "120363000000000001@g.us")
            .attr("subject", "My Community")
            .children([
                NodeBuilder::new("parent").build(),
                NodeBuilder::new("allow_non_admin_sub_group_creation").build(),
            ])
            .build();

        let response = GroupMetadataResponse::try_from_node(&node).unwrap();
        assert!(response.is_parent_group);
        assert!(response.allow_non_admin_sub_group_creation);
        assert!(response.parent_group_jid.is_none());
        assert!(!response.is_default_sub_group);
        assert!(!response.is_general_chat);
    }

    #[test]
    fn test_group_info_response_parses_subgroup_fields() {
        let parent_jid = "120363000000000001@g.us";
        let node = NodeBuilder::new("group")
            .attr("id", "120363000000000002@g.us")
            .attr("subject", "Sub Group")
            .children([
                NodeBuilder::new("linked_parent")
                    .attr("jid", parent_jid)
                    .build(),
                NodeBuilder::new("default_sub_group").build(),
            ])
            .build();

        let response = GroupMetadataResponse::try_from_node(&node).unwrap();
        assert!(!response.is_parent_group);
        assert!(response.is_default_sub_group);
        assert_eq!(response.parent_group_jid, Some(parent_jid.parse().unwrap()));
    }

    #[test]
    fn test_group_info_response_parses_description_from_body() {
        let node = NodeBuilder::new("group")
            .attr("id", "120363000000000001@g.us")
            .attr("subject", "Test Group")
            .children([NodeBuilder::new("description")
                .attr("id", "desc123")
                .attr("participant", "5511999999999@s.whatsapp.net")
                .attr("t", "1700000000")
                .children([NodeBuilder::new("body")
                    .apply_content(Some(NodeContent::String("Hello world".into())))
                    .build()])
                .build()])
            .build();

        let response = GroupMetadataResponse::try_from_node(&node).unwrap();
        assert_eq!(response.description.as_deref(), Some("Hello world"));
        assert_eq!(response.description_id.as_deref(), Some("desc123"));
        assert_eq!(
            response.description_owner,
            Some("5511999999999@s.whatsapp.net".parse().unwrap())
        );
        assert_eq!(response.description_time, Some(1700000000));
    }

    #[test]
    fn test_group_info_response_preserves_optional_wire_metadata() {
        let node = NodeBuilder::new("group")
            .attr("id", "120363000000000010@g.us")
            .attr("subject", "Protocol fixture")
            .attr("notify", "Fixture notification")
            .attr("addressing_mode", "lid")
            .attr("creator", "100000000000010@lid")
            .attr("creator_pn", "15550000010@s.whatsapp.net")
            .attr("creator_username", "fixture.creator")
            .attr("creator_country_code", "US")
            .attr("p_v_id", "participants-v1")
            .attr("a_v_id", "admins-v1")
            .attr("open_thread_id", "thread-v1")
            .attr("size", 2u32)
            .attr("s_o", "100000000000011@lid")
            .attr("s_o_pn", "15550000011@s.whatsapp.net")
            .attr("s_o_username", "fixture.subject")
            .children([
                NodeBuilder::new("missing_participant_identification").build(),
                NodeBuilder::new("parent")
                    .attr("default_membership_approval_mode", "request_required")
                    .build(),
                NodeBuilder::new("support").build(),
                NodeBuilder::new("suspended")
                    .attr("can_auto_file", "true")
                    .build(),
                NodeBuilder::new("appeal_status")
                    .attr("type", "in_review")
                    .build(),
                NodeBuilder::new("appeal_update_time")
                    .attr("value", 1_700_000_099u64)
                    .build(),
                NodeBuilder::new("auto_add_disabled").build(),
                NodeBuilder::new("capi").build(),
                NodeBuilder::new("evolution_version")
                    .attr("value", GROUP_EVOLUTION_VERSION_MAX)
                    .build(),
                NodeBuilder::new("group_safety_check").build(),
                NodeBuilder::new("participant_label_enabled").build(),
                NodeBuilder::new("limit_sharing_enabled")
                    .attr("trigger", GROUP_SETTING_TRIGGER_MAX)
                    .build(),
                NodeBuilder::new("description")
                    .attr("id", "fixture-description")
                    .attr("participant", "100000000000012@lid")
                    .attr("participant_pn", "15550000012@s.whatsapp.net")
                    .attr("participant_username", "fixture.description")
                    .attr("t", 1_700_000_012u64)
                    .children([NodeBuilder::new("body")
                        .string_content("Fixture description")
                        .build()])
                    .build(),
                NodeBuilder::new("ephemeral")
                    .attr("expiration", 0u32)
                    .attr("trigger", 4u32)
                    .build(),
                NodeBuilder::new("participant")
                    .attr("jid", "100000000000013@lid")
                    .attr("phone_number", "15550000013@s.whatsapp.net")
                    .attr("username", "fixture.member")
                    .attr("type", "superadmin")
                    .attr("participant_label", "organizer")
                    .attr("participant_label_mtime", 1_700_000_013u64)
                    .attr("join_time", 1_700_000_014u64)
                    .attr("group_history_sent", "0")
                    .attr("display_name", "Fixture Member")
                    .attr("addressable", "0")
                    .build(),
                NodeBuilder::new("participant")
                    .attr("jid", "15550000014@s.whatsapp.net")
                    .attr("lid", "100000000000014@lid")
                    .attr("username", "fixture.fallback")
                    .attr("type", "admin")
                    .build(),
            ])
            .build();

        let response = GroupMetadataResponse::try_from_node(&node).unwrap();
        assert_eq!(response.notify.as_deref(), Some("Fixture notification"));
        assert_eq!(
            response.creator_pn,
            Some("15550000010@s.whatsapp.net".parse().unwrap())
        );
        assert_eq!(
            response.creator_username.as_deref(),
            Some("fixture.creator")
        );
        assert_eq!(response.creator_country_code.as_deref(), Some("US"));
        assert_eq!(
            response.participant_version_id.as_deref(),
            Some("participants-v1")
        );
        assert_eq!(response.admin_version_id.as_deref(), Some("admins-v1"));
        assert_eq!(response.open_thread_id.as_deref(), Some("thread-v1"));
        assert!(response.has_missing_participant_identification);
        assert!(response.parent_membership_approval_required);
        assert!(response.is_support_group);
        assert!(response.is_suspended);
        assert!(response.suspension_can_auto_file);
        assert_eq!(response.appeal_status, Some(GroupAppealStatus::InReview));
        assert_eq!(response.appeal_update_time, Some(1_700_000_099));
        assert!(response.is_auto_add_disabled);
        assert!(response.has_capi);
        assert_eq!(
            response.evolution_version,
            Some(GROUP_EVOLUTION_VERSION_MAX)
        );
        assert!(response.has_group_safety_check);
        assert!(response.participant_label_enabled);
        assert!(response.is_limit_sharing_enabled);
        assert_eq!(
            response.limit_sharing_trigger,
            Some(GROUP_SETTING_TRIGGER_MAX)
        );
        assert_eq!(
            response.subject_owner_pn,
            Some("15550000011@s.whatsapp.net".parse().unwrap())
        );
        assert_eq!(
            response.subject_owner_username.as_deref(),
            Some("fixture.subject")
        );
        assert_eq!(
            response.description_owner_pn,
            Some("15550000012@s.whatsapp.net".parse().unwrap())
        );
        assert_eq!(
            response.description_owner_username.as_deref(),
            Some("fixture.description")
        );
        assert_eq!(
            response.ephemeral,
            Some(GroupEphemeralSettings {
                expiration: Some(0),
                trigger: Some(4),
            })
        );
        assert_eq!(
            response.participants[0].participant_type,
            ParticipantType::SuperAdmin
        );
        assert_eq!(
            response.participants[0].phone_number,
            Some("15550000013@s.whatsapp.net".parse().unwrap())
        );
        assert_eq!(
            response.participants[0].username.as_deref(),
            Some("fixture.member")
        );
        let details = response.participants[0]
            .details
            .as_deref()
            .expect("participant details");
        assert_eq!(details.participant_label.as_deref(), Some("organizer"));
        assert_eq!(details.participant_label_mtime, Some(1_700_000_013));
        assert_eq!(details.join_time, Some(1_700_000_014));
        assert_eq!(details.group_history_sent, Some(false));
        assert_eq!(details.display_name.as_deref(), Some("Fixture Member"));
        assert!(!details.is_addressable);
        assert_eq!(
            response.participants[1].lid,
            Some("100000000000014@lid".parse().unwrap())
        );
        assert_eq!(
            response.participants[1].username.as_deref(),
            Some("fixture.fallback")
        );

        let round_trip = GroupMetadataResponse::try_from_node(&response.into_node()).unwrap();
        assert_eq!(round_trip.ephemeral.unwrap().expiration, Some(0));
        assert_eq!(
            round_trip.description_owner_username.as_deref(),
            Some("fixture.description")
        );
        assert_eq!(
            round_trip.participants[0].participant_type,
            ParticipantType::SuperAdmin
        );
        assert_eq!(
            round_trip.participants[0].username.as_deref(),
            Some("fixture.member")
        );
        assert_eq!(
            round_trip.limit_sharing_trigger,
            Some(GROUP_SETTING_TRIGGER_MAX)
        );
        assert!(round_trip.has_missing_participant_identification);
    }

    #[test]
    fn group_info_treats_non_request_parent_mode_as_open() {
        let node = NodeBuilder::new("community")
            .attr("id", "120363000000000013@g.us")
            .children([NodeBuilder::new("parent")
                .attr("default_membership_approval_mode", "auto_approve")
                .build()])
            .build();

        let response = GroupMetadataResponse::try_from_node(&node).unwrap();
        assert!(response.is_parent_group);
        assert!(!response.parent_membership_approval_required);
    }

    #[test]
    fn participant_details_accept_protocol_boolean_forms() {
        for (wire, expected) in [("0", false), ("1", true)] {
            let node = NodeBuilder::new("participant")
                .attr("jid", "100000000000015@lid")
                .attr("group_history_sent", wire)
                .attr("addressable", wire)
                .build();
            let participant = GroupParticipantResponse::try_from_node(&node).unwrap();
            let details = participant.details.expect("boolean details");
            assert_eq!(details.group_history_sent, Some(expected));
            assert_eq!(details.is_addressable, expected);
        }

        let invalid = NodeBuilder::new("participant")
            .attr("jid", "100000000000015@lid")
            .attr("addressable", "sometimes")
            .build();
        assert!(GroupParticipantResponse::try_from_node(&invalid).is_err());
    }

    #[test]
    fn test_group_info_response_accepts_explicit_false_suspension_flag() {
        let node = NodeBuilder::new("group")
            .attr("id", "120363000000000015@g.us")
            .attr("subject", "Suspended Group")
            .children([NodeBuilder::new("suspended")
                .attr("can_auto_file", "false")
                .build()])
            .build();

        let response = GroupMetadataResponse::try_from_node(&node).unwrap();
        assert!(response.is_suspended);
        assert!(!response.suspension_can_auto_file);
    }

    #[test]
    fn test_group_info_response_defaults_absent_subject() {
        let absent = NodeBuilder::new("group")
            .attr("id", "120363000000000025@g.us")
            .build();
        let empty = NodeBuilder::new("group")
            .attr("id", "120363000000000026@g.us")
            .attr("subject", "")
            .build();

        let absent = GroupMetadataResponse::try_from_node(&absent).unwrap();
        let empty = GroupMetadataResponse::try_from_node(&empty).unwrap();

        assert!(absent.subject.is_none());
        assert_eq!(empty.subject.as_ref().map(GroupSubject::as_str), Some(""));
        assert!(
            absent
                .into_node()
                .attrs()
                .optional_string("subject")
                .is_none()
        );
        assert_eq!(
            empty
                .into_node()
                .attrs()
                .optional_string("subject")
                .as_deref(),
            Some("")
        );
    }

    #[test]
    fn test_group_info_response_distinguishes_absent_and_empty_ephemeral_nodes() {
        let without_ephemeral = NodeBuilder::new("group")
            .attr("id", "120363000000000020@g.us")
            .attr("subject", "No ephemeral node")
            .build();
        let with_empty_ephemeral = NodeBuilder::new("group")
            .attr("id", "120363000000000021@g.us")
            .attr("subject", "Empty ephemeral node")
            .children([NodeBuilder::new("ephemeral").build()])
            .build();

        let absent = GroupMetadataResponse::try_from_node(&without_ephemeral).unwrap();
        let empty = GroupMetadataResponse::try_from_node(&with_empty_ephemeral).unwrap();

        assert!(absent.ephemeral.is_none());
        assert_eq!(empty.ephemeral, Some(GroupEphemeralSettings::default()));
        assert!(empty.into_node().get_optional_child("ephemeral").is_some());
    }

    #[test]
    fn test_group_info_response_rejects_out_of_range_metadata() {
        let fixtures = [
            NodeBuilder::new("group")
                .attr("id", "120363000000000031@g.us")
                .attr("size", GROUP_INFO_PARTICIPANT_LIMIT + 1)
                .build(),
            NodeBuilder::new("group")
                .attr("id", "120363000000000032@g.us")
                .children([NodeBuilder::new("ephemeral")
                    .attr("expiration", u64::from(GROUP_EPHEMERAL_EXPIRATION_MAX) + 1)
                    .build()])
                .build(),
            NodeBuilder::new("group")
                .attr("id", "120363000000000033@g.us")
                .children([NodeBuilder::new("ephemeral")
                    .attr("trigger", GROUP_SETTING_TRIGGER_MAX + 1)
                    .build()])
                .build(),
            NodeBuilder::new("group")
                .attr("id", "120363000000000034@g.us")
                .children([NodeBuilder::new("evolution_version")
                    .attr("value", GROUP_EVOLUTION_VERSION_MAX + 1)
                    .build()])
                .build(),
            NodeBuilder::new("group")
                .attr("id", "120363000000000035@g.us")
                .children([NodeBuilder::new("limit_sharing_enabled")
                    .attr("trigger", GROUP_SETTING_TRIGGER_MAX + 1)
                    .build()])
                .build(),
        ];

        for fixture in fixtures {
            assert!(
                GroupMetadataResponse::try_from_node(&fixture).is_err(),
                "out-of-range group metadata must be rejected: {fixture:?}"
            );
        }
    }

    #[test]
    fn test_group_info_response_serializes_description_identity_without_body() {
        let node = NodeBuilder::new("group")
            .attr("id", "120363000000000030@g.us")
            .attr("subject", "Description identity")
            .children([NodeBuilder::new("description")
                .attr("participant_pn", "15550000030@s.whatsapp.net")
                .attr("participant_username", "fixture.description.only")
                .build()])
            .build();

        let response = GroupMetadataResponse::try_from_node(&node).unwrap();
        let serialized = response.into_node();
        let description = serialized
            .get_optional_child("description")
            .expect("description identity attributes must retain their node");

        assert_eq!(
            description.attrs().optional_jid("participant_pn"),
            Some("15550000030@s.whatsapp.net".parse().unwrap())
        );
        assert_eq!(
            description
                .attrs()
                .optional_string("participant_username")
                .as_deref(),
            Some("fixture.description.only")
        );
    }

    /// Community creation restores omitted parent markers from the requested
    /// settings without elevating explicit false values, for both reply tags.
    #[test]
    fn test_community_create_iq_success_restores_parent_options() {
        let subject = GroupSubject::new("Community fixture").unwrap();
        for tag in ["group", "community"] {
            for closed in [false, true] {
                for allow in [false, true] {
                    for general in [false, true] {
                        let spec = CommunityCreateIq::new(&subject, closed, allow, general);
                        let iq = NodeBuilder::new("iq")
                            .children([NodeBuilder::new(tag)
                                .attr("id", "120363000000000001")
                                .attr("subject", "Server subject")
                                .build()])
                            .build();
                        let response = spec.parse_response(&iq.as_node_ref()).unwrap();
                        assert!(response.is_parent_group);
                        assert!(response.parent_group_jid.is_none());
                        assert_eq!(response.parent_membership_approval_required, closed);
                        assert_eq!(response.allow_non_admin_sub_group_creation, allow);
                        assert_eq!(
                            response.subject.as_ref().unwrap().as_str(),
                            "Server subject"
                        );
                    }
                }
            }
        }
    }

    /// A false request preference never erases affirmative server metadata.
    #[test]
    fn test_community_create_iq_success_keeps_server_parent_options() {
        let subject = GroupSubject::new("Community fixture").unwrap();
        let spec = CommunityCreateIq::new(&subject, false, false, false);
        let iq = NodeBuilder::new("iq")
            .children([NodeBuilder::new("group")
                .attr("id", "120363000000000001")
                .children([
                    NodeBuilder::new("parent")
                        .attr("default_membership_approval_mode", "request_required")
                        .build(),
                    NodeBuilder::new("allow_non_admin_sub_group_creation").build(),
                ])
                .build()])
            .build();
        let response = spec.parse_response(&iq.as_node_ref()).unwrap();
        assert!(response.is_parent_group);
        assert!(response.parent_membership_approval_required);
        assert!(response.allow_non_admin_sub_group_creation);
    }

    /// Server-supplied subgroup identity prevents the parent fallback overlay.
    #[test]
    fn test_community_create_iq_success_keeps_linked_subgroup_identity() {
        let subject = GroupSubject::new("Community fixture").unwrap();
        let spec = CommunityCreateIq::new(&subject, true, true, true);
        let parent = Jid::group("120363000000000001");
        let iq = NodeBuilder::new("iq")
            .children([NodeBuilder::new("group")
                .attr("id", "120363000000000002")
                .children([NodeBuilder::new("linked_parent")
                    .attr("jid", &parent)
                    .build()])
                .build()])
            .build();
        let response = spec.parse_response(&iq.as_node_ref()).unwrap();
        assert_eq!(response.parent_group_jid, Some(parent));
        assert!(!response.is_parent_group);
        assert!(!response.parent_membership_approval_required);
        assert!(!response.allow_non_admin_sub_group_creation);
    }

    /// `parse_response` should overlay parent settings from the request when
    /// the server omits `<parent>` from a community-create reply (WA Web's
    /// CreateJob never reads parent markers from the response either).
    #[test]
    fn test_group_create_iq_overlays_parent_flags() {
        let options = GroupCreateOptions {
            subject: "My Community".into(),
            is_parent: true,
            closed: true,
            allow_non_admin_sub_group_creation: true,
            ..GroupCreateOptions::new("My Community")
        };
        let spec = GroupCreateIq::new(options);

        // Server reply with no `<parent>` / `<allow_non_admin_sub_group_creation>`
        let iq = NodeBuilder::new("iq")
            .children([NodeBuilder::new("group")
                .attr("id", "120363000000000001")
                .attr("subject", "My Community")
                .build()])
            .build();
        let response = spec.parse_response(&iq.as_node_ref()).unwrap();

        assert!(response.is_parent_group);
        assert!(response.parent_membership_approval_required);
        assert!(response.allow_non_admin_sub_group_creation);
    }

    /// Overlay must not promote a `false` request flag to `true`.
    /// With `is_parent = true` but `allow_non_admin_sub_group_creation = false`,
    /// `is_parent_group` is restored from the request, but
    /// `allow_non_admin_sub_group_creation` stays `false`.
    #[test]
    fn test_group_create_iq_overlay_does_not_elevate_false_flag() {
        let options = GroupCreateOptions {
            subject: "Closed Community".into(),
            is_parent: true,
            allow_non_admin_sub_group_creation: false,
            ..GroupCreateOptions::new("Closed Community")
        };
        let spec = GroupCreateIq::new(options);

        let iq = NodeBuilder::new("iq")
            .children([NodeBuilder::new("group")
                .attr("id", "120363000000000001")
                .attr("subject", "Closed Community")
                .build()])
            .build();
        let response = spec.parse_response(&iq.as_node_ref()).unwrap();

        assert!(response.is_parent_group);
        assert!(!response.allow_non_admin_sub_group_creation);
    }

    /// Server-set `<allow_non_admin_sub_group_creation>` must survive a
    /// `false` request flag — overlay is one-directional (request fills only
    /// when server omitted).
    #[test]
    fn test_group_create_iq_overlay_preserves_server_true() {
        let options = GroupCreateOptions {
            subject: "Community".into(),
            is_parent: true,
            allow_non_admin_sub_group_creation: false,
            ..GroupCreateOptions::new("Community")
        };
        let spec = GroupCreateIq::new(options);

        let iq = NodeBuilder::new("iq")
            .children([NodeBuilder::new("group")
                .attr("id", "120363000000000001")
                .attr("subject", "Community")
                .children([NodeBuilder::new("allow_non_admin_sub_group_creation").build()])
                .build()])
            .build();
        let response = spec.parse_response(&iq.as_node_ref()).unwrap();

        assert!(response.is_parent_group);
        assert!(response.allow_non_admin_sub_group_creation);
    }

    #[test]
    fn test_group_create_iq_emits_linked_parent() {
        let parent: Jid = "120363000000000001@g.us".parse().unwrap();
        let options = GroupCreateOptions {
            subject: "Subgroup".into(),
            linked_parent: Some(parent.clone()),
            ..GroupCreateOptions::new("Subgroup")
        };
        let iq = GroupCreateIq::new(options).build_iq();
        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("expected <create>");
        };
        let linked = nodes[0]
            .get_optional_child("linked_parent")
            .expect("linked_parent child must be emitted");
        assert_eq!(
            linked.attrs().jid("jid"),
            parent,
            "linked_parent jid must match the requested parent"
        );
    }

    #[test]
    #[cfg_attr(debug_assertions, should_panic(expected = "mutually exclusive"))]
    fn test_group_create_iq_linked_parent_excludes_parent_block() {
        // Setting both is a programmer error: debug builds panic on the
        // debug_assert; release builds silently emit only <linked_parent>.
        let parent: Jid = "120363000000000001@g.us".parse().unwrap();
        let options = GroupCreateOptions {
            subject: "Conflicting".into(),
            is_parent: true,
            closed: true,
            allow_non_admin_sub_group_creation: true,
            create_general_chat: true,
            linked_parent: Some(parent.clone()),
            ..GroupCreateOptions::new("Conflicting")
        };
        let iq = GroupCreateIq::new(options).build_iq();
        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("expected <create>");
        };
        assert!(nodes[0].get_optional_child("linked_parent").is_some());
        assert!(nodes[0].get_optional_child("parent").is_none());
        assert!(
            nodes[0]
                .get_optional_child("allow_non_admin_sub_group_creation")
                .is_none()
        );
        assert!(nodes[0].get_optional_child("create_general_chat").is_none());
    }

    #[test]
    fn test_group_create_iq_parse_response_does_not_promote_subgroup_to_parent() {
        let parent: Jid = "120363000000000001@g.us".parse().unwrap();
        let options = GroupCreateOptions {
            subject: "Subgroup".into(),
            is_parent: true,
            allow_non_admin_sub_group_creation: true,
            linked_parent: Some(parent.clone()),
            ..GroupCreateOptions::new("Subgroup")
        };
        let spec = GroupCreateIq::new(options);

        let iq = NodeBuilder::new("iq")
            .children([NodeBuilder::new("group")
                .attr("id", "120363999999999999")
                .attr("subject", "Subgroup")
                .children([NodeBuilder::new("linked_parent")
                    .attr("jid", &parent)
                    .build()])
                .build()])
            .build();
        let response = spec.parse_response(&iq.as_node_ref()).unwrap();

        assert!(!response.is_parent_group);
        assert_eq!(response.parent_group_jid, Some(parent));
        assert!(!response.allow_non_admin_sub_group_creation);
    }

    #[test]
    fn test_group_create_iq_emits_description_with_body() {
        let options = GroupCreateOptions {
            subject: "Group with desc".into(),
            description: Some(GroupDescription::new("Hello, group").unwrap()),
            ..GroupCreateOptions::new("Group with desc")
        };
        let iq = GroupCreateIq::new(options).build_iq();
        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("expected <create>");
        };
        let desc = nodes[0]
            .get_optional_child("description")
            .expect("description child must be emitted");
        assert!(
            desc.attrs()
                .optional_string("id")
                .is_some_and(|id| !id.is_empty()),
            "description must carry an opaque id token"
        );
        let body = desc
            .get_optional_child("body")
            .expect("description must have a body child");
        let text = match &body.content {
            Some(NodeContent::String(s)) => s.to_string(),
            Some(NodeContent::Bytes(b)) => String::from_utf8_lossy(b).into_owned(),
            _ => panic!("description body must carry text"),
        };
        assert_eq!(text, "Hello, group");
    }

    #[test]
    fn test_group_create_iq_description_rejects_over_max_length() {
        let too_long = "x".repeat(GROUP_DESCRIPTION_MAX_LENGTH + 1);
        assert!(GroupDescription::new(too_long).is_err());
    }

    #[test]
    fn test_group_create_iq_omits_linked_parent_and_description_by_default() {
        let iq = GroupCreateIq::new(GroupCreateOptions::new("Plain")).build_iq();
        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("expected <create>");
        };
        assert!(nodes[0].get_optional_child("linked_parent").is_none());
        assert!(nodes[0].get_optional_child("description").is_none());
    }

    /// Plain (non-community) group create: overlay branch must not run, both
    /// flags stay at the parsed defaults (`false`).
    #[test]
    fn test_group_create_iq_no_overlay_for_plain_group() {
        let options = GroupCreateOptions {
            subject: "Plain Group".into(),
            is_parent: false,
            allow_non_admin_sub_group_creation: false,
            ..GroupCreateOptions::new("Plain Group")
        };
        let spec = GroupCreateIq::new(options);

        let iq = NodeBuilder::new("iq")
            .children([NodeBuilder::new("group")
                .attr("id", "120363000000000001")
                .attr("subject", "Plain Group")
                .build()])
            .build();
        let response = spec.parse_response(&iq.as_node_ref()).unwrap();

        assert!(!response.is_parent_group);
        assert!(!response.allow_non_admin_sub_group_creation);
    }

    /// Mode values are not in the token dictionary, so on the wire they
    /// arrive as raw bytes (BINARY_8), not as `String` content.
    #[test]
    fn test_group_info_response_parses_modes_from_bytes_content() {
        let node = NodeBuilder::new("group")
            .attr("id", "120363000000000001")
            .attr("subject", "test")
            .attr("creation", "1700000000")
            .children([
                NodeBuilder::new("member_link_mode")
                    .bytes(b"admin_link".to_vec())
                    .build(),
                NodeBuilder::new("member_add_mode")
                    .bytes(b"admin_add".to_vec())
                    .build(),
                NodeBuilder::new("member_share_group_history_mode")
                    .bytes(b"all_member_share".to_vec())
                    .build(),
            ])
            .build();

        let response = GroupMetadataResponse::try_from_node(&node).unwrap();

        assert_eq!(response.member_link_mode, Some(MemberLinkMode::AdminLink));
        assert_eq!(response.member_add_mode, Some(MemberAddMode::AdminAdd));
        assert_eq!(
            response.member_share_history_mode,
            Some(MemberShareHistoryMode::AllMemberShare)
        );
    }

    /// Mirrors the wire-format shape of a real `<create>` IQ result for a LID
    /// community: only `id` is required, and the create reply omits
    /// `<description>`, `<locked>`, `<announcement>`, `size`, etc. — guards
    /// against accidentally promoting any of those to required.
    /// JIDs/timestamps below are fictitious per the AGENTS.md test policy.
    #[test]
    fn test_group_info_response_parses_create_response() {
        let node = NodeBuilder::new("group")
            .attr("id", "120363000000000001")
            .attr("addressing_mode", "lid")
            .attr("subject", "test")
            .attr("creator", "100000000000001@lid")
            .attr("creation", "1700000000")
            .attr("s_t", "1700000000")
            .attr("s_o", "100000000000001@lid")
            .children([
                NodeBuilder::new("ephemeral")
                    .attr("expiration", 0u32)
                    .build(),
                NodeBuilder::new("member_link_mode")
                    .string_content("admin_link")
                    .build(),
                NodeBuilder::new("member_add_mode")
                    .string_content("all_member_add")
                    .build(),
                NodeBuilder::new("member_share_group_history_mode")
                    .string_content("all_member_share")
                    .build(),
                NodeBuilder::new("participant")
                    .attr("jid", "100000000000001@lid")
                    .attr("type", "superadmin")
                    .attr("phone_number", "5511999999999@s.whatsapp.net")
                    .build(),
                NodeBuilder::new("participant")
                    .attr("jid", "100000000000002@lid")
                    .attr("phone_number", "5511988888888@s.whatsapp.net")
                    .build(),
            ])
            .build();

        let response = GroupMetadataResponse::try_from_node(&node).unwrap();

        assert_eq!(response.id.to_string(), "120363000000000001@g.us");
        assert_eq!(
            response.subject.as_ref().map(GroupSubject::as_str),
            Some("test")
        );
        assert_eq!(response.addressing_mode, AddressingMode::Lid);
        assert_eq!(response.creation_time, Some(1700000000));
        assert_eq!(response.subject_time, Some(1700000000));
        assert_eq!(response.member_link_mode, Some(MemberLinkMode::AdminLink));
        assert_eq!(response.member_add_mode, Some(MemberAddMode::AllMemberAdd));
        assert_eq!(
            response.member_share_history_mode,
            Some(MemberShareHistoryMode::AllMemberShare)
        );
        assert_eq!(response.participants.len(), 2);
        // Fields absent from the create response: should default cleanly
        assert!(response.description.is_none());
        assert!(!response.is_locked);
        assert!(!response.is_announcement);
        assert!(!response.is_parent_group);
        assert!(response.size.is_none());
    }

    #[test]
    fn test_group_info_response_no_description() {
        let node = NodeBuilder::new("group")
            .attr("id", "120363000000000001@g.us")
            .attr("subject", "Test Group")
            .build();

        let response = GroupMetadataResponse::try_from_node(&node).unwrap();
        assert!(response.description.is_none());
        assert!(response.description_id.is_none());
        assert!(response.description_owner.is_none());
        assert!(response.description_time.is_none());
    }

    /// Locks down the trait conversions used by `AcceptGroupInviteV4Iq::build_iq`:
    /// `i64` for `expiration` and `&Jid` for `admin`. Exercises the exact
    /// `NodeBuilder::new("accept")` path that the perf refactor changed and
    /// asserts the serialized attribute strings so any drift in numeric
    /// formatting or JID `Display` impl trips here first.
    #[test]
    fn test_accept_group_invite_v4_iq_attrs() {
        let group_jid: Jid = "120363000000000042@g.us".parse().unwrap();
        let admin_jid: Jid = "5511999887766@s.whatsapp.net".parse().unwrap();
        let code = "A1B2C3D4".to_string();
        let expiration: i64 = 1_700_000_123;

        let spec = AcceptGroupInviteV4Iq::new(&group_jid, &code, expiration, &admin_jid);
        let iq = spec.build_iq();

        assert_eq!(iq.to, group_jid);

        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("expected nodes content");
        };
        let accept = &nodes[0];
        assert_eq!(accept.tag, "accept");

        assert_eq!(
            accept.attrs().optional_string("code").as_deref(),
            Some(code.as_str()),
        );
        assert_eq!(
            accept.attrs().optional_string("expiration").as_deref(),
            Some("1700000123"),
        );
        assert_eq!(
            accept.attrs().optional_string("admin").as_deref(),
            Some("5511999887766@s.whatsapp.net"),
        );
    }

    const TEST_GROUP_JID: &str = "120363000000000042@g.us";
    const TEST_PARENT_JID: &str = "120363000000000001@g.us";
    const TEST_ADMIN_JID: &str = "5511999887766@s.whatsapp.net";
    const TEST_INVITE_CODE: &str = "A1B2C3D4";
    const TEST_INVITE_EXPIRATION: i64 = 1_700_000_123;

    fn v4_spec() -> (Jid, AcceptGroupInviteV4Iq) {
        let group_jid: Jid = TEST_GROUP_JID.parse().unwrap();
        let admin_jid: Jid = TEST_ADMIN_JID.parse().unwrap();
        let spec = AcceptGroupInviteV4Iq::new(
            &group_jid,
            TEST_INVITE_CODE,
            TEST_INVITE_EXPIRATION,
            &admin_jid,
        );
        (group_jid, spec)
    }

    /// `<iq type="result" from=...>` carrying `children` (empty means a bare
    /// result: no content at all, not an empty child list).
    fn result_iq(from: &str, children: Vec<Node>) -> Node {
        let mut iq = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("from", from);
        if !children.is_empty() {
            iq = iq.children(children);
        }
        iq.build()
    }

    fn bare_join_result() -> Node {
        result_iq(TEST_GROUP_JID, Vec::new())
    }

    fn approval_child(jid: &str) -> Node {
        NodeBuilder::new(JOIN_APPROVAL_CHILD)
            .attr("jid", jid)
            .build()
    }

    /// Locks the parser above to the generated join-shape constants: if the next
    /// sync flips them, this fails and the parser owes a re-read.
    #[test]
    fn test_join_success_shapes_match_the_ir_lock() {
        use crate::iq::join_shapes;
        assert_eq!(
            join_shapes::ACCEPT_GROUP_ADD_SUCCESS,
            &[
                (
                    "AcceptGroupAddResponseGroupJoinRequestSuccess",
                    &["membership_approval_request"][..]
                ),
                ("AcceptGroupAddResponseSuccess", &[][..]),
            ]
        );
    }

    /// A bare result joins with the request's group JID.
    #[test]
    fn test_accept_group_invite_v4_bare_result_joins() {
        let (group_jid, spec) = v4_spec();
        let iq = bare_join_result();
        let result = spec.parse_response(&iq.as_node_ref()).unwrap();
        assert_eq!(result, JoinGroupResult::Joined(group_jid));
    }

    /// Reject an unrecognized child.
    #[test]
    fn test_join_linked_group_unknown_child_is_rejected() {
        let (_, spec) = linked_spec();
        let iq = result_iq(
            TEST_PARENT_JID,
            vec![NodeBuilder::new("unexpected").build()],
        );
        assert!(spec.parse_response(&iq.as_node_ref()).is_err());
    }

    #[test]
    fn test_join_linked_group_wrapper_with_sibling_is_not_enough() {
        // The tolerance covers exactly the wrapper shape; an approval request
        // beside it still reports pending, and any other sibling still fails.
        let (subgroup, spec) = linked_spec();
        let wrapper = NodeBuilder::new("linked_group")
            .children([NodeBuilder::new(JOIN_GROUP_CHILD)
                .attr("id", "120363000000000042")
                .build()])
            .build();
        let approval = approval_child(TEST_GROUP_JID);
        let iq = result_iq(TEST_PARENT_JID, vec![wrapper, approval]);
        let result = spec.parse_response(&iq.as_node_ref()).unwrap();
        assert_eq!(result, JoinGroupResult::PendingApproval(subgroup));

        let (_, spec) = linked_spec();
        let wrapper = NodeBuilder::new("linked_group")
            .children([NodeBuilder::new(JOIN_GROUP_CHILD)
                .attr("id", "120363000000000042")
                .build()])
            .build();
        let iq = result_iq(
            TEST_PARENT_JID,
            vec![wrapper, NodeBuilder::new("unexpected").build()],
        );
        assert!(spec.parse_response(&iq.as_node_ref()).is_err());
    }

    /// The official bare success does not inspect content after a failed gate.
    #[test]
    fn test_accept_group_invite_v4_scalar_content_reaches_bare_success() {
        let (group, spec) = v4_spec();
        let iq = NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("from", TEST_GROUP_JID)
            .apply_content(Some(NodeContent::String("unexpected payload".into())))
            .build();
        assert_eq!(
            spec.parse_response(&iq.as_node_ref()).unwrap(),
            JoinGroupResult::Joined(group)
        );
    }

    #[test]
    fn test_accept_group_invite_v4_group_child_still_joins() {
        let (group_jid, spec) = v4_spec();
        let group = NodeBuilder::new(JOIN_GROUP_CHILD)
            .attr("jid", TEST_GROUP_JID)
            .build();
        let iq = result_iq(TEST_GROUP_JID, vec![group]);
        let result = spec.parse_response(&iq.as_node_ref()).unwrap();
        assert_eq!(result, JoinGroupResult::Joined(group_jid));
    }

    #[test]
    fn test_accept_group_invite_v4_approval_child_stays_pending() {
        let (group_jid, spec) = v4_spec();
        let iq = result_iq(TEST_GROUP_JID, vec![approval_child(TEST_GROUP_JID)]);
        let result = spec.parse_response(&iq.as_node_ref()).unwrap();
        assert_eq!(result, JoinGroupResult::PendingApproval(group_jid));
    }

    fn linked_spec() -> (Jid, JoinLinkedGroupIq) {
        let parent: Jid = TEST_PARENT_JID.parse().unwrap();
        let subgroup: Jid = TEST_GROUP_JID.parse().unwrap();
        let spec = JoinLinkedGroupIq::new(&parent, &subgroup);
        (subgroup, spec)
    }

    /// Locks the linked-group join parser to its generated shapes: a bare
    /// result and an approval-gated variant, like the V4 accept.
    #[test]
    fn test_join_linked_group_shapes_match_the_ir_lock() {
        use crate::iq::join_shapes;
        assert_eq!(
            join_shapes::JOIN_LINKED_GROUP_SUCCESS,
            &[
                (
                    "JoinLinkedGroupResponseGroupJoinRequestSuccess",
                    &["membership_approval_request"][..]
                ),
                ("JoinLinkedGroupResponseSuccess", &[][..]),
            ]
        );
    }

    #[test]
    fn test_join_linked_group_bare_result_joins_subgroup() {
        let (subgroup, spec) = linked_spec();
        let iq = result_iq(TEST_PARENT_JID, Vec::new());
        let result = spec.parse_response(&iq.as_node_ref()).unwrap();
        assert_eq!(result, JoinGroupResult::Joined(subgroup));
    }

    #[test]
    fn test_join_linked_group_approval_child_stays_pending() {
        let (subgroup, spec) = linked_spec();
        let iq = result_iq(TEST_PARENT_JID, vec![approval_child(TEST_GROUP_JID)]);
        let result = spec.parse_response(&iq.as_node_ref()).unwrap();
        assert_eq!(result, JoinGroupResult::PendingApproval(subgroup));
    }

    #[test]
    fn test_join_linked_group_linked_group_wrapper_is_tolerated() {
        // Compatibility allowance: a query-shaped answer joins its inner group.
        let (_, spec) = linked_spec();
        let group = NodeBuilder::new(JOIN_GROUP_CHILD)
            .attr("id", "120363000000000042")
            .build();
        let linked = NodeBuilder::new("linked_group")
            .attr("jid", TEST_GROUP_JID)
            .children([group])
            .build();
        let iq = result_iq(TEST_PARENT_JID, vec![linked]);
        let result = spec.parse_response(&iq.as_node_ref()).unwrap();
        assert_eq!(
            result,
            JoinGroupResult::Joined(TEST_GROUP_JID.parse().unwrap())
        );
    }

    #[test]
    fn test_get_group_profile_pictures_build_iq_server_routing() {
        let group1: Jid = "120363000000000001@g.us".parse().unwrap();
        let group2: Jid = "120363000000000002@g.us".parse().unwrap();

        let iq = GetGroupProfilePicturesIq::with_type(&[
            (group1.clone(), PictureType::Preview),
            (group2.clone(), PictureType::Image),
        ])
        .build_iq();

        assert_eq!(iq.namespace, GROUP_IQ_NAMESPACE);
        assert_eq!(iq.to, Jid::new("", Server::Group));

        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("expected NodeContent::Nodes");
        };
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].tag, "pictures");

        let pics: Vec<_> = nodes[0].get_children_by_tag("picture").collect();
        assert_eq!(pics.len(), 2);

        assert_eq!(
            pics[0]
                .attrs
                .get("sub_group_jid")
                .map(|v| v.as_str())
                .as_deref(),
            Some("120363000000000001@g.us")
        );
        assert_eq!(
            pics[0].attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("preview")
        );
        assert_eq!(
            pics[0].attrs.get("query").map(|v| v.as_str()).as_deref(),
            Some("url")
        );

        assert_eq!(
            pics[1]
                .attrs
                .get("sub_group_jid")
                .map(|v| v.as_str())
                .as_deref(),
            Some("120363000000000002@g.us")
        );
        assert_eq!(
            pics[1].attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("image")
        );
        assert_eq!(
            pics[1].attrs.get("query").map(|v| v.as_str()).as_deref(),
            Some("url")
        );
    }

    #[test]
    fn test_get_group_profile_pictures_build_iq_community_routing() {
        let community: Jid = "120363000000000099@g.us".parse().unwrap();
        let entry = GroupPictureEntry::new(&community, PictureType::Image)
            .with_existing_id("photo-42")
            .as_parent_group(true);

        let iq = GetGroupProfilePicturesIq::with_entries(vec![entry])
            .with_to_jid(community.clone())
            .build_iq();

        assert_eq!(iq.namespace, GROUP_IQ_NAMESPACE);
        assert_eq!(iq.to, community);

        let Some(NodeContent::Nodes(nodes)) = &iq.content else {
            panic!("expected NodeContent::Nodes");
        };
        assert_eq!(nodes[0].tag, "pictures");

        let pics: Vec<_> = nodes[0].get_children_by_tag("picture").collect();
        assert_eq!(pics.len(), 1);
        assert_eq!(
            pics[0]
                .attrs
                .get("parent_group_jid")
                .map(|v| v.as_str())
                .as_deref(),
            Some("120363000000000099@g.us")
        );
        assert_eq!(
            pics[0].attrs.get("id").map(|v| v.as_str()).as_deref(),
            Some("photo-42")
        );
        assert_eq!(
            pics[0].attrs.get("type").map(|v| v.as_str()).as_deref(),
            Some("image")
        );
        assert_eq!(
            pics[0].attrs.get("query").map(|v| v.as_str()).as_deref(),
            Some("url")
        );
    }

    #[test]
    fn test_get_group_profile_pictures_parse_response_with_status_codes() {
        let group1: Jid = "120363000000000001@g.us".parse().unwrap();
        let group2: Jid = "120363000000000002@g.us".parse().unwrap();
        let group3: Jid = "120363000000000003@g.us".parse().unwrap();
        let group4: Jid = "120363000000000004@g.us".parse().unwrap();

        let spec = GetGroupProfilePicturesIq::new(&[
            group1.clone(),
            group2.clone(),
            group3.clone(),
            group4.clone(),
        ]);

        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("pictures")
                .children([
                    // 1. Success
                    NodeBuilder::new("picture")
                        .attr("sub_group_jid", "120363000000000001@g.us")
                        .attr("id", "pic-1")
                        .attr("url", "https://pps.whatsapp.net/pic1.jpg")
                        .attr("direct_path", "/v/pic1.jpg")
                        .build(),
                    // 2. Unchanged (status 304)
                    NodeBuilder::new("picture")
                        .attr("sub_group_jid", "120363000000000002@g.us")
                        .attr("status", "304")
                        .build(),
                    // 3. Not found (status 204)
                    NodeBuilder::new("picture")
                        .attr("sub_group_jid", "120363000000000003@g.us")
                        .attr("status", "204")
                        .build(),
                    // 4. Server error (status 500)
                    NodeBuilder::new("picture")
                        .attr("parent_group_jid", "120363000000000004@g.us")
                        .attr("status", "500")
                        .build(),
                ])
                .build()])
            .build();

        let results = spec.parse_response(&response.as_node_ref()).unwrap();
        assert_eq!(results.len(), 4);

        // Group 1: Found
        assert_eq!(results[0].group_jid, group1);
        assert!(results[0].is_found());
        assert!(!results[0].is_unchanged());
        assert!(!results[0].is_not_found());
        assert_eq!(
            results[0].url.as_deref(),
            Some("https://pps.whatsapp.net/pic1.jpg")
        );
        assert_eq!(results[0].photo_id.as_deref(), Some("pic-1"));
        assert_eq!(
            results[0].outcome(),
            GroupProfilePictureOutcome::Found {
                url: "https://pps.whatsapp.net/pic1.jpg".to_string(),
                direct_path: Some("/v/pic1.jpg".to_string()),
                photo_id: Some("pic-1".to_string()),
            }
        );

        // Group 2: Unchanged (304)
        assert_eq!(results[1].group_jid, group2);
        assert!(results[1].is_unchanged());
        assert_eq!(results[1].status, Some(304));
        assert_eq!(results[1].outcome(), GroupProfilePictureOutcome::Unchanged);

        // Group 3: NotFound (204)
        assert_eq!(results[2].group_jid, group3);
        assert!(results[2].is_not_found());
        assert_eq!(results[2].status, Some(204));
        assert_eq!(results[2].outcome(), GroupProfilePictureOutcome::NotFound);

        // Group 4: Server Error (500)
        assert_eq!(results[3].group_jid, group4);
        assert_eq!(results[3].status, Some(500));
        assert_eq!(
            results[3].outcome(),
            GroupProfilePictureOutcome::Error { code: 500 }
        );
    }

    #[test]
    fn test_get_group_profile_pictures_parse_malformed_jid_fails() {
        let group: Jid = "120363000000000001@g.us".parse().unwrap();
        let spec = GetGroupProfilePicturesIq::new(&[group]);

        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("pictures")
                .children([NodeBuilder::new("picture")
                    .attr("sub_group_jid", "invalid@@@")
                    .attr("status", "200")
                    .build()])
                .build()])
            .build();

        assert!(spec.parse_response(&response.as_node_ref()).is_err());
    }
}
