//! Community feature.
//!
//! Communities are parent groups that contain linked subgroups.
//! Uses the `w:g2` IQ namespace for mutations and MEX (GraphQL) for metadata queries.

use crate::client::Client;
use crate::features::groups::GroupError;
use crate::features::groups::GroupMetadata;
use crate::features::groups::GroupParticipant;
use crate::features::groups::GroupParticipantOptions;
use crate::features::groups::ParticipantChangeResponse;
use crate::features::groups::PreviousDescription;
use crate::features::groups::SubgroupKind;
use crate::features::mex::{MexError, mex_request};
use crate::request::IqError;
use thiserror::Error;
use wacore::iq::groups::LinkedGroupJoinKind;
use wacore::iq::groups::{
    CommunityCreateIq, CommunityCreateSettings, CommunityParticipatingIq,
    CommunityParticipatingOverviewIq, DeleteCommunityIq, GetLinkedGroupsParticipantsIq,
    GroupCreateOptions, GroupCreationKind, GroupDescription, GroupSubject, JoinGroupResult,
    JoinLinkedGroupIq, LeaveCommunityIq, LinkSubgroup, LinkSubgroupsIq, QueryLinkedGroupIq,
    SetAllowSubgroupSuggestionsIq, UnlinkSubgroupsIq,
};
use wacore::iq::mex_operations::{fetch_all_subgroups, query_subgroup_participant_count};
use wacore_binary::Jid;

/// How the subgroup queries say the request came from a user acting now, which
/// is the only context WA Web sends from the web client.
const SUBGROUP_QUERY_CONTEXT: &str = "INTERACTIVE";

/// Error returned by community operations.
#[derive(Error)]
#[non_exhaustive]
pub enum CommunityError {
    /// A `w:g2` IQ to the server failed.
    #[error("{0}")]
    Iq(#[from] IqError),
    /// A MEX (GraphQL) metadata query/mutation failed or returned bad data.
    #[error("{0}")]
    Mex(#[from] MexError),
    /// A delegated group operation failed (e.g. setting the community description).
    #[error("{0}")]
    Group(#[from] GroupError),
    /// The request was malformed or the server response was missing required data.
    #[error("invalid community request: {0}")]
    InvalidRequest(String),
    /// The subgroup join was received but requires membership approval: the
    /// caller is not in the group yet.
    #[error("subgroup join requires membership approval: {0}")]
    MembershipApprovalRequired(Jid),
    /// The IQ succeeded but the parent community refused the exit.
    #[error("community leave failed with status {0}")]
    LeaveRejected(u32),
    /// Creation succeeded, but a follow-up configuration step failed.
    /// Resume configuration on `created_jid`; do not create another community.
    #[error("community {created_jid} created, but {step:?} failed: {source}")]
    ConfigurationFailed {
        created_jid: Jid,
        step: CommunityConfigurationStep,
        #[source]
        source: Box<GroupError>,
    },
}

impl std::fmt::Debug for CommunityError {
    #[inline(never)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

/// A follow-up step after remote community creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommunityConfigurationStep {
    SetDescription,
}

// Types

/// Options for creating a new community.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CreateCommunityOptions {
    pub name: GroupSubject,
    pub description: Option<GroupDescription>,
    /// Community settings. Defaults to closed with a general chat,
    /// matching the Web community creation action.
    pub settings: CommunityCreateSettings,
}

impl CreateCommunityOptions {
    /// Validate the name and select the default community configuration.
    pub fn new(name: impl Into<String>) -> Result<Self, CommunityError> {
        let name = GroupSubject::new(name)
            .map_err(|error| CommunityError::InvalidRequest(error.to_string()))?;
        Ok(Self {
            name,
            description: None,
            settings: CommunityCreateSettings::builder()
                .closed(true)
                .allow_non_admin_sub_group_creation(false)
                .create_general_chat(true)
                .build(),
        })
    }

    /// Supply a description validated by the same contract as group updates.
    pub fn with_description(mut self, description: GroupDescription) -> Self {
        self.description = Some(description);
        self
    }

    fn validate(&self) -> Result<(), CommunityError> {
        // Response parsing exposes unchecked constructors on these newtypes;
        // revalidate public inputs so they cannot bypass the preflight boundary.
        GroupSubject::new(self.name.as_str())
            .map_err(|error| CommunityError::InvalidRequest(error.to_string()))?;
        if let Some(description) = &self.description {
            GroupDescription::new(description.as_str())
                .map_err(|error| CommunityError::InvalidRequest(error.to_string()))?;
        }
        Ok(())
    }
}

/// Result of creating a community.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CreateCommunityResult {
    pub metadata: GroupMetadata,
}

/// Visibility selected when a subgroup is created or linked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum SubgroupVisibility {
    /// The subgroup appears in the community's subgroup list.
    #[default]
    Visible,
    /// The subgroup is omitted from the community's subgroup list for users
    /// who are not members. Visibility cannot be changed after linking.
    Hidden,
}

/// Options for creating a subgroup already linked to a community.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CreateSubgroupOptions {
    pub name: String,
    pub participants: Vec<Jid>,
    pub parent_jid: Jid,
    pub visibility: SubgroupVisibility,
}

impl CreateSubgroupOptions {
    /// Create visible-by-default subgroup options.
    pub fn new(name: impl Into<String>, participants: &[Jid], parent_jid: impl Into<Jid>) -> Self {
        Self {
            name: name.into(),
            participants: participants.to_vec(),
            parent_jid: parent_jid.into(),
            visibility: SubgroupVisibility::Visible,
        }
    }

    /// Set the visibility selected at subgroup creation time.
    pub fn with_visibility(mut self, visibility: SubgroupVisibility) -> Self {
        self.visibility = visibility;
        self
    }
}

/// Options for linking one existing group to a community.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LinkSubgroupOptions {
    pub jid: Jid,
    pub visibility: SubgroupVisibility,
}

impl LinkSubgroupOptions {
    /// Create link options for one group.
    pub fn new(jid: impl Into<Jid>, visibility: SubgroupVisibility) -> Self {
        Self {
            jid: jid.into(),
            visibility,
        }
    }
}

/// A subgroup within a community.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CommunitySubgroup {
    pub id: Jid,
    pub subject: String,
    pub participant_count: Option<u32>,
    /// Server-reported subgroup creation timestamp, when available.
    pub creation: Option<u64>,
    /// Server-reported subgroup creator, when available.
    pub owner: Option<Jid>,
    /// Which subgroup role this subgroup plays.
    pub kind: SubgroupKind,
    /// Whether this subgroup is hidden from non-members in the community.
    pub visibility: SubgroupVisibility,
}

impl CommunitySubgroup {
    /// Whether this is the community's default announcement subgroup.
    pub fn is_default_sub_group(&self) -> bool {
        self.kind == SubgroupKind::Announcement
    }

    /// Whether this is the community's general chat subgroup.
    pub fn is_general_chat(&self) -> bool {
        self.kind == SubgroupKind::General
    }

    /// Whether this subgroup is hidden from non-members.
    pub fn is_hidden_group(&self) -> bool {
        self.visibility == SubgroupVisibility::Hidden
    }
}

