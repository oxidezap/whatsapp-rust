//! Privacy settings IQ specification.
//!
//! Fetches and sets the user's privacy settings.
//!
//! ## Wire Format
//! ```xml
//! <!-- GET request -->
//! <iq xmlns="privacy" type="get" to="s.whatsapp.net" id="...">
//!   <privacy/>
//! </iq>
//!
//! <!-- GET response -->
//! <iq from="s.whatsapp.net" id="..." type="result">
//!   <privacy>
//!     <category name="last" value="all"/>
//!     <category name="online" value="all"/>
//!     <category name="profile" value="contacts"/>
//!     <category name="status" value="contacts"/>
//!     <category name="groupadd" value="contacts"/>
//!     <category name="readreceipts" value="all"/>
//!     <category name="calladd" value="all"/>
//!     <category name="messages" value="all"/>
//!     <category name="defense" value="off"/>
//!     ...
//!   </privacy>
//! </iq>
//!
//! <!-- SET request (simple) -->
//! <iq xmlns="privacy" type="set" to="s.whatsapp.net" id="...">
//!   <privacy>
//!     <category name="{category}" value="{value}"/>
//!   </privacy>
//! </iq>
//!
//! <!-- SET request (with disallowed list, LID addressing) -->
//! <iq xmlns="privacy" type="set" to="s.whatsapp.net" id="...">
//!   <privacy addressing_mode="lid">
//!     <category name="{category}" value="contact_blacklist" dhash="{hash}">
//!       <user action="add" jid="{lid}" pn_jid="{pn}"/>
//!       <user action="remove" jid="{lid}" pn_jid="{pn}"/>
//!     </category>
//!   </privacy>
//! </iq>
//! ```
//!
//! Verified against WhatsApp Web JS:
//! - `WAWebQueryPrivacySettingsJob` (GET parsing)
//! - `WAWebSetPrivacyJob` (SET building)
//! - `WAWebPrivacySettings` (value enums)
//! - `WAWebSchemaPrivacyDisallowedList` (disallowed list types)

use crate::WireEnum;
use crate::iq::spec::IqSpec;
use crate::protocol::ProtocolNode;
use crate::request::InfoQuery;
use crate::types::message::AddressingMode;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Jid, Server};
use wacore_binary::{Node, NodeContent, NodeRef};

/// IQ namespace for privacy settings.
pub const PRIVACY_NAMESPACE: &str = "privacy";

#[derive(Debug, Clone, PartialEq, Eq, WireEnum)]
pub enum PrivacyCategory {
    /// Last seen visibility (`all | contacts | contact_blacklist | none`)
    #[wire = "last"]
    Last,
    /// Online status visibility (`all | match_last_seen`)
    #[wire = "online"]
    Online,
    /// Profile photo visibility (`all | contacts | contact_blacklist | none`)
    #[wire = "profile"]
    Profile,
    /// About/status text visibility (`all | contacts | contact_blacklist | none`)
    #[wire = "status"]
    Status,
    /// Group add permissions (`all | contacts | contact_blacklist | none`)
    #[wire = "groupadd"]
    GroupAdd,
    /// Read receipts (`all | none`)
    #[wire = "readreceipts"]
    ReadReceipts,
    /// Call add permissions (`all | known | contacts`)
    #[wire = "calladd"]
    CallAdd,
    /// Message permissions / anti-brigading (`all | contacts`)
    #[wire = "messages"]
    Messages,
    /// Defense mode (`off | on_standard`)
    #[wire = "defense"]
    DefenseMode,
    #[wire_fallback]
    Other(String),
}