/// A server-reported failure for one subgroup in a batch operation.
/// Numeric codes are preserved, including codes unknown to this library.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SubgroupFailure {
    pub jid: Jid,
    pub code: u32,
}

impl SubgroupFailure {
    /// Construct a failure for mocks or host adapters.
    pub fn new(jid: impl Into<Jid>, code: u32) -> Self {
        Self {
            jid: jid.into(),
            code,
        }
    }
}

/// Result of linking subgroups to a community.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LinkSubgroupsResult {
    pub linked_jids: Vec<Jid>,
    pub failed_groups: Vec<SubgroupFailure>,
}

/// Result of unlinking subgroups from a community.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct UnlinkSubgroupsResult {
    pub unlinked_jids: Vec<Jid>,
    pub failed_groups: Vec<SubgroupFailure>,
}

// Feature handle

pub struct Community<'a> {
    client: &'a Client,
}

impl<'a> Community<'a> {
    pub(crate) fn new(client: &'a Client) -> Self {
        Self { client }
    }

    /// Create a new community.
    ///
    /// All local inputs are validated before the create IQ. A description is
    /// configured via a follow-up IQ; this is not an atomic operation and has
    /// no rollback or automatic retry. [`CommunityError::ConfigurationFailed`]
    /// preserves the created JID, failed step and cause. Resume with
    /// [`crate::features::groups::Groups::set_description`] on that JID and
    /// [`PreviousDescription::Resolve`] to observe the current description token.
    /// Cancellation after creation is not covered by this returned-error contract.
    pub async fn create(
        &self,
        options: CreateCommunityOptions,
    ) -> Result<CreateCommunityResult, CommunityError> {
        options.validate()?;
        let description = options.description;

        // Keep description configuration and its recoverable partial-success error.
        let group = self
            .client
            .execute(CommunityCreateIq::new(&options.name, options.settings))
            .await
            .map_err(GroupError::from)?;
        let mut metadata = GroupMetadata::from(group);

        if let Some(description) = description {
            let desc_text = description.as_str().to_owned();
            self.client
                .groups()
                // No description was supplied on the create IQ. Use the
                // optimistic absence check for this first configuration attempt.
                .set_description(&metadata.id, Some(description), PreviousDescription::Absent)
                .await
                .map_err(|source| CommunityError::ConfigurationFailed {
                    created_jid: metadata.id.clone(),
                    step: CommunityConfigurationStep::SetDescription,
                    source: Box::new(source),
                })?;
            metadata.description = Some(desc_text);
        }

        Ok(CreateCommunityResult { metadata })
    }

    /// Create a subgroup already linked to a parent group.
    pub async fn create_subgroup(
        &self,
        name: impl Into<String>,
        participants: &[Jid],
        parent_jid: impl Into<Jid>,
    ) -> Result<CreateCommunityResult, CommunityError> {
        self.create_subgroup_with_options(CreateSubgroupOptions::new(
            name,
            participants,
            parent_jid,
        ))
        .await
    }

    /// Create a subgroup with an explicit add-time visibility.
    pub async fn create_subgroup_with_options(
        &self,
        options: CreateSubgroupOptions,
    ) -> Result<CreateCommunityResult, CommunityError> {
        let name = GroupSubject::new(options.name)
            .map_err(|error| CommunityError::InvalidRequest(error.to_string()))?;
        let mut create_options = GroupCreateOptions::new(name.into_string()).with_participants(
            options
                .participants
                .into_iter()
                .map(GroupParticipantOptions::new)
                .collect(),
        );
        create_options.kind = GroupCreationKind::Subgroup {
            parent: options.parent_jid,
        };
        create_options.hidden_group = options.visibility == SubgroupVisibility::Hidden;
        let metadata = self
            .client
            .groups()
            .create_group(create_options)
            .await?
            .metadata;
        Ok(CreateCommunityResult { metadata })
    }

    /// Leave a community and its linked groups without deactivating the community.
    ///
    /// A successful exit invalidates the parent's routing snapshot. The response
    /// names only the parent, and cached rosters contain no parent links. Linked
    /// subgroup rosters can remain stale until their removal notifications arrive
    /// or the caller refreshes them.
    pub async fn leave(&self, community_jid: &Jid) -> Result<(), CommunityError> {
        let spec = LeaveCommunityIq::new(community_jid)
            .map_err(|error| CommunityError::InvalidRequest(error.to_string()))?;
        let code = self.client.execute(spec).await?;
        if code != 200 {
            return Err(CommunityError::LeaveRejected(code));
        }
        self.client
            .lock_group_metadata(community_jid)
            .await
            .invalidate()
            .await;
        Ok(())
    }

    /// Allow or disallow suggestions for new subgroups from non-admin members.
    pub async fn set_allow_subgroup_suggestions(
        &self,
        community_jid: &Jid,
        enabled: bool,
    ) -> Result<(), CommunityError> {
        let spec = SetAllowSubgroupSuggestionsIq::new(community_jid, enabled)
            .map_err(|error| CommunityError::InvalidRequest(error.to_string()))?;
        self.client.execute(spec).await?;
        Ok(())
    }

    /// Deactivate (delete) a community. Subgroups are unlinked but not deleted.
    pub async fn deactivate(&self, community_jid: impl Into<Jid>) -> Result<(), CommunityError> {
        let community_jid = &community_jid.into();
        self.client
            .execute(DeleteCommunityIq::new(community_jid))
            .await?;
        Ok(())
    }

    /// Remove participants from the parent and all linked groups.
    pub async fn remove_participants(
        &self,
        community_jid: impl Into<Jid>,
        participants: &[Jid],
    ) -> Result<Vec<ParticipantChangeResponse>, CommunityError> {
        Ok(self
            .client
            .groups()
            .remove_participants_including_linked_groups(community_jid, participants)
            .await?)
    }

    /// Link existing groups as subgroups of a community.
    pub async fn link_subgroups(
        &self,
        community_jid: impl Into<Jid>,
        subgroup_jids: &[Jid],
    ) -> Result<LinkSubgroupsResult, CommunityError> {
        let options = subgroup_jids
            .iter()
            .cloned()
            .map(|jid| LinkSubgroupOptions::new(jid, SubgroupVisibility::Visible))
            .collect::<Vec<_>>();
        self.link_subgroups_with_options(community_jid, &options)
            .await
    }

    /// Link existing groups with an explicit visibility for each group.
    /// A single request may mix visible and hidden groups.
    pub async fn link_subgroups_with_options(
        &self,
        community_jid: impl Into<Jid>,
        subgroup_options: &[LinkSubgroupOptions],
    ) -> Result<LinkSubgroupsResult, CommunityError> {
        let community_jid = &community_jid.into();
        let groups = subgroup_options
            .iter()
            .map(|option| LinkSubgroup {
                jid: option.jid.clone(),
                hidden_group: option.visibility == SubgroupVisibility::Hidden,
            })
            .collect::<Vec<_>>();
        let response = self
            .client
            .execute(LinkSubgroupsIq::new_with_groups(community_jid, &groups))
            .await?;

        let mut linked_jids = Vec::with_capacity(response.groups.len());
        let mut failed_groups = Vec::with_capacity(response.groups.len());

        for group in response.groups {
            if let Some(error) = group.error {
                failed_groups.push(SubgroupFailure::new(group.jid, error));
            } else {
                linked_jids.push(group.jid);
            }
        }

        Ok(LinkSubgroupsResult {
            linked_jids,
            failed_groups,
        })
    }

    /// Unlink subgroups from a community.
    pub async fn unlink_subgroups(
        &self,
        community_jid: impl Into<Jid>,
        subgroup_jids: &[Jid],
        remove_orphan_members: bool,
    ) -> Result<UnlinkSubgroupsResult, CommunityError> {
        let community_jid = &community_jid.into();
        let response = self
            .client
            .execute(UnlinkSubgroupsIq::new(
                community_jid,
                subgroup_jids,
                remove_orphan_members,
            ))
            .await?;

        let mut unlinked_jids = Vec::with_capacity(response.groups.len());
        let mut failed_groups = Vec::with_capacity(response.groups.len());

        for group in response.groups {
            if let Some(error) = group.error {
                failed_groups.push(SubgroupFailure::new(group.jid, error));
            } else {
                unlinked_jids.push(group.jid);
            }
        }

        Ok(UnlinkSubgroupsResult {
            unlinked_jids,
            failed_groups,
        })
    }

    /// Fetch all subgroups of a community via MEX (GraphQL).
    pub async fn get_subgroups(
        &self,
        community_jid: &Jid,
    ) -> Result<Vec<CommunitySubgroup>, CommunityError> {
        let response = self
            .client
            .mex()
            .execute(mex_request!(fetch_all_subgroups {
                group_id: Some(community_jid.to_string()),
                query_context: Some(SUBGROUP_QUERY_CONTEXT.to_string()),
                // WA Web names a subgroup the user has already joined here, to
                // steer which subgroups come back first. There is no such hint
                // to give from this API, and WA Web omits it in that case too.
                sub_group_hint_id: None,
            }))
            .await?;

        let data = response.data.ok_or_else(|| {
            CommunityError::InvalidRequest("MEX response missing data field".into())
        })?;

        let group_query = mex_subgroup_group_query(&data)?;
        let default_sub = group_query
            .get("default_sub_group")
            .filter(|value| !value.is_null())
            .ok_or_else(|| {
                CommunityError::InvalidRequest("MEX response missing default_sub_group".into())
            })?;
        let mut subgroups = vec![parse_subgroup_node(default_sub, true).ok_or_else(|| {
            CommunityError::InvalidRequest("MEX response malformed default_sub_group".into())
        })?];

        for edge in mex_subgroup_edges(group_query)? {
            let node = mex_subgroup_edge_node(edge)?;
            subgroups.push(parse_subgroup_node(node, false).ok_or_else(|| {
                CommunityError::InvalidRequest("MEX response malformed subgroup node".into())
            })?);
        }

        Ok(subgroups)
    }

    /// List every parent community the account participates in as slim overviews.
    ///
    /// Always hits the network (one `participating` IQ sent as the overview
    /// projection: no `<participants>` / `<description>` children requested)
    /// and parses only id, subject, size, and the community-hierarchy flags
    /// per community — participants are never collected. For full metadata use
    /// [`Community::fetch_participating_metadata`].
    pub async fn list_participating(
        &self,
    ) -> Result<Vec<crate::features::groups::GroupOverview>, CommunityError> {
        let response = self
            .client
            .execute(CommunityParticipatingOverviewIq::new())
            .await?;
        Ok(response
            .groups
            .iter()
            .map(crate::features::groups::GroupOverview::from_overview_data)
            .collect())
    }

    /// Fetch full metadata for every parent community the account participates
    /// in. Always hits the network; protocol data only, no LID/PN backfill —
    /// call [`Groups::resolve_participant_addresses`](crate::features::groups::Groups::resolve_participant_addresses)
    /// per result when PN-keyed display data is needed.
    pub async fn fetch_participating_metadata(
        &self,
    ) -> Result<std::collections::HashMap<Jid, GroupMetadata>, CommunityError> {
        let response = self.client.execute(CommunityParticipatingIq::new()).await?;
        let result: std::collections::HashMap<Jid, GroupMetadata> = response
            .groups
            .into_iter()
            .map(|community| {
                let id = community.id.clone();
                (id, GroupMetadata::from(community))
            })
            .collect();

        Ok(result)
    }

    /// Fetch participant counts per subgroup via MEX (GraphQL).
    pub async fn get_subgroup_participant_counts(
        &self,
        community_jid: &Jid,
    ) -> Result<Vec<(Jid, u32)>, CommunityError> {
        let response = self
            .client
            .mex()
            .execute(mex_request!(query_subgroup_participant_count {
                input: Some({
                    let mut value = query_subgroup_participant_count::Input::default();
                    value.group_jid = Some(community_jid.to_string());
                    value.query_context = Some(SUBGROUP_QUERY_CONTEXT.to_string());
                    value
                }),
            }))
            .await?;

        let data = response.data.ok_or_else(|| {
            CommunityError::InvalidRequest("MEX response missing data field".into())
        })?;

        let group_query = mex_subgroup_group_query(&data)?;
        let edges = mex_subgroup_edges(group_query)?;
        let mut counts = Vec::with_capacity(edges.len());

        for edge in edges {
            let node = mex_subgroup_edge_node(edge)?;
            let id_str = node.get("id").and_then(|id| id.as_str()).ok_or_else(|| {
                CommunityError::InvalidRequest("MEX response malformed subgroup node".into())
            })?;
            let jid: Jid = id_str.parse().map_err(|_| {
                CommunityError::InvalidRequest("MEX response malformed subgroup node".into())
            })?;
            // Web passes the count through as-is. Absent and null keep the
            // existing zero default. A present value must fit this SDK's
            // u32 count, so validate it as an SDK type boundary.
            let count = match node
                .get("total_participants_count")
                .or_else(|| node.get("participants_count"))
            {
                None => 0,
                Some(value) if value.is_null() => 0,
                Some(value) => {
                    let raw = json_u64(value).ok_or_else(|| {
                        CommunityError::InvalidRequest(
                            "MEX response malformed subgroup participant count".into(),
                        )
                    })?;
                    u32::try_from(raw).map_err(|_| {
                        CommunityError::InvalidRequest(
                            "MEX response subgroup participant count out of range".into(),
                        )
                    })?
                }
            };
            counts.push((jid, count));
        }

        Ok(counts)
    }

    /// Query a linked subgroup's metadata from the parent community.
    pub async fn query_linked_group(
        &self,
        community_jid: impl Into<Jid>,
        subgroup_jid: impl Into<Jid>,
    ) -> Result<GroupMetadata, CommunityError> {
        let community_jid = &community_jid.into();
        let subgroup_jid = &subgroup_jid.into();
        let response = self
            .client
            .execute(QueryLinkedGroupIq::new(community_jid, subgroup_jid))
            .await?;
        Ok(GroupMetadata::from(response))
    }