impl PrivacyCategory {
    /// Check whether a value is valid for this category per `WAWebPrivacySettings`.
    pub fn is_valid_value(&self, value: &PrivacyValue) -> bool {
        match self {
            Self::Last | Self::Profile | Self::Status | Self::GroupAdd => matches!(
                value,
                PrivacyValue::All
                    | PrivacyValue::Contacts
                    | PrivacyValue::ContactBlacklist
                    | PrivacyValue::None
            ),
            Self::ReadReceipts => matches!(value, PrivacyValue::All | PrivacyValue::None),
            Self::Online => matches!(value, PrivacyValue::All | PrivacyValue::MatchLastSeen),
            Self::CallAdd => matches!(
                value,
                PrivacyValue::All | PrivacyValue::Known | PrivacyValue::Contacts
            ),
            Self::Messages => matches!(value, PrivacyValue::All | PrivacyValue::Contacts),
            Self::DefenseMode => matches!(value, PrivacyValue::Off | PrivacyValue::OnStandard),
            // Unknown categories: allow anything
            Self::Other(_) => true,
        }
    }

    /// Whether this category supports disallowed lists (`contact_blacklist` with user list).
    pub fn supports_disallowed_list(&self) -> bool {
        matches!(
            self,
            Self::Last | Self::Profile | Self::Status | Self::GroupAdd
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, WireEnum)]
pub enum PrivacyValue {
    #[wire = "all"]
    All,
    #[wire = "contacts"]
    Contacts,
    #[wire = "none"]
    None,
    #[wire = "contact_blacklist"]
    ContactBlacklist,
    #[wire = "match_last_seen"]
    MatchLastSeen,
    /// `calladd` only
    #[wire = "known"]
    Known,
    /// `defense` only
    #[wire = "off"]
    Off,
    /// `defense` only
    #[wire = "on_standard"]
    OnStandard,
    #[wire_fallback]
    Other(String),
}

#[derive(Debug, Clone, crate::ProtocolNode)]
#[protocol(tag = "category", error = "PrivacySettingsParseError")]
pub struct PrivacySetting {
    #[attr(name = "name", string_enum)]
    pub category: PrivacyCategory,
    #[attr(name = "value", string_enum)]
    pub value: PrivacyValue,
}

#[derive(Debug, Clone, crate::ProtocolNode)]
#[protocol(tag = "privacy", error = "PrivacySettingsParseError")]
pub struct PrivacySettingsResponse {
    #[child(name = "category")]
    pub settings: Vec<PrivacySetting>,
}

impl PrivacySettingsResponse {
    /// Get a privacy setting by category.
    pub fn get(&self, category: &PrivacyCategory) -> Option<&PrivacySetting> {
        self.settings.iter().find(|s| &s.category == category)
    }