    /// Join a regular or announcement subgroup and distinguish admission from a
    /// pending request. This sends one IQ and does not fetch subgroup metadata.
    pub async fn join_subgroup_with_kind(
        &self,
        community_jid: &Jid,
        subgroup_jid: &Jid,
        kind: SubgroupKind,
    ) -> Result<JoinGroupResult, CommunityError> {
        let kind = match kind {
            SubgroupKind::Announcement => LinkedGroupJoinKind::Announcement,
            SubgroupKind::General | SubgroupKind::Regular => LinkedGroupJoinKind::Regular,
        };
        let spec = JoinLinkedGroupIq::new(community_jid, subgroup_jid)
            .with_kind(kind)
            .map_err(|error| CommunityError::InvalidRequest(error.to_string()))?;
        let result = self.client.execute(spec).await?;
        if let JoinGroupResult::Joined(jid) = &result {
            self.client
                .lock_group_metadata(jid)
                .await
                .invalidate()
                .await;
        }
        Ok(result)
    }

    /// Join a linked subgroup via the parent community.
    ///
    /// The join RPC itself carries no metadata (WA Web's success variants hold
    /// no fields), so a joined result is followed by a metadata query. An
    /// approval-pending join is reported rather than resolved: the caller is
    /// not in the group, so there is no metadata to return.
    pub async fn join_subgroup(
        &self,
        community_jid: impl Into<Jid>,
        subgroup_jid: impl Into<Jid>,
    ) -> Result<GroupMetadata, CommunityError> {
        let community_jid = &community_jid.into();
        let subgroup_jid = &subgroup_jid.into();
        match self
            .client
            .execute(JoinLinkedGroupIq::new(community_jid, subgroup_jid))
            .await?
        {
            JoinGroupResult::Joined(_) => {
                self.query_linked_group(community_jid, subgroup_jid).await
            }
            JoinGroupResult::PendingApproval(jid) => {
                Err(CommunityError::MembershipApprovalRequired(jid))
            }
        }
    }

    /// Get all participants across all linked groups of a community.
    pub async fn get_linked_groups_participants(
        &self,
        community_jid: impl Into<Jid>,
    ) -> Result<Vec<GroupParticipant>, CommunityError> {
        let community_jid = &community_jid.into();
        let response = self
            .client
            .execute(GetLinkedGroupsParticipantsIq::new(community_jid))
            .await?;
        Ok(response.into_iter().map(Into::into).collect())
    }
}

fn json_u64(value: &serde_json::Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse::<u64>().ok())
}

fn json_jid(value: &serde_json::Value) -> Option<Jid> {
    if let Some(value) = value.as_str() {
        return value.parse().ok();
    }

    let object = value.as_object()?;
    ["id", "lid", "pn"]
        .into_iter()
        .filter_map(|field| object.get(field)?.as_str())
        .find_map(|value| value.parse().ok())
}

fn json_bool(value: &serde_json::Value) -> Option<bool> {
    value.as_bool().or_else(|| match value.as_str()? {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    })
}

fn mex_subgroup_group_query(
    data: &serde_json::Value,
) -> Result<&serde_json::Value, CommunityError> {
    data.get("xwa2_group_query_by_id")
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            CommunityError::InvalidRequest("MEX response missing xwa2_group_query_by_id".into())
        })
}

fn mex_subgroup_edges(
    group_query: &serde_json::Value,
) -> Result<&[serde_json::Value], CommunityError> {
    group_query
        .get("sub_groups")
        .and_then(|sub_groups| sub_groups.get("edges"))
        .and_then(|edges| edges.as_array())
        .map(|edges| edges.as_slice())
        .ok_or_else(|| {
            CommunityError::InvalidRequest("MEX response missing sub_groups.edges".into())
        })
}

fn mex_subgroup_edge_node(edge: &serde_json::Value) -> Result<&serde_json::Value, CommunityError> {
    edge.get("node")
        .filter(|node| !node.is_null())
        .ok_or_else(|| CommunityError::InvalidRequest("MEX response missing subgroup node".into()))
}

fn parse_subgroup_node(node: &serde_json::Value, is_default: bool) -> Option<CommunitySubgroup> {
    let id_str = node.get("id")?.as_str()?;
    let jid: Jid = id_str.parse().ok()?;

    // Subject can be a plain string or an object {"value": "..."}
    let subject = node
        .get("subject")
        .and_then(|s| {
            s.as_str().map(|v| v.to_string()).or_else(|| {
                s.get("value")
                    .and_then(|v| v.as_str())
                    .map(|v| v.to_string())
            })
        })
        .unwrap_or_default();

    let participant_count = node
        .get("participants_count")
        .or_else(|| node.get("total_participants_count"))
        .and_then(json_u64)
        .and_then(|count| u32::try_from(count).ok());

    let creation = node
        .get("creation")
        .or_else(|| node.get("creation_time"))
        .and_then(json_u64)
        .or_else(|| node.get("subject")?.get("creation_time").and_then(json_u64));
    let owner = node
        .get("creator")
        .or_else(|| node.get("owner"))
        .and_then(json_jid)
        .or_else(|| node.get("subject")?.get("creator").and_then(json_jid));

    // Check if properties indicate general chat
    let is_general_from_props = node
        .get("properties")
        .and_then(|p| p.get("general_chat"))
        .and_then(json_bool)
        .unwrap_or(false);
    let is_hidden_group = node
        .get("properties")
        .and_then(|p| p.get("hidden_group"))
        .and_then(json_bool)
        .unwrap_or(false);

    Some(CommunitySubgroup {
        id: jid,
        subject,
        participant_count,
        creation,
        owner,
        // The default announcement subgroup and the general chat are
        // distinct roles; a node claiming both reads as the default,
        // matching the hierarchy normalization precedence.
        kind: if is_default {
            SubgroupKind::Announcement
        } else if is_general_from_props {
            SubgroupKind::General
        } else {
            SubgroupKind::Regular
        },
        visibility: if is_hidden_group {
            SubgroupVisibility::Hidden
        } else {
            SubgroupVisibility::Visible
        },
    })
}