    /// Get the value for a category.
    pub fn get_value(&self, category: &PrivacyCategory) -> Option<&PrivacyValue> {
        self.get(category).map(|s| &s.value)
    }
}

/// Fetches privacy settings from the server.
#[derive(Debug, Clone, Default)]
pub struct PrivacySettingsSpec;

impl PrivacySettingsSpec {
    /// Create a new privacy settings spec.
    pub fn new() -> Self {
        Self
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PrivacySettingsParseError {
    #[error("{0}")]
    Node(#[from] crate::iq::node::IqParseError),
    #[error("missing name in category")]
    MissingCategoryName,
    #[error("missing value in category")]
    MissingCategoryValue,
    // A formatted message, not the typed error. `ProtocolNodeError` carries a
    // `BinaryError` with an `io::Error`, which is not `UnwindSafe`. Storing it
    // typed would remove `UnwindSafe` from this enum.
    #[error("{0}")]
    Protocol(String),
}

impl crate::protocol::ProtocolNodeErrorFactory for PrivacySettingsParseError {
    fn from_node_error(_tag: &'static str, error: crate::protocol::ProtocolNodeError) -> Self {
        match error {
            crate::protocol::ProtocolNodeError::MissingAttribute { name: "name" } => {
                Self::MissingCategoryName
            }
            crate::protocol::ProtocolNodeError::MissingAttribute { name: "value" } => {
                Self::MissingCategoryValue
            }
            other => Self::Protocol(other.to_string()),
        }
    }
}

impl IqSpec for PrivacySettingsSpec {
    type Response = PrivacySettingsResponse;
    type Error = PrivacySettingsParseError;

    fn build_iq(&self) -> InfoQuery<'static> {
        InfoQuery::get(
            PRIVACY_NAMESPACE,
            Jid::new("", Server::Pn),
            Some(NodeContent::Nodes(vec![
                PrivacySettingsResponse::default().into_node(),
            ])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        use crate::iq::node::required_child;

        let privacy_node = required_child(response, "privacy")?;
        PrivacySettingsResponse::try_from_node_ref(privacy_node)
    }
}

pub use crate::types::wire_enums::DisallowedListAction;

#[derive(Debug, Clone, crate::ProtocolNode)]
#[protocol(tag = "user")]
pub struct DisallowedListUserEntry {
    #[attr(name = "action", string_enum)]
    pub action: DisallowedListAction,
    #[attr(name = "jid", jid)]
    pub jid: Jid,
    #[attr(name = "pn_jid", jid, optional)]
    pub pn_jid: Option<Jid>,
}

/// Update for the `contact_blacklist` disallowed list (user exclusions).
#[derive(Debug, Clone)]
pub struct DisallowedListUpdate {
    /// Hash of the current disallowed list for conflict detection (409 handling).
    /// Server returns updated dhash in the response.
    pub dhash: String,
    /// User additions/removals.
    pub users: Vec<DisallowedListUserEntry>,
}

/// Response from setting a privacy category.
/// Mirrors `WAWebSetPrivacyJob` setPrivacyParser which extracts `{name, value, dhash}`.
#[derive(Debug, Clone, Default)]
pub struct SetPrivacySettingResponse {
    pub dhash: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SetPrivacySettingSpec {
    pub category: PrivacyCategory,
    pub value: PrivacyValue,
    pub disallowed_list: Option<DisallowedListUpdate>,
}

impl SetPrivacySettingSpec {
    pub fn new(category: PrivacyCategory, value: PrivacyValue) -> Self {
        debug_assert!(
            category.is_valid_value(&value),
            "{:?} does not accept {:?}",
            category,
            value
        );
        Self {
            category,
            value,
            disallowed_list: None,
        }
    }

    /// Automatically sets the value to `ContactBlacklist`.
    pub fn with_disallowed_list(category: PrivacyCategory, update: DisallowedListUpdate) -> Self {
        debug_assert!(
            category.supports_disallowed_list(),
            "{:?} does not support disallowed lists",
            category
        );
        Self {
            category,
            value: PrivacyValue::ContactBlacklist,
            disallowed_list: Some(update),
        }
    }
}

impl IqSpec for SetPrivacySettingSpec {
    type Response = SetPrivacySettingResponse;
    type Error = std::convert::Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        let mut category_node = NodeBuilder::new("category")
            .attr("name", self.category.as_str())
            .attr("value", self.value.as_str());

        let mut privacy_node = NodeBuilder::new("privacy");

        if let Some(ref update) = self.disallowed_list {
            category_node = category_node.attr("dhash", &*update.dhash);

            let user_nodes: Vec<Node> = update
                .users
                .iter()
                .map(|entry| entry.clone().into_node())
                .collect();

            category_node = category_node.children(user_nodes);
            privacy_node = privacy_node.attr("addressing_mode", AddressingMode::Lid.as_str());
        }

        InfoQuery::set(
            PRIVACY_NAMESPACE,
            Jid::new("", Server::Pn),
            Some(NodeContent::Nodes(vec![
                privacy_node.children([category_node.build()]).build(),
            ])),
        )
    }

    /// Parse the SET response. WA Web's `setPrivacyParser` extracts `{name, value, dhash}`
    /// per category; we only need the dhash for disallowed-list conflict resolution.
    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        use crate::iq::node::optional_attr;

        let dhash = response.get_optional_child("privacy").and_then(|privacy| {
            privacy
                .get_children_by_tag("category")
                .next()
                .and_then(|cat| optional_attr(cat, "dhash").map(|c| c.into_owned()))
        });

        Ok(SetPrivacySettingResponse { dhash })
    }
}

/// Set the default disappearing messages duration.
///
/// ```xml
/// <iq xmlns="disappearing_mode" type="set" to="s.whatsapp.net">
///   <disappearing_mode duration="{seconds}"/>
/// </iq>
/// ```
#[derive(Debug, Clone)]
pub struct SetDefaultDisappearingModeSpec {
    pub duration: u32,
}

impl SetDefaultDisappearingModeSpec {
    pub fn new(duration: u32) -> Self {
        Self { duration }
    }
}

impl IqSpec for SetDefaultDisappearingModeSpec {
    type Response = ();
    type Error = std::convert::Infallible;

    fn build_iq(&self) -> InfoQuery<'static> {
        InfoQuery::set(
            "disappearing_mode",
            Jid::new("", Server::Pn),
            Some(NodeContent::Nodes(vec![
                NodeBuilder::new("disappearing_mode")
                    .attr("duration", self.duration)
                    .build(),
            ])),
        )
    }

    fn parse_response(&self, _response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::*;

    #[test]
    fn test_privacy_settings_spec_build_iq() {
        let spec = PrivacySettingsSpec::new();
        let iq = spec.build_iq();

        assert_eq!(iq.namespace, PRIVACY_NAMESPACE);
        assert_eq!(iq.query_type, crate::request::InfoQueryType::Get);

        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes.len(), 1);
            assert_eq!(nodes[0].tag, "privacy");
        } else {
            panic!("Expected NodeContent::Nodes");
        }
    }

    #[test]
    fn test_privacy_settings_spec_parse_response() {
        let spec = PrivacySettingsSpec::new();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("privacy")
                .children([
                    NodeBuilder::new("category")
                        .attr("name", "last")
                        .attr("value", "all")
                        .build(),
                    NodeBuilder::new("category")
                        .attr("name", "profile")
                        .attr("value", "contacts")
                        .build(),
                    NodeBuilder::new("category")
                        .attr("name", "status")
                        .attr("value", "none")
                        .build(),
                ])
                .build()])
            .build();