impl Client {
    pub fn community(&self) -> Community<'_> {
        Community::new(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[tokio::test]
    async fn leave_requires_a_matching_successful_parent_result() {
        use wacore_binary::builder::NodeBuilder;
        for (parent, code) in [
            (Some(community_jid()), None),
            (Some(community_jid()), Some("403")),
            (Some(community_jid()), Some("bad")),
            (Some(Jid::group("999")), None),
            (None, None),
        ] {
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
            let task = {
                let client = client.clone();
                tokio::spawn(async move { client.community().leave(&community_jid()).await })
            };
            let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
            let sent = sent.get();
            assert_eq!(sent.attrs().optional_string("to").as_deref(), Some("g.us"));
            assert_eq!(sent.attrs().optional_string("type").as_deref(), Some("set"));
            assert_eq!(
                sent.attrs().optional_string("xmlns").as_deref(),
                Some("w:g2")
            );
            let linked = sent
                .get_optional_child_by_tag(&["leave", "linked_groups"])
                .unwrap();
            assert_eq!(
                linked.attrs().optional_jid("parent_group_jid"),
                Some(community_jid())
            );
            let id = sent.attrs().optional_string("id").unwrap().into_owned();
            let results: Vec<_> = parent
                .iter()
                .map(|jid| {
                    let mut row = NodeBuilder::new("linked_groups").attr("parent_group_jid", jid);
                    if let Some(code) = code {
                        row = row.attr("error", code);
                    }
                    row.build()
                })
                .collect();
            let reply = NodeBuilder::new("iq")
                .attr("id", &id)
                .attr("type", "result")
                .attr("from", "g.us")
                .children([NodeBuilder::new("leave").children(results).build()])
                .build();
            crate::test_utils::answer_iq(&client, &id, &reply).await;
            let result = task.await.unwrap();
            match code {
                Some("403") => assert!(matches!(result, Err(CommunityError::LeaveRejected(403)))),
                None if parent == Some(community_jid()) => result.unwrap(),
                _ => assert!(matches!(result, Err(CommunityError::Iq(_)))),
            }
        }
    }

    #[tokio::test]
    async fn typed_join_returns_the_outcome_without_an_extra_query() {
        use wacore_binary::builder::NodeBuilder;
        for (kind, wire) in [
            (SubgroupKind::Regular, "sub_group"),
            (SubgroupKind::General, "sub_group"),
            (SubgroupKind::Announcement, "default_sub_group"),
        ] {
            for pending in [true, false] {
                let (client, transport) = crate::test_utils::create_iq_test_client().await;
                let task = {
                    let client = client.clone();
                    tokio::spawn(async move {
                        client
                            .community()
                            .join_subgroup_with_kind(&community_jid(), &Jid::group("123"), kind)
                            .await
                    })
                };
                let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
                let sent = sent.get();
                assert_eq!(sent.attrs().optional_jid("to"), Some(community_jid()));
                let join = sent.get_optional_child("join_linked_group").unwrap();
                assert_eq!(join.attrs().optional_string("type").as_deref(), Some(wire));
                assert_eq!(join.attrs().optional_jid("jid"), Some(Jid::group("123")));
                let id = sent.attrs().optional_string("id").unwrap().into_owned();
                let mut reply = NodeBuilder::new("iq")
                    .attr("id", &id)
                    .attr("type", "result")
                    .attr("from", community_jid());
                if pending {
                    reply =
                        reply.children([NodeBuilder::new("membership_approval_request").build()]);
                }
                crate::test_utils::answer_iq(&client, &id, &reply.build()).await;
                let result = task.await.unwrap().unwrap();
                assert_eq!(
                    result,
                    if pending {
                        JoinGroupResult::PendingApproval(Jid::group("123"))
                    } else {
                        JoinGroupResult::Joined(Jid::group("123"))
                    }
                );
                assert_eq!(transport.sent_count(), 1);
            }
        }
    }

    #[tokio::test]
    async fn suggestion_permission_uses_the_parent_property_and_its_inverse() {
        for (enabled, tag) in [
            (true, "allow_non_admin_sub_group_creation"),
            (false, "not_allow_non_admin_sub_group_creation"),
        ] {
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
            let task = {
                let client = client.clone();
                tokio::spawn(async move {
                    client
                        .community()
                        .set_allow_subgroup_suggestions(&community_jid(), enabled)
                        .await
                })
            };
            let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
            let sent = sent.get();
            assert_eq!(sent.attrs().optional_jid("to"), Some(community_jid()));
            assert_eq!(sent.children().unwrap()[0].tag.as_ref(), tag);
            let id = sent.attrs().optional_string("id").unwrap().into_owned();
            crate::test_utils::answer_iq(&client, &id, &iq_response(&id, vec![])).await;
            task.await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn non_group_targets_fail_before_sending() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let api = client.community();
        let user = Jid::lid("123");
        assert!(api.leave(&user).await.is_err());
        assert!(
            api.set_allow_subgroup_suggestions(&user, true)
                .await
                .is_err()
        );
        assert!(
            api.join_subgroup_with_kind(&community_jid(), &user, SubgroupKind::Regular)
                .await
                .is_err()
        );
        assert_eq!(transport.sent_count(), 0);
    }

    #[tokio::test]
    async fn community_create_sends_only_parent_settings() {
        use wacore_binary::builder::NodeBuilder;
        for closed in [false, true] {
            for allow in [false, true] {
                for general in [false, true] {
                    let (client, transport) = crate::test_utils::create_iq_test_client().await;
                    let mut options = CreateCommunityOptions::new("Fictitious community").unwrap();
                    options.settings.closed = closed;
                    options.settings.allow_non_admin_sub_group_creation = allow;
                    options.settings.create_general_chat = general;
                    let task = {
                        let client = client.clone();
                        tokio::spawn(async move { client.community().create(options).await })
                    };
                    let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
                    let sent = sent.get();
                    assert_eq!(sent.attrs().optional_string("to").as_deref(), Some("g.us"));
                    assert_eq!(
                        sent.attrs().optional_string("xmlns").as_deref(),
                        Some("w:g2")
                    );
                    assert_eq!(sent.attrs().optional_string("type").as_deref(), Some("set"));
                    let create = sent.get_optional_child("create").unwrap();
                    assert_eq!(
                        create.attrs().optional_string("subject").as_deref(),
                        Some("Fictitious community")
                    );
                    let mut expected = vec!["parent"];
                    if allow {
                        expected.push("allow_non_admin_sub_group_creation");
                    }
                    if general {
                        expected.push("create_general_chat");
                    }
                    assert_eq!(
                        create
                            .children()
                            .unwrap()
                            .iter()
                            .map(|n| n.tag.as_ref())
                            .collect::<Vec<_>>(),
                        expected
                    );
                    let parent = create.get_optional_child("parent").unwrap();
                    assert_eq!(
                        parent
                            .attrs()
                            .optional_string("default_membership_approval_mode")
                            .as_deref(),
                        closed.then_some("request_required")
                    );
                    let id = sent.attrs().optional_string("id").unwrap().into_owned();
                    let response = NodeBuilder::new("iq")
                        .attr("id", &id)
                        .attr("type", "error")
                        .attr("from", "g.us")
                        .children([NodeBuilder::new("error")
                            .attr("code", "400")
                            .attr("text", "bad-request")
                            .build()])
                        .build();
                    crate::test_utils::answer_iq(&client, &id, &response).await;
                    assert!(matches!(
                        task.await.unwrap(),
                        Err(CommunityError::Group(GroupError::Iq(
                            IqError::ServerError { code: 400, .. }
                        )))
                    ));
                }
            }
        }
    }

    #[tokio::test]
    async fn invalid_description_sends_no_create_iq() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let mut options = CreateCommunityOptions::new("Fictitious community").unwrap();
        options.description = Some(GroupDescription::new_unchecked("a".repeat(2049)));
        use futures::FutureExt;
        let result = client.community().create(options).now_or_never();
        assert_eq!(transport.sent_count(), 0, "invalid input must send no IQ");
        assert!(matches!(
            result.expect("preflight must finish on first poll"),
            Err(CommunityError::InvalidRequest(_))
        ));
    }

    #[test]
    fn community_options_validate_and_preserve_defaults() {
        let options = CreateCommunityOptions::new("Fictitious community").unwrap();
        assert!(options.settings.closed);
        assert!(!options.settings.allow_non_admin_sub_group_creation);
        assert!(options.settings.create_general_chat);
        assert!(options.description.is_none());
        assert!(CreateCommunityOptions::new("a".repeat(101)).is_err());
        assert!(GroupDescription::new("a".repeat(2049)).is_err());
        assert!(GroupDescription::new("").is_ok());
    }

    #[tokio::test]
    async fn unchecked_invalid_name_sends_no_create_iq() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let mut options = CreateCommunityOptions::new("Fictitious community").unwrap();
        options.name = GroupSubject::new_unchecked("a".repeat(101));
        use futures::FutureExt;
        assert!(matches!(
            client
                .community()
                .create(options)
                .now_or_never()
                .expect("preflight must finish on first poll"),
            Err(CommunityError::InvalidRequest(_))
        ));
        assert_eq!(transport.sent_count(), 0);
    }

    #[tokio::test]
    async fn invalid_subgroup_name_sends_no_create_iq() {
        use futures::FutureExt;
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let result = client
            .community()
            .create_subgroup("a".repeat(101), &[], community_jid())
            .now_or_never()
            .expect("preflight must finish on first poll");
        assert!(matches!(result, Err(CommunityError::InvalidRequest(_))));
        assert_eq!(transport.sent_count(), 0);
    }

    fn iq_response(id: &str, children: Vec<wacore_binary::Node>) -> wacore_binary::Node {
        wacore_binary::builder::NodeBuilder::new("iq")
            .attr("id", id)
            .attr("type", "result")
            .attr("from", community_jid())
            .children(children)
            .build()
    }

    async fn complete_creation(
        client: &std::sync::Arc<Client>,
        transport: &std::sync::Arc<crate::transport::mock::CapturingMockTransport>,
    ) {
        use wacore_binary::builder::NodeBuilder;
        let sent = crate::test_utils::decode_sent_iq(transport, 0).await;
        let sent = sent.get();
        let create = sent.get_optional_child("create").unwrap();
        let parent = create.get_optional_child("parent").unwrap();
        assert_eq!(
            parent
                .attrs()
                .optional_string("default_membership_approval_mode")
                .as_deref(),
            Some("request_required")
        );
        assert_eq!(
            create
                .children()
                .unwrap()
                .iter()
                .map(|n| n.tag.as_ref())
                .collect::<Vec<_>>(),
            ["parent", "create_general_chat"]
        );
        assert!(create.get_optional_child("description").is_none());
        let id = sent.attrs().optional_string("id").unwrap().into_owned();
        crate::test_utils::answer_iq(
            client,
            &id,
            &iq_response(
                &id,
                vec![
                    NodeBuilder::new("group")
                        .attr("id", community_jid())
                        .attr("subject", "Fictitious community")
                        .build(),
                ],
            ),
        )
        .await;
    }