        let result = spec.parse_response(&response.as_node_ref()).unwrap();
        assert_eq!(result.settings.len(), 3);

        assert_eq!(result.settings[0].category, PrivacyCategory::Last);
        assert_eq!(result.settings[0].value, PrivacyValue::All);

        assert_eq!(result.settings[1].category, PrivacyCategory::Profile);
        assert_eq!(result.settings[1].value, PrivacyValue::Contacts);

        assert_eq!(result.settings[2].category, PrivacyCategory::Status);
        assert_eq!(result.settings[2].value, PrivacyValue::None);
    }

    #[test]
    fn test_parse_all_categories_from_server() {
        let spec = PrivacySettingsSpec::new();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("privacy")
                .children([
                    NodeBuilder::new("category")
                        .attr("name", "last")
                        .attr("value", "all")
                        .build(),
                    NodeBuilder::new("category")
                        .attr("name", "online")
                        .attr("value", "match_last_seen")
                        .build(),
                    NodeBuilder::new("category")
                        .attr("name", "profile")
                        .attr("value", "contact_blacklist")
                        .build(),
                    NodeBuilder::new("category")
                        .attr("name", "status")
                        .attr("value", "contacts")
                        .build(),
                    NodeBuilder::new("category")
                        .attr("name", "groupadd")
                        .attr("value", "contacts")
                        .build(),
                    NodeBuilder::new("category")
                        .attr("name", "readreceipts")
                        .attr("value", "none")
                        .build(),
                    NodeBuilder::new("category")
                        .attr("name", "calladd")
                        .attr("value", "known")
                        .build(),
                    NodeBuilder::new("category")
                        .attr("name", "messages")
                        .attr("value", "contacts")
                        .build(),
                    NodeBuilder::new("category")
                        .attr("name", "defense")
                        .attr("value", "off")
                        .build(),
                ])
                .build()])
            .build();

        let result = spec.parse_response(&response.as_node_ref()).unwrap();
        assert_eq!(result.settings.len(), 9);

        assert_eq!(result.settings[0].category, PrivacyCategory::Last);
        assert_eq!(result.settings[0].value, PrivacyValue::All);

        assert_eq!(result.settings[1].category, PrivacyCategory::Online);
        assert_eq!(result.settings[1].value, PrivacyValue::MatchLastSeen);

        assert_eq!(result.settings[2].category, PrivacyCategory::Profile);
        assert_eq!(result.settings[2].value, PrivacyValue::ContactBlacklist);

        assert_eq!(result.settings[3].category, PrivacyCategory::Status);
        assert_eq!(result.settings[3].value, PrivacyValue::Contacts);

        assert_eq!(result.settings[4].category, PrivacyCategory::GroupAdd);
        assert_eq!(result.settings[4].value, PrivacyValue::Contacts);

        assert_eq!(result.settings[5].category, PrivacyCategory::ReadReceipts);
        assert_eq!(result.settings[5].value, PrivacyValue::None);

        assert_eq!(result.settings[6].category, PrivacyCategory::CallAdd);
        assert_eq!(result.settings[6].value, PrivacyValue::Known);

        assert_eq!(result.settings[7].category, PrivacyCategory::Messages);
        assert_eq!(result.settings[7].value, PrivacyValue::Contacts);

        assert_eq!(result.settings[8].category, PrivacyCategory::DefenseMode);
        assert_eq!(result.settings[8].value, PrivacyValue::Off);
    }

    // --- Malformed response tests ---
    //
    // Every field below is server-controlled, so each rejection branch needs a
    // test: accepting a half-filled `<category>` would surface a privacy setting
    // the server never actually reported.

    #[test]
    fn test_privacy_settings_parse_response_rejects_missing_privacy_child() {
        let spec = PrivacySettingsSpec::new();
        let response = NodeBuilder::new("iq").attr("type", "result").build();

        let err = spec
            .parse_response(&response.as_node_ref())
            .expect_err("a response without <privacy> must be a hard error");
        assert!(err.to_string().contains("<privacy> child not found"));
        assert!(matches!(
            err,
            PrivacySettingsParseError::Node(crate::iq::node::IqParseError::MissingChild { .. })
        ));
    }

    #[test]
    fn test_privacy_settings_parse_response_rejects_category_without_name() {
        let spec = PrivacySettingsSpec::new();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("privacy")
                .children([NodeBuilder::new("category").attr("value", "all").build()])
                .build()])
            .build();

        let err = spec
            .parse_response(&response.as_node_ref())
            .expect_err("a nameless category cannot be mapped to a setting");
        assert!(err.to_string().contains("missing name in category"));
        assert!(matches!(
            err,
            PrivacySettingsParseError::MissingCategoryName
        ));
    }

    #[test]
    fn test_privacy_settings_parse_response_rejects_category_without_value() {
        let spec = PrivacySettingsSpec::new();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("privacy")
                .children([NodeBuilder::new("category").attr("name", "last").build()])
                .build()])
            .build();

        let err = spec
            .parse_response(&response.as_node_ref())
            .expect_err("a valueless category cannot be mapped to a setting");
        assert!(err.to_string().contains("missing value in category"));
        assert!(matches!(
            err,
            PrivacySettingsParseError::MissingCategoryValue
        ));
    }

    #[test]
    fn test_privacy_settings_parse_response_fails_on_first_bad_category() {
        // A good category ahead of a bad one must not mask the failure.
        let spec = PrivacySettingsSpec::new();
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("privacy")
                .children([
                    NodeBuilder::new("category")
                        .attr("name", "last")
                        .attr("value", "all")
                        .build(),
                    NodeBuilder::new("category").attr("name", "status").build(),
                ])
                .build()])
            .build();

        let err = spec
            .parse_response(&response.as_node_ref())
            .expect_err("one malformed category fails the whole response");
        assert!(err.to_string().contains("missing value in category"));
    }

    #[test]
    fn test_privacy_settings_parse_response_tolerates_empty_and_unknown() {
        let spec = PrivacySettingsSpec::new();

        // An empty <privacy> is a valid (if unusual) answer, not an error.
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("privacy").build()])
            .build();
        let result = spec.parse_response(&response.as_node_ref()).unwrap();
        assert!(result.settings.is_empty());

        // Unknown names/values fall through to the WireEnum fallbacks so a new
        // server-side category does not break the whole fetch.
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("privacy")
                .children([
                    NodeBuilder::new("unexpected").build(),
                    NodeBuilder::new("category")
                        .attr("name", "brand_new")
                        .attr("value", "brand_new_value")
                        .build(),
                ])
                .build()])
            .build();
        let result = spec.parse_response(&response.as_node_ref()).unwrap();
        assert_eq!(result.settings.len(), 1);
        assert_eq!(
            result.settings[0].category,
            PrivacyCategory::Other("brand_new".to_string())
        );
        assert_eq!(
            result.settings[0].value,
            PrivacyValue::Other("brand_new_value".to_string())
        );
    }

    #[test]
    fn test_set_privacy_parse_response_tolerates_missing_nodes() {
        // The SET response only mines an optional dhash, so a bare <iq> or an
        // empty <privacy> must yield None rather than an error.
        let spec = SetPrivacySettingSpec::new(PrivacyCategory::Last, PrivacyValue::All);

        for response in [
            NodeBuilder::new("iq").attr("type", "result").build(),
            NodeBuilder::new("iq")
                .attr("type", "result")
                .children([NodeBuilder::new("privacy").build()])
                .build(),
            NodeBuilder::new("iq")
                .attr("type", "result")
                .children([NodeBuilder::new("privacy")
                    .children([NodeBuilder::new("category").build()])
                    .build()])
                .build(),
        ] {
            let result = spec.parse_response(&response.as_node_ref()).unwrap();
            assert!(result.dhash.is_none());
        }
    }

    #[test]
    fn test_privacy_settings_response_get() {
        let response = PrivacySettingsResponse {
            settings: vec![
                PrivacySetting {
                    category: PrivacyCategory::Last,
                    value: PrivacyValue::All,
                },
                PrivacySetting {
                    category: PrivacyCategory::Profile,
                    value: PrivacyValue::Contacts,
                },
            ],
        };

        assert_eq!(
            response.get_value(&PrivacyCategory::Last),
            Some(&PrivacyValue::All)
        );
        assert_eq!(
            response.get_value(&PrivacyCategory::Profile),
            Some(&PrivacyValue::Contacts)
        );
        assert_eq!(response.get_value(&PrivacyCategory::Online), None);
    }

    // --- WireEnum conversion tests ---

    #[test]
    fn test_privacy_category_from_str() {
        assert_eq!(PrivacyCategory::from("last"), PrivacyCategory::Last);
        assert_eq!(PrivacyCategory::from("online"), PrivacyCategory::Online);
        assert_eq!(PrivacyCategory::from("profile"), PrivacyCategory::Profile);
        assert_eq!(PrivacyCategory::from("status"), PrivacyCategory::Status);
        assert_eq!(PrivacyCategory::from("groupadd"), PrivacyCategory::GroupAdd);
        assert_eq!(
            PrivacyCategory::from("readreceipts"),
            PrivacyCategory::ReadReceipts
        );
        assert_eq!(PrivacyCategory::from("calladd"), PrivacyCategory::CallAdd);
        assert_eq!(PrivacyCategory::from("messages"), PrivacyCategory::Messages);
        assert_eq!(
            PrivacyCategory::from("defense"),
            PrivacyCategory::DefenseMode
        );
        assert_eq!(
            PrivacyCategory::from("unknown"),
            PrivacyCategory::Other("unknown".to_string())
        );
    }

    #[test]
    fn test_privacy_value_from_str() {
        assert_eq!(PrivacyValue::from("all"), PrivacyValue::All);
        assert_eq!(PrivacyValue::from("contacts"), PrivacyValue::Contacts);
        assert_eq!(PrivacyValue::from("none"), PrivacyValue::None);
        assert_eq!(
            PrivacyValue::from("contact_blacklist"),
            PrivacyValue::ContactBlacklist
        );
        assert_eq!(
            PrivacyValue::from("match_last_seen"),
            PrivacyValue::MatchLastSeen
        );
        assert_eq!(PrivacyValue::from("known"), PrivacyValue::Known);
        assert_eq!(PrivacyValue::from("off"), PrivacyValue::Off);
        assert_eq!(PrivacyValue::from("on_standard"), PrivacyValue::OnStandard);
        assert_eq!(
            PrivacyValue::from("unknown"),
            PrivacyValue::Other("unknown".to_string())
        );
    }

    // --- SET spec tests ---

    fn attr_str<'a>(node: &'a Node, key: &str) -> Option<Cow<'a, str>> {
        let node_ref = node.as_node_ref();
        crate::iq::node::optional_attr(&node_ref, key).map(|c| Cow::Owned(c.into_owned()))
    }

    #[test]
    fn test_set_privacy_simple_build_iq() {
        let spec = SetPrivacySettingSpec::new(PrivacyCategory::Last, PrivacyValue::Contacts);
        let iq = spec.build_iq();

        assert_eq!(iq.namespace, PRIVACY_NAMESPACE);
        assert_eq!(iq.query_type, crate::request::InfoQueryType::Set);

        let nodes = match &iq.content {
            Some(NodeContent::Nodes(n)) => n,
            _ => panic!("Expected NodeContent::Nodes"),
        };
        let privacy_node = &nodes[0];
        assert_eq!(privacy_node.tag, "privacy");
        assert!(attr_str(privacy_node, "addressing_mode").is_none());

        let categories: Vec<&Node> = privacy_node.get_children_by_tag("category").collect();
        assert_eq!(categories.len(), 1);
        assert_eq!(attr_str(categories[0], "name").as_deref(), Some("last"));
        assert_eq!(
            attr_str(categories[0], "value").as_deref(),
            Some("contacts")
        );
        assert!(attr_str(categories[0], "dhash").is_none());
    }

    #[test]
    fn test_set_privacy_with_disallowed_list_build_iq() {
        let spec = SetPrivacySettingSpec::with_disallowed_list(
            PrivacyCategory::Profile,
            DisallowedListUpdate {
                dhash: "abc123".to_string(),
                users: vec![
                    DisallowedListUserEntry {
                        action: DisallowedListAction::Add,
                        jid: Jid::new("100000000000001", Server::Lid),
                        pn_jid: Some(Jid::new("15550001111", Server::Pn)),
                    },
                    DisallowedListUserEntry {
                        action: DisallowedListAction::Remove,
                        jid: Jid::new("100000000000002", Server::Lid),
                        pn_jid: None,
                    },
                ],
            },
        );
        let iq = spec.build_iq();

        let nodes = match &iq.content {
            Some(NodeContent::Nodes(n)) => n,
            _ => panic!("Expected NodeContent::Nodes"),
        };
        let privacy_node = &nodes[0];
        assert_eq!(privacy_node.tag, "privacy");
        assert_eq!(
            attr_str(privacy_node, "addressing_mode").as_deref(),
            Some("lid")
        );

        let categories: Vec<&Node> = privacy_node.get_children_by_tag("category").collect();
        assert_eq!(categories.len(), 1);
        assert_eq!(attr_str(categories[0], "name").as_deref(), Some("profile"));
        assert_eq!(
            attr_str(categories[0], "value").as_deref(),
            Some("contact_blacklist")
        );
        assert_eq!(attr_str(categories[0], "dhash").as_deref(), Some("abc123"));

        let users: Vec<&Node> = categories[0].get_children_by_tag("user").collect();
        assert_eq!(users.len(), 2);
        assert_eq!(attr_str(users[0], "action").as_deref(), Some("add"));
        assert_eq!(attr_str(users[1], "action").as_deref(), Some("remove"));
    }

    #[test]
    fn test_set_privacy_parse_response_with_dhash() {
        let spec =
            SetPrivacySettingSpec::new(PrivacyCategory::Last, PrivacyValue::ContactBlacklist);
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("privacy")
                .children([NodeBuilder::new("category")
                    .attr("name", "last")
                    .attr("value", "contact_blacklist")
                    .attr("dhash", "updated_hash_456")
                    .build()])
                .build()])
            .build();

        let result = spec.parse_response(&response.as_node_ref()).unwrap();
        assert_eq!(result.dhash.as_deref(), Some("updated_hash_456"));
    }

    #[test]
    fn test_set_privacy_parse_response_without_dhash() {
        let spec = SetPrivacySettingSpec::new(PrivacyCategory::Online, PrivacyValue::MatchLastSeen);
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("privacy")
                .children([NodeBuilder::new("category")
                    .attr("name", "online")
                    .attr("value", "match_last_seen")
                    .build()])
                .build()])
            .build();

        let result = spec.parse_response(&response.as_node_ref()).unwrap();
        assert!(result.dhash.is_none());
    }

    // --- Validation tests ---

    #[test]
    fn test_category_value_validation() {
        // ReadReceipts: only all | none
        assert!(PrivacyCategory::ReadReceipts.is_valid_value(&PrivacyValue::All));
        assert!(PrivacyCategory::ReadReceipts.is_valid_value(&PrivacyValue::None));
        assert!(!PrivacyCategory::ReadReceipts.is_valid_value(&PrivacyValue::Contacts));
        assert!(!PrivacyCategory::ReadReceipts.is_valid_value(&PrivacyValue::MatchLastSeen));

        // Online: only all | match_last_seen
        assert!(PrivacyCategory::Online.is_valid_value(&PrivacyValue::All));
        assert!(PrivacyCategory::Online.is_valid_value(&PrivacyValue::MatchLastSeen));
        assert!(!PrivacyCategory::Online.is_valid_value(&PrivacyValue::None));
        assert!(!PrivacyCategory::Online.is_valid_value(&PrivacyValue::Contacts));

        // Last/Profile/Status/GroupAdd: all | contacts | contact_blacklist | none
        for cat in [
            PrivacyCategory::Last,
            PrivacyCategory::Profile,
            PrivacyCategory::Status,
            PrivacyCategory::GroupAdd,
        ] {
            assert!(cat.is_valid_value(&PrivacyValue::All));
            assert!(cat.is_valid_value(&PrivacyValue::Contacts));
            assert!(cat.is_valid_value(&PrivacyValue::ContactBlacklist));
            assert!(cat.is_valid_value(&PrivacyValue::None));
            assert!(!cat.is_valid_value(&PrivacyValue::MatchLastSeen));
            assert!(!cat.is_valid_value(&PrivacyValue::Known));
            assert!(!cat.is_valid_value(&PrivacyValue::Off));
        }

        // CallAdd: all | known | contacts
        assert!(PrivacyCategory::CallAdd.is_valid_value(&PrivacyValue::All));
        assert!(PrivacyCategory::CallAdd.is_valid_value(&PrivacyValue::Known));
        assert!(PrivacyCategory::CallAdd.is_valid_value(&PrivacyValue::Contacts));
        assert!(!PrivacyCategory::CallAdd.is_valid_value(&PrivacyValue::None));

        // Messages: all | contacts
        assert!(PrivacyCategory::Messages.is_valid_value(&PrivacyValue::All));
        assert!(PrivacyCategory::Messages.is_valid_value(&PrivacyValue::Contacts));
        assert!(!PrivacyCategory::Messages.is_valid_value(&PrivacyValue::None));

        // DefenseMode: off | on_standard
        assert!(PrivacyCategory::DefenseMode.is_valid_value(&PrivacyValue::Off));
        assert!(PrivacyCategory::DefenseMode.is_valid_value(&PrivacyValue::OnStandard));
        assert!(!PrivacyCategory::DefenseMode.is_valid_value(&PrivacyValue::All));

        // Other: allows anything
        assert!(
            PrivacyCategory::Other("future".to_string())
                .is_valid_value(&PrivacyValue::Other("future_val".to_string()))
        );
    }

    #[test]
    fn test_supports_disallowed_list() {
        assert!(PrivacyCategory::Last.supports_disallowed_list());
        assert!(PrivacyCategory::Profile.supports_disallowed_list());
        assert!(PrivacyCategory::Status.supports_disallowed_list());
        assert!(PrivacyCategory::GroupAdd.supports_disallowed_list());
        assert!(!PrivacyCategory::ReadReceipts.supports_disallowed_list());
        assert!(!PrivacyCategory::Online.supports_disallowed_list());
        assert!(!PrivacyCategory::CallAdd.supports_disallowed_list());
        assert!(!PrivacyCategory::Messages.supports_disallowed_list());
        assert!(!PrivacyCategory::DefenseMode.supports_disallowed_list());
    }
}