    #[tokio::test]
    async fn valid_description_creates_then_configures() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let task = {
            let client = client.clone();
            tokio::spawn(async move {
                client
                    .community()
                    .create(
                        CreateCommunityOptions::new("Fictitious community")
                            .unwrap()
                            .with_description(
                                GroupDescription::new("Requested description").unwrap(),
                            ),
                    )
                    .await
            })
        };
        complete_creation(&client, &transport).await;
        let set = crate::test_utils::decode_sent_iq(&transport, 1).await;
        let set = set.get();
        let description = set.get_optional_child("description").unwrap();
        assert!(description.attrs().optional_string("prev").is_none());
        assert_eq!(
            description
                .get_optional_child("body")
                .unwrap()
                .content_as_string()
                .as_deref(),
            Some("Requested description")
        );
        let id = set.attrs().optional_string("id").unwrap().into_owned();
        crate::test_utils::answer_iq(&client, &id, &iq_response(&id, vec![])).await;
        let result = task.await.unwrap().unwrap();
        assert_eq!(result.metadata.id, community_jid());
        assert_eq!(
            result.metadata.description.as_deref(),
            Some("Requested description")
        );
        assert_eq!(transport.sent_count(), 2);
    }

    #[tokio::test]
    async fn description_failure_preserves_created_jid_step_and_cause_and_can_resume() {
        use wacore_binary::builder::NodeBuilder;
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let task = {
            let client = client.clone();
            tokio::spawn(async move {
                client
                    .community()
                    .create(
                        CreateCommunityOptions::new("Fictitious community")
                            .unwrap()
                            .with_description(
                                GroupDescription::new("Requested description").unwrap(),
                            ),
                    )
                    .await
            })
        };
        complete_creation(&client, &transport).await;
        let set = crate::test_utils::decode_sent_iq(&transport, 1).await;
        let id = set
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        let failure = NodeBuilder::new("iq")
            .attr("id", &id)
            .attr("type", "error")
            .attr("from", community_jid())
            .children([NodeBuilder::new("error")
                .attr("code", "403")
                .attr("text", "denied")
                .build()])
            .build();
        crate::test_utils::answer_iq(&client, &id, &failure).await;
        let error = task.await.unwrap().unwrap_err();
        assert!(std::error::Error::source(&error).is_some());
        let CommunityError::ConfigurationFailed {
            created_jid,
            step,
            source,
        } = error
        else {
            panic!("expected partial creation error");
        };
        assert_eq!(created_jid, community_jid());
        assert_eq!(step, CommunityConfigurationStep::SetDescription);
        assert!(
            matches!(*source, GroupError::Iq(IqError::ServerError { code: 403, ref text, .. }) if text == "denied")
        );

        let resume = {
            let client = client.clone();
            tokio::spawn(async move {
                client
                    .groups()
                    .set_description(
                        &created_jid,
                        Some(GroupDescription::new("Requested description").unwrap()),
                        PreviousDescription::Resolve,
                    )
                    .await
            })
        };
        let query = crate::test_utils::decode_sent_iq(&transport, 2).await;
        assert!(query.get().get_optional_child("query").is_some());
        let id = query
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        crate::test_utils::answer_iq(
            &client,
            &id,
            &iq_response(
                &id,
                vec![
                    NodeBuilder::new("group")
                        .attr("id", community_jid())
                        .attr("subject", "Fictitious community")
                        .children([NodeBuilder::new("description")
                            .attr("id", "OBSERVED")
                            .children([NodeBuilder::new("body")
                                .string_content("Observed description")
                                .build()])
                            .build()])
                        .build(),
                ],
            ),
        )
        .await;
        let set = crate::test_utils::decode_sent_iq(&transport, 3).await;
        assert_eq!(
            set.get()
                .get_optional_child("description")
                .unwrap()
                .attrs()
                .optional_string("prev")
                .as_deref(),
            Some("OBSERVED")
        );
        let id = set
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        crate::test_utils::answer_iq(&client, &id, &iq_response(&id, vec![])).await;
        resume.await.unwrap().unwrap();
        assert_eq!(
            transport.sent_count(),
            4,
            "resume must not issue another create"
        );
    }

    #[tokio::test]
    async fn link_and_unlink_preserve_all_batch_results_and_unknown_codes() {
        use wacore_binary::builder::NodeBuilder;
        for unlink in [false, true] {
            let (client, transport) = crate::test_utils::create_iq_test_client().await;
            let ids: Vec<Jid> = (2..=5)
                .map(|n| format!("12036300000000000{n}@g.us").parse().unwrap())
                .collect();
            let task = {
                let client = client.clone();
                let ids = ids.clone();
                tokio::spawn(async move {
                    if unlink {
                        let result = client
                            .community()
                            .unlink_subgroups(community_jid(), &ids, false)
                            .await
                            .unwrap();
                        (result.unlinked_jids, result.failed_groups)
                    } else {
                        let result = client
                            .community()
                            .link_subgroups(community_jid(), &ids)
                            .await
                            .unwrap();
                        (result.linked_jids, result.failed_groups)
                    }
                })
            };
            let sent = crate::test_utils::decode_sent_iq(&transport, 0).await;
            let id = sent
                .get()
                .attrs()
                .optional_string("id")
                .unwrap()
                .into_owned();
            let entries = vec![
                NodeBuilder::new("group").attr("jid", &ids[0]).build(),
                NodeBuilder::new("group")
                    .attr("jid", &ids[1])
                    .attr("error", "403")
                    .build(),
                NodeBuilder::new("group").attr("jid", &ids[2]).build(),
                NodeBuilder::new("group")
                    .attr("jid", &ids[3])
                    .attr("error", u32::MAX)
                    .build(),
                NodeBuilder::new("group")
                    .attr("jid", &ids[1])
                    .attr("error", "0")
                    .build(),
            ];
            let batch = if unlink {
                NodeBuilder::new("unlink").children(entries).build()
            } else {
                NodeBuilder::new("links")
                    .children([NodeBuilder::new("link").children(entries).build()])
                    .build()
            };
            crate::test_utils::answer_iq(&client, &id, &iq_response(&id, vec![batch])).await;
            let (successes, failures) = task.await.unwrap();
            assert_eq!(successes, vec![ids[0].clone(), ids[2].clone()]);
            assert_eq!(
                failures,
                vec![
                    SubgroupFailure::new(&ids[1], 403),
                    SubgroupFailure::new(&ids[3], u32::MAX),
                    SubgroupFailure::new(&ids[1], 0)
                ]
            );
        }
    }

    fn community_jid() -> Jid {
        "120363000000000001@g.us"
            .parse()
            .expect("fictitious community")
    }

    /// Regression for the same 400 as the newsletter queries: WhatsApp Web
    /// always sends `query_context`, and only leaves `sub_group_hint_id` out
    /// when it has no joined subgroup to name, which is this client's case.
    #[test]
    fn subgroup_listing_sends_the_query_context_and_omits_only_the_hint() {
        let request = mex_request!(fetch_all_subgroups {
            group_id: Some(community_jid().to_string()),
            query_context: Some(SUBGROUP_QUERY_CONTEXT.to_string()),
            sub_group_hint_id: None,
        });

        assert_eq!(
            request.missing_variables().expect("serialize"),
            vec!["sub_group_hint_id"]
        );
        assert_eq!(
            serde_json::to_value(&request.variables).expect("serialize"),
            serde_json::json!({
                "group_id": "120363000000000001@g.us",
                "query_context": "INTERACTIVE",
            })
        );
    }

    /// The participant count carries the same context, one level down inside
    /// `input`, where the compiler cannot force the decision.
    #[test]
    fn participant_count_input_carries_the_query_context() {
        let request = mex_request!(query_subgroup_participant_count {
            input: Some({
                let mut value = query_subgroup_participant_count::Input::default();
                value.group_jid = Some(community_jid().to_string());
                value.query_context = Some(SUBGROUP_QUERY_CONTEXT.to_string());
                value
            }),
        });

        assert_eq!(
            request.missing_variables().expect("serialize"),
            Vec::<&str>::new()
        );
        assert_eq!(
            serde_json::to_value(&request.variables).expect("serialize"),
            serde_json::json!({
                "input": {
                    "group_jid": "120363000000000001@g.us",
                    "query_context": "INTERACTIVE",
                }
            })
        );
    }

    #[test]
    fn subgroup_parser_preserves_typed_metadata() {
        let node = serde_json::json!({
            "id": "120363000000000002@g.us",
            "subject": {
                "value": "Fictitious subgroup",
                "creation_time": "1700000012"
            },
            "creator": {
                "id": "100000000000002@lid",
                "pn": "15550000002@s.whatsapp.net"
            },
            "total_participants_count": 42,
            "properties": { "general_chat": "1", "hidden_group": "1" }
        });

        let subgroup = parse_subgroup_node(&node, false).expect("valid subgroup");
        assert_eq!(subgroup.subject, "Fictitious subgroup");
        assert_eq!(subgroup.creation, Some(1_700_000_012));
        assert_eq!(subgroup.participant_count, Some(42));
        assert_eq!(subgroup.owner, Some("100000000000002@lid".parse().unwrap()));
        assert_eq!(subgroup.kind, SubgroupKind::General);
        assert_eq!(subgroup.visibility, SubgroupVisibility::Hidden);
        assert!(!subgroup.is_default_sub_group());
    }

    #[test]
    fn subgroup_parser_accepts_legacy_scalar_metadata() {
        let node = serde_json::json!({
            "id": "120363000000000003@g.us",
            "subject": "Legacy subgroup",
            "creation": 1700000024,
            "owner": "15550000003@s.whatsapp.net",
            "properties": { "general_chat": false, "hidden_group": false }
        });

        let subgroup = parse_subgroup_node(&node, true).expect("valid subgroup");
        assert_eq!(subgroup.creation, Some(1_700_000_024));
        assert_eq!(
            subgroup.owner,
            Some("15550000003@s.whatsapp.net".parse().unwrap())
        );
        assert!(!subgroup.is_general_chat());
        assert_eq!(subgroup.visibility, SubgroupVisibility::Visible);
        assert_eq!(subgroup.kind, SubgroupKind::Announcement);
    }

    #[test]
    fn subgroup_parser_accepts_boolean_hidden_metadata() {
        let node = serde_json::json!({
            "id": "120363000000000004@g.us",
            "subject": "Boolean hidden subgroup",
            "properties": { "hidden_group": true }
        });

        let subgroup = parse_subgroup_node(&node, false).expect("valid subgroup");
        assert_eq!(subgroup.visibility, SubgroupVisibility::Hidden);
    }

    async fn answer_mex(
        client: &std::sync::Arc<Client>,
        transport: &std::sync::Arc<crate::transport::mock::CapturingMockTransport>,
        sent_index: usize,
        data: Value,
    ) {
        use wacore_binary::builder::NodeBuilder;
        let sent = crate::test_utils::decode_sent_iq(transport, sent_index).await;
        let id = sent
            .get()
            .attrs()
            .optional_string("id")
            .unwrap()
            .into_owned();
        let payload = json!({ "data": data }).to_string();
        crate::test_utils::answer_iq(
            client,
            &id,
            &NodeBuilder::new("iq")
                .attr("id", id.as_str())
                .attr("type", "result")
                .children([NodeBuilder::new("result")
                    .bytes(payload.into_bytes())
                    .build()])
                .build(),
        )
        .await;
    }

    async fn fetch_subgroups(
        client: &std::sync::Arc<Client>,
        transport: &std::sync::Arc<crate::transport::mock::CapturingMockTransport>,
        sent_index: usize,
        data: Value,
    ) -> Result<Vec<CommunitySubgroup>, CommunityError> {
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.community().get_subgroups(&community_jid()).await })
        };
        answer_mex(client, transport, sent_index, data).await;
        task.await.unwrap()
    }

    async fn fetch_counts(
        client: &std::sync::Arc<Client>,
        transport: &std::sync::Arc<crate::transport::mock::CapturingMockTransport>,
        sent_index: usize,
        data: Value,
    ) -> Result<Vec<(Jid, u32)>, CommunityError> {
        let task = {
            let client = client.clone();
            tokio::spawn(async move {
                client
                    .community()
                    .get_subgroup_participant_counts(&community_jid())
                    .await
            })
        };
        answer_mex(client, transport, sent_index, data).await;
        task.await.unwrap()
    }

    fn subgroup_node_json(id: &str) -> Value {
        json!({
            "id": id,
            "subject": { "value": "Fictitious subgroup", "creation_time": 1_700_000_000 },
            "total_participants_count": 7
        })
    }

    fn subgroups_data(default_sub: Value, edges: Value) -> Value {
        json!({
            "xwa2_group_query_by_id": {
                "default_sub_group": default_sub,
                "sub_groups": { "edges": edges }
            }
        })
    }

    fn counts_data(edges: Value) -> Value {
        json!({
            "xwa2_group_query_by_id": { "sub_groups": { "edges": edges } }
        })
    }

    fn edge(node: Value) -> Value {
        json!({ "node": node })
    }

    fn count_node(id: &str, count: Value) -> Value {
        json!({ "id": id, "total_participants_count": count })
    }

    #[tokio::test]
    async fn subgroups_validate_mex_response_shape() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let default_sub = subgroup_node_json("120363000000000002@g.us");
        let regular = subgroup_node_json("120363000000000003@g.us");
        let rejected = [
            json!({}),
            json!({ "xwa2_group_query_by_id": null }),
            json!({ "xwa2_group_query_by_id": {} }),
            json!({
                "xwa2_group_query_by_id": { "default_sub_group": default_sub.clone() }
            }),
            subgroups_data(json!(null), json!([])),
            subgroups_data(default_sub.clone(), json!(null)),
            subgroups_data(default_sub.clone(), json!({})),
            subgroups_data(json!({ "id": "not-a-jid" }), json!([])),
            subgroups_data(default_sub.clone(), json!([null])),
            subgroups_data(default_sub.clone(), json!([edge(json!(null))])),
            subgroups_data(
                default_sub.clone(),
                json!([edge(regular.clone()), edge(json!(null))]),
            ),
            subgroups_data(
                default_sub.clone(),
                json!([edge(json!({ "id": "not-a-jid" }))]),
            ),
        ];
        let sent = rejected.len();
        for (index, data) in rejected.into_iter().enumerate() {
            let result = fetch_subgroups(&client, &transport, index, data).await;
            assert!(
                matches!(&result, Err(CommunityError::InvalidRequest(_))),
                "expected InvalidRequest, got {result:?}"
            );
        }

        let only_default = fetch_subgroups(
            &client,
            &transport,
            sent,
            subgroups_data(default_sub.clone(), json!([])),
        )
        .await
        .unwrap();
        assert_eq!(only_default.len(), 1);
        assert!(only_default[0].is_default_sub_group());
        assert_eq!(
            only_default[0].id,
            "120363000000000002@g.us".parse::<Jid>().unwrap()
        );
        assert_eq!(only_default[0].subject, "Fictitious subgroup");
        assert_eq!(only_default[0].participant_count, Some(7));

        let parsed = fetch_subgroups(
            &client,
            &transport,
            sent + 1,
            subgroups_data(default_sub, json!([edge(regular)])),
        )
        .await
        .unwrap();
        assert_eq!(parsed.len(), 2);
        assert!(parsed[0].is_default_sub_group());
        assert!(!parsed[1].is_default_sub_group());
        assert_eq!(
            parsed[1].id,
            "120363000000000003@g.us".parse::<Jid>().unwrap()
        );
    }

    #[tokio::test]
    async fn participant_counts_validate_mex_response_shape() {
        let (client, transport) = crate::test_utils::create_iq_test_client().await;
        let id = "120363000000000003@g.us";
        let valid = count_node(id, json!(7));
        let rejected = [
            json!({}),
            json!({ "xwa2_group_query_by_id": null }),
            json!({ "xwa2_group_query_by_id": {} }),
            json!({ "xwa2_group_query_by_id": { "sub_groups": null } }),
            json!({ "xwa2_group_query_by_id": { "sub_groups": {} } }),
            counts_data(json!(null)),
            counts_data(json!({})),
            counts_data(json!([null])),
            counts_data(json!([edge(json!(null))])),
            counts_data(json!([edge(valid.clone()), edge(json!(null))])),
            counts_data(json!([edge(json!({
                "id": "not-a-jid",
                "total_participants_count": 1
            }))])),
            counts_data(json!([edge(json!({ "total_participants_count": 1 }))])),
            counts_data(json!([edge(count_node(id, json!(4_294_967_296_i64)))])),
            counts_data(json!([edge(count_node(id, json!(-1)))])),
            counts_data(json!([edge(count_node(id, json!("not-a-count")))])),
            counts_data(json!([edge(count_node(
                id,
                json!("99999999999999999999999")
            ))])),
        ];
        let sent = rejected.len();
        for (index, data) in rejected.into_iter().enumerate() {
            let result = fetch_counts(&client, &transport, index, data).await;
            assert!(
                matches!(&result, Err(CommunityError::InvalidRequest(_))),
                "expected InvalidRequest, got {result:?}"
            );
        }

        let empty = fetch_counts(&client, &transport, sent, counts_data(json!([])))
            .await
            .unwrap();
        assert_eq!(empty, Vec::<(Jid, u32)>::new());

        let edges = json!([
            edge(count_node("120363000000000003@g.us", json!(42))),
            edge(count_node("120363000000000004@g.us", json!("9"))),
            edge(json!({
                "id": "120363000000000005@g.us",
                "participants_count": 9
            })),
            edge(json!({ "id": "120363000000000006@g.us" })),
            edge(count_node("120363000000000007@g.us", json!(null))),
        ]);
        let counts = fetch_counts(&client, &transport, sent + 1, counts_data(edges))
            .await
            .unwrap();
        assert_eq!(
            counts,
            vec![
                ("120363000000000003@g.us".parse::<Jid>().unwrap(), 42),
                ("120363000000000004@g.us".parse::<Jid>().unwrap(), 9),
                ("120363000000000005@g.us".parse::<Jid>().unwrap(), 9),
                ("120363000000000006@g.us".parse::<Jid>().unwrap(), 0),
                ("120363000000000007@g.us".parse::<Jid>().unwrap(), 0),
            ]
        );
    }
}
