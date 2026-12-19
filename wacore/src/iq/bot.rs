//! Bot directory IQ (`xmlns="bot"`) and Muse (Hatch) bot identity types.
//!
//! The directory IQ returns the catalogue of first-party AI bots the server
//! offers an account: display sections holding `(jid, persona_id)` pairs. It is
//! not related to the bot *framework* in the `whatsapp-rust` crate, which builds
//! a client that answers messages.
//!
//! In WhatsApp Web, directory `persona_id`s are hydrated through
//! `WAWebFetchBotProfilesGQLQuery` over the canonical HTTP `/graphql/` endpoint
//! (`WAWebRelayClient`, `environmentType: "whatsapp_web"`), not over the
//! `w:mex` IQ transport.
//!
//! By contrast, the Muse (Hatch) bot (`1807055946647697@bot`) is treated as a
//! static profile (`WAWebBotStaticProfiles`): WhatsApp Web skips directory and
//! WASS profile queries for it, seeding its initial name and thumbnail URL from
//! the `ai_hatch_integration_bot_profile` A/B prop (code 26190) and applying
//! live name and encrypted avatar updates from `AI_METADATA_OPERATION`
//! (`hatch_metadata_sync`, `identity.updated`) protocol messages.

use crate::WireEnum;
use crate::download::{Downloadable, MediaType};
use crate::iq::node::{IqParseError, optional_attr, required_child};
use crate::iq::spec::IqSpec;
use crate::protocol::ProtocolNode;
use crate::request::InfoQuery;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;
use std::collections::BTreeMap;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Jid, Node, NodeContent, NodeContentRef, NodeRef, Server};

/// IQ namespace for bot directory operations.
pub const BOT_IQ_NAMESPACE: &str = "bot";

/// User part of the static Muse (Hatch) AI bot JID (`1807055946647697@bot`,
/// `WAWebBotUtils.HATCH_BOT_FBID_WID`).
pub const MUSE_BOT_USER: &str = "1807055946647697";

/// Returns the canonical JID for the Muse (Hatch) AI bot (`1807055946647697@bot`).
pub fn muse_bot_jid() -> Jid {
    Jid::new(MUSE_BOT_USER, Server::Bot)
}

/// True when `jid` identifies the static Muse (Hatch) AI bot (`1807055946647697@bot`).
pub fn is_muse_bot_jid(jid: &Jid) -> bool {
    jid.server == Server::Bot && jid.user == MUSE_BOT_USER
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BotParseError {
    #[error("<{tag}> is missing the {attribute} attribute")]
    MissingAttribute {
        tag: &'static str,
        attribute: &'static str,
    },
    #[error("<bot v=\"2\"> is missing its <default> child")]
    MissingDefault,
    #[error("<bot v=\"3\"> is missing the bhash attribute")]
    MissingBhash,
    #[error("{0}")]
    Structure(#[from] IqParseError),
    #[error("{0}")]
    Binary(#[from] wacore_binary::error::BinaryError),
    #[error("{0}")]
    Node(#[from] crate::protocol::ProtocolNodeError),
}

/// Protocol version WhatsApp Web asks for. The official client pins `"2"` on
/// every bot-list request even though its parser also accepts a `v="3"`
/// response, so the request side has exactly one value and the response side
/// has to handle both.
pub const BOT_LIST_REQUEST_VERSION: &str = "2";

/// Shape version of a bot-list response, carried in `<bot v="...">`.
///
/// The two versions differ only in which fields are populated, so one parser
/// reads both; this records which shape actually arrived.
#[derive(Debug, Clone, PartialEq, Eq, WireEnum)]
pub enum BotListVersion {
    /// `<default>` is mandatory, bots may carry `<theme>` children, sections
    /// have no `display_type`.
    #[wire = "2"]
    V2,
    /// `<bot>` carries `bhash`, `<default>` is optional, sections carry
    /// `display_type`, bots carry `card_title` and no themes.
    #[wire = "3"]
    V3,
    #[wire_fallback]
    Other(String),
}

/// What a section groups. WhatsApp Web reads bots out of *every* section
/// regardless of type — the type only drives how the section is presented.
#[derive(Debug, Clone, PartialEq, Eq, WireEnum)]
pub enum BotSectionType {
    #[wire = "all"]
    All,
    #[wire = "category"]
    Category,
    #[wire = "featured"]
    Featured,
    #[wire_fallback]
    Other(String),
}

/// How a section should be laid out. Present only in `v="3"` responses.
#[derive(Debug, Clone, PartialEq, Eq, WireEnum)]
pub enum BotSectionDisplayType {
    #[wire = "hidden"]
    Hidden,
    #[wire = "hscroll"]
    Hscroll,
    #[wire = "hscroll_icebreakers"]
    HscrollIcebreakers,
    #[wire = "hscroll_large"]
    HscrollLarge,
    #[wire = "hscroll_small"]
    HscrollSmall,
    #[wire = "listview"]
    Listview,
    #[wire_fallback]
    Other(String),
}

/// Colour scheme a `<theme>` block applies to.
#[derive(Debug, Clone, PartialEq, Eq, WireEnum)]
pub enum BotThemeMode {
    #[wire = "dark"]
    Dark,
    #[wire = "light"]
    Light,
    #[wire_fallback]
    Other(String),
}

/// Per-mode colours for a bot's card.
///
/// Wire format:
/// `<theme mode="light"><background>…</background><primary_text>…</primary_text>
///  <secondary_text>…</secondary_text></theme>`
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BotTheme {
    pub mode: BotThemeMode,
    pub background: Option<String>,
    pub primary_text: Option<String>,
    pub secondary_text: Option<String>,
}

fn node_text(node: &NodeRef<'_>) -> Option<String> {
    match node.content.as_ref() {
        Some(NodeContentRef::String(s)) => Some(s.to_string()),
        Some(NodeContentRef::Bytes(b)) => std::str::from_utf8(b).ok().map(|s| s.to_string()),
        _ => None,
    }
}

fn text_child(node: &NodeRef<'_>, tag: &str) -> Option<String> {
    node.get_optional_child(tag).and_then(node_text)
}

fn text_node(tag: &'static str, value: String) -> Node {
    NodeBuilder::new(tag).string_content(value).build()
}

impl ProtocolNode for BotTheme {
    type Error = BotParseError;

    fn tag(&self) -> &'static str {
        "theme"
    }

    fn into_node(self) -> Node {
        let mut children = Vec::with_capacity(3);
        if let Some(background) = self.background {
            children.push(text_node("background", background));
        }
        if let Some(primary_text) = self.primary_text {
            children.push(text_node("primary_text", primary_text));
        }
        if let Some(secondary_text) = self.secondary_text {
            children.push(text_node("secondary_text", secondary_text));
        }
        NodeBuilder::new("theme")
            .attr("mode", self.mode.as_str())
            .children(children)
            .build()
    }

    fn try_from_node_ref(node: &NodeRef<'_>) -> Result<Self, Self::Error> {
        let mode = optional_attr(node, "mode").ok_or(BotParseError::MissingAttribute {
            tag: "theme",
            attribute: "mode",
        })?;
        Ok(Self {
            mode: BotThemeMode::from(mode.as_ref()),
            background: text_child(node, "background"),
            primary_text: text_child(node, "primary_text"),
            secondary_text: text_child(node, "secondary_text"),
        })
    }
}

/// One bot in the directory.
///
/// Wire format: `<bot jid="…" persona_id="…" card_title="…" count="…">…themes…</bot>`
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BotListEntry {
    pub jid: Jid,
    /// Identifier to hand to the bot-profile MEX operation.
    pub persona_id: String,
    /// `v="3"` only.
    pub card_title: Option<String>,
    pub count: Option<u64>,
    /// `v="2"` only; empty otherwise.
    pub themes: Vec<BotTheme>,
}

impl BotListEntry {
    pub fn new(jid: Jid, persona_id: String) -> Self {
        Self {
            jid,
            persona_id,
            card_title: None,
            count: None,
            themes: Vec::new(),
        }
    }
}

impl ProtocolNode for BotListEntry {
    type Error = BotParseError;

    fn tag(&self) -> &'static str {
        "bot"
    }

    fn into_node(self) -> Node {
        let mut builder = NodeBuilder::new("bot")
            .attr("jid", self.jid.to_string())
            .attr("persona_id", &self.persona_id);
        if let Some(card_title) = self.card_title {
            builder = builder.attr("card_title", card_title);
        }
        if let Some(count) = self.count {
            builder = builder.attr("count", count.to_string());
        }
        if !self.themes.is_empty() {
            builder = builder.children(self.themes.into_iter().map(ProtocolNode::into_node));
        }
        builder.build()
    }

    fn try_from_node_ref(node: &NodeRef<'_>) -> Result<Self, Self::Error> {
        let mut attrs = node.attrs();
        let jid = attrs.required_jid("jid")?;
        let persona_id = attrs
            .optional_string("persona_id")
            .ok_or(BotParseError::MissingAttribute {
                tag: "bot",
                attribute: "persona_id",
            })?
            .to_string();
        let card_title = attrs.optional_string("card_title").map(|v| v.to_string());
        let count = attrs.optional_u64("count");
        let themes = node
            .get_children_by_tag("theme")
            .map(BotTheme::try_from_node_ref)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            jid,
            persona_id,
            card_title,
            count,
            themes,
        })
    }
}

/// A display group of bots.
///
/// Wire format: `<section name="…" type="all" display_type="listview">…bots…</section>`
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BotListSection {
    pub name: Option<String>,
    pub section_type: BotSectionType,
    /// `v="3"` only.
    pub display_type: Option<BotSectionDisplayType>,
    pub bots: Vec<BotListEntry>,
}

impl ProtocolNode for BotListSection {
    type Error = BotParseError;

    fn tag(&self) -> &'static str {
        "section"
    }

    fn into_node(self) -> Node {
        let mut builder = NodeBuilder::new("section").attr("type", self.section_type.as_str());
        if let Some(name) = self.name {
            builder = builder.attr("name", name);
        }
        if let Some(display_type) = self.display_type {
            builder = builder.attr("display_type", display_type.as_str());
        }
        builder
            .children(self.bots.into_iter().map(ProtocolNode::into_node))
            .build()
    }

    fn try_from_node_ref(node: &NodeRef<'_>) -> Result<Self, Self::Error> {
        let section_type = optional_attr(node, "type").ok_or(BotParseError::MissingAttribute {
            tag: "section",
            attribute: "type",
        })?;
        Ok(Self {
            name: optional_attr(node, "name").map(|v| v.to_string()),
            section_type: BotSectionType::from(section_type.as_ref()),
            display_type: optional_attr(node, "display_type")
                .map(|v| BotSectionDisplayType::from(v.as_ref())),
            bots: node
                .get_children_by_tag("bot")
                .map(BotListEntry::try_from_node_ref)
                .collect::<Result<Vec<_>, _>>()?,
        })
    }
}

/// The bot the client offers by default.
///
/// A distinct type from [`BotListEntry`] because `<default>` carries exactly
/// these two attributes on the wire in both response versions — it has no
/// `card_title`, `count` or themes to lose.
///
/// Wire format: `<default jid="…" persona_id="…"/>`
#[derive(Debug, Clone, PartialEq, Eq, crate::ProtocolNode)]
#[protocol(tag = "default")]
#[non_exhaustive]
pub struct BotDefault {
    #[attr(name = "jid", jid)]
    pub jid: Jid,
    #[attr(name = "persona_id")]
    pub persona_id: String,
}

impl BotDefault {
    pub fn new(jid: Jid, persona_id: String) -> Self {
        Self { jid, persona_id }
    }
}

/// The whole bot directory as the server returned it.
///
/// Sections are kept as sent. WhatsApp Web reads bots out of every section and
/// only uses `type` for presentation, so filtering to `type="all"` here would
/// silently drop the bots that a `category` or `featured` section is the sole
/// carrier of.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BotList {
    pub version: BotListVersion,
    /// Cache handle for the directory; `v="3"` only.
    pub bhash: Option<String>,
    /// The bot the client should offer by default. Mandatory in `v="2"`,
    /// optional in `v="3"`, and not necessarily repeated inside a section.
    pub default_bot: Option<BotDefault>,
    pub sections: Vec<BotListSection>,
}

impl BotList {
    /// Every bot in the directory, in section order, with the default bot first
    /// when the sections do not already contain it. This is the flattening
    /// WhatsApp Web applies before it fetches bot profiles.
    ///
    /// A default bot that no section carries has only the two attributes
    /// `<default>` holds, so it arrives here with no card title, count or themes.
    pub fn flatten(&self) -> Vec<BotListEntry> {
        let mut out: Vec<BotListEntry> = self
            .sections
            .iter()
            .flat_map(|section| section.bots.iter())
            .cloned()
            .collect();
        if let Some(default_bot) = self.default_bot.as_ref()
            && !out.iter().any(|bot| bot.jid == default_bot.jid)
        {
            out.insert(
                0,
                BotListEntry::new(default_bot.jid.clone(), default_bot.persona_id.clone()),
            );
        }
        out
    }

    /// The default bot's JID, if the server named one.
    pub fn default_jid(&self) -> Option<&Jid> {
        self.default_bot.as_ref().map(|bot| &bot.jid)
    }
}

impl ProtocolNode for BotList {
    type Error = BotParseError;

    fn tag(&self) -> &'static str {
        "bot"
    }

    fn into_node(self) -> Node {
        let mut builder = NodeBuilder::new("bot").attr("v", self.version.as_str());
        if let Some(bhash) = self.bhash {
            builder = builder.attr("bhash", bhash);
        }
        let mut children = Vec::with_capacity(self.sections.len() + 1);
        if let Some(default_bot) = self.default_bot {
            children.push(default_bot.into_node());
        }
        children.extend(self.sections.into_iter().map(ProtocolNode::into_node));
        builder.children(children).build()
    }

    fn try_from_node_ref(node: &NodeRef<'_>) -> Result<Self, Self::Error> {
        let version = optional_attr(node, "v").ok_or(BotParseError::MissingAttribute {
            tag: "bot",
            attribute: "v",
        })?;
        let version = BotListVersion::from(version.as_ref());
        let default_bot = node
            .get_optional_child("default")
            .map(BotDefault::try_from_node_ref)
            .transpose()?;
        let bhash = optional_attr(node, "bhash").map(|v| v.to_string());
        // Each version has one attribute the other does not require, and the official
        // parser rejects its whole variant when that one is absent: <default> for v2,
        // bhash for v3. An unknown version is an unknown contract, so it is held to
        // neither rule.
        match version {
            BotListVersion::V2 if default_bot.is_none() => {
                return Err(BotParseError::MissingDefault);
            }
            BotListVersion::V3 if bhash.is_none() => {
                return Err(BotParseError::MissingBhash);
            }
            _ => {}
        }
        Ok(Self {
            version,
            bhash,
            default_bot,
            sections: node
                .get_children_by_tag("section")
                .map(BotListSection::try_from_node_ref)
                .collect::<Result<Vec<_>, _>>()?,
        })
    }
}

/// Fetches the bot directory.
///
/// Wire format: `<iq type="get" xmlns="bot" to="s.whatsapp.net"><bot v="2"/></iq>`
#[derive(Debug, Default, Clone, Copy)]
pub struct GetBotListSpec;

impl IqSpec for GetBotListSpec {
    type Response = BotList;
    type Error = BotParseError;

    fn build_iq(&self) -> InfoQuery<'static> {
        InfoQuery::get(
            BOT_IQ_NAMESPACE,
            Jid::new("", Server::Pn),
            Some(NodeContent::Nodes(vec![
                NodeBuilder::new("bot")
                    .attr("v", BOT_LIST_REQUEST_VERSION)
                    .build(),
            ])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        BotList::try_from_node_ref(required_child(response, "bot")?)
    }
}

/// Initial profile metadata for the Muse (Hatch) AI bot (`1807055946647697@bot`),
/// carried in the `ai_hatch_integration_bot_profile` A/B prop (code 26190).
///
/// Mirrors WhatsApp Web's `WAWebHatchGating` (`getHatchBotName` /
/// `getHatchBotProfileThumb`) and `WAWebInitializeBotContact`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct HatchBotProfile {
    /// Initial display name, when non-blank.
    pub name: Option<String>,
    /// Initial thumbnail URL (`profile_thumb`), when non-blank.
    pub profile_thumb: Option<String>,
}

impl HatchBotProfile {
    /// Parse the JSON string value of `ai_hatch_integration_bot_profile`.
    ///
    /// Returns `None` for empty strings, malformed JSON, non-object JSON, or
    /// objects that contain neither a non-blank `name` nor a non-blank
    /// `profile_thumb`. Non-string and whitespace-only field values are
    /// treated as absent independently so one malformed field does not
    /// discard the other, matching `WAWebHatchGating`.
    pub fn parse_ab_prop(raw: &str) -> Option<Self> {
        if raw.is_empty() {
            return None;
        }
        let Value::Object(map) = serde_json::from_str::<Value>(raw).ok()? else {
            return None;
        };
        let name = map
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned);
        let profile_thumb = map
            .get("profile_thumb")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned);
        if name.is_none() && profile_thumb.is_none() {
            return None;
        }
        Some(Self {
            name,
            profile_thumb,
        })
    }
}

/// Media kind carried inside a pushed Hatch (Muse) identity avatar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, WireEnum)]
#[non_exhaustive]
pub enum HatchSecureMediaType {
    #[wire = "image"]
    Image,
    #[wire = "video"]
    Video,
}

/// Encrypted WhatsApp media reference for a pushed Muse (Hatch) avatar
/// (`secure_image` or an entry in `secure_video_variants`).
///
/// Implements [`Downloadable`] so callers can decrypt and fetch the avatar
/// through the standard media download pipeline, matching
/// `WAWebHatchDownloadSecureAvatar`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HatchSecureMedia {
    pub media_type: HatchSecureMediaType,
    pub direct_path: String,
    pub media_key: Vec<u8>,
    pub file_enc_sha256: Vec<u8>,
    pub file_sha256: Vec<u8>,
    pub mime_type: Option<String>,
    pub sidecar_b64: Option<String>,
    pub file_length: Option<u64>,
    /// Optional `https://<subdomains>.whatsapp.net/...` URL validated by the
    /// same host rule as `WAWebAIHatchIdentityStore.validateWhatsAppNetUrl`.
    pub static_url: Option<String>,
}

impl Downloadable for HatchSecureMedia {
    fn direct_path(&self) -> Option<&str> {
        Some(self.direct_path.as_str())
    }

    fn media_key(&self) -> Option<&[u8]> {
        Some(self.media_key.as_slice())
    }

    fn file_enc_sha256(&self) -> Option<&[u8]> {
        Some(self.file_enc_sha256.as_slice())
    }

    fn file_sha256(&self) -> Option<&[u8]> {
        Some(self.file_sha256.as_slice())
    }

    fn file_length(&self) -> Option<u64> {
        self.file_length
    }

    fn app_info(&self) -> MediaType {
        match self.media_type {
            HatchSecureMediaType::Image => MediaType::Image,
            HatchSecureMediaType::Video => MediaType::Video,
        }
    }

    fn static_url(&self) -> Option<&str> {
        self.static_url.as_deref()
    }
}

/// Pushed identity update for the Muse (Hatch) bot decoded from an
/// `AI_METADATA_OPERATION` (`hatch_metadata_sync`) `identity.updated` event.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HatchIdentityUpdate {
    /// Non-blank display name, when supplied.
    pub name: Option<String>,
    /// Encrypted still avatar, when supplied and structurally valid.
    pub secure_image: Option<HatchSecureMedia>,
    /// Encrypted video avatar variants keyed by variant name.
    pub secure_video_variants: BTreeMap<String, HatchSecureMedia>,
    /// Event timestamp in milliseconds (`ts_ms`, or the outer protobuf fallback).
    pub timestamp_ms: Option<i64>,
    /// Optional sequence number for tie-breaking same-timestamp updates.
    pub seq: Option<i64>,
    /// Optional session identifier carried inside the inner payload.
    pub session_id: Option<String>,
}

/// Errors returned while decoding a `hatch_metadata_sync` JSON envelope.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum HatchMetadataError {
    #[error("hatch metadata payload is not valid JSON: {0}")]
    InvalidJson(#[from] serde_json::Error),
    #[error("hatch metadata payload root must be a JSON object")]
    NonObjectPayload,
    #[error("unsupported hatch metadata version: {0:?}")]
    UnsupportedVersion(Option<i64>),
    #[error("hatch metadata event envelope is missing an object payload")]
    InvalidPayload,
    #[error("hatch metadata event envelope is missing a non-empty event name")]
    MissingOpKey,
}

const HATCH_METADATA_VERSION: i64 = 1;
const HATCH_OP_IDENTITY_UPDATED: &str = "identity.updated";
const HATCH_METHOD_IGNORED_IDEAS_RECORD: &str = "ideas.execute.record";

/// Decode a `ProtocolMessage` `AI_METADATA_OPERATION` `hatch_metadata_sync.data`
/// payload into a [`HatchIdentityUpdate`] when it carries an `identity.updated`
/// event.
///
/// Mirrors WhatsApp Web's `WAWebHatchMetadataOperationDecoder`,
/// `WAWebHatchPayloadDecoder`, `WAWebHatchSecureMediaDecoder`, and
/// `WAWebAIHatchIdentityStore.validateWhatsAppNetUrl`.
///
/// Returns `Ok(None)` for valid non-identity envelopes (`req`, `res`,
/// `ideas.execute.record`, other event keys such as `agent.status`, or an
/// `identity.updated` payload carrying no non-blank name and no valid avatar).
/// Pass `hatch_metadata_sync.timestamp_ms` as `fallback_timestamp_ms` when the
/// outer protobuf carries one.
pub fn parse_hatch_identity_update(
    data: &[u8],
    fallback_timestamp_ms: Option<i64>,
) -> Result<Option<HatchIdentityUpdate>, HatchMetadataError> {
    let root: Value = serde_json::from_slice(data)?;
    let Some(root_obj) = root.as_object() else {
        return Err(HatchMetadataError::NonObjectPayload);
    };
    if root_obj
        .get("payload")
        .and_then(Value::as_object)
        .and_then(|payload| payload.get("method"))
        .and_then(Value::as_str)
        == Some(HATCH_METHOD_IGNORED_IDEAS_RECORD)
    {
        return Ok(None);
    }
    let version = root_obj.get("version").and_then(Value::as_i64);
    if version != Some(HATCH_METADATA_VERSION) {
        return Err(HatchMetadataError::UnsupportedVersion(version));
    }
    if matches!(
        root_obj.get("type").and_then(Value::as_str),
        Some("req" | "res")
    ) {
        return Ok(None);
    }
    let Some(envelope) = root_obj.get("payload").and_then(Value::as_object) else {
        return Err(HatchMetadataError::InvalidPayload);
    };
    let Some(op_key) = envelope
        .get("event")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Err(HatchMetadataError::MissingOpKey);
    };
    if op_key != HATCH_OP_IDENTITY_UPDATED {
        return Ok(None);
    }

    let Some(inner) = envelope.get("payload").and_then(Value::as_object) else {
        return Ok(None);
    };
    let name = inner
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    let avatar = inner.get("avatar").and_then(Value::as_object);
    let secure_image = avatar
        .and_then(|a| a.get("secure_image"))
        .and_then(parse_hatch_secure_media);
    let mut secure_video_variants = BTreeMap::new();
    if let Some(variants) = avatar
        .and_then(|a| a.get("secure_video_variants"))
        .and_then(Value::as_array)
    {
        for entry in variants {
            let Some(entry_obj) = entry.as_object() else {
                continue;
            };
            let Some(variant) = entry_obj
                .get("variant")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if let Some(media) = entry_obj.get("media").and_then(parse_hatch_secure_media) {
                secure_video_variants.insert(variant.to_owned(), media);
            }
        }
    }
    if name.is_none() && secure_image.is_none() && secure_video_variants.is_empty() {
        return Ok(None);
    }

    let timestamp_ms = envelope
        .get("ts_ms")
        .and_then(Value::as_i64)
        .or(fallback_timestamp_ms);
    let seq = envelope.get("seq").and_then(Value::as_i64);
    let session_id = inner
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    Ok(Some(HatchIdentityUpdate {
        name,
        secure_image,
        secure_video_variants,
        timestamp_ms,
        seq,
        session_id,
    }))
}

fn parse_hatch_secure_media(value: &Value) -> Option<HatchSecureMedia> {
    let obj = value.as_object()?;
    let media_type = obj
        .get("media_type")
        .and_then(Value::as_str)
        .and_then(|s| HatchSecureMediaType::try_from(s).ok())?;
    let direct_path = read_non_empty_str(obj, "direct_path")?.to_owned();
    let media_key = STANDARD
        .decode(read_non_empty_str(obj, "media_key_b64")?)
        .ok()?;
    let file_enc_sha256 = STANDARD
        .decode(read_non_empty_str(obj, "file_enc_sha256_b64")?)
        .ok()?;
    let file_sha256 = STANDARD
        .decode(read_non_empty_str(obj, "file_sha256_b64")?)
        .ok()?;
    if media_key.len() != 32 || file_enc_sha256.len() != 32 || file_sha256.len() != 32 {
        return None;
    }
    let mime_type = read_non_empty_str(obj, "mime_type").map(str::to_owned);
    let sidecar_b64 = read_non_empty_str(obj, "sidecar_b64").map(str::to_owned);
    let file_length = obj.get("file_length").and_then(Value::as_u64);
    let static_url = read_non_empty_str(obj, "url")
        .filter(|url| is_valid_whatsapp_net_url(url))
        .map(str::to_owned);

    Some(HatchSecureMedia {
        media_type,
        direct_path,
        media_key,
        file_enc_sha256,
        file_sha256,
        mime_type,
        sidecar_b64,
        file_length,
        static_url,
    })
}

fn read_non_empty_str<'a>(obj: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// Matches `WAWebAIHatchIdentityStore.validateWhatsAppNetUrl`:
/// `/^https:\/\/[a-z0-9.-]+\.whatsapp\.net\//`.
fn is_valid_whatsapp_net_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let Some((host, _path)) = rest.split_once('/') else {
        return false;
    };
    let Some(prefix) = host.strip_suffix(".whatsapp.net") else {
        return false;
    };
    !prefix.is_empty()
        && prefix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bot_node(jid: &str, persona_id: &str) -> NodeBuilder {
        NodeBuilder::new("bot")
            .attr("jid", jid)
            .attr("persona_id", persona_id)
    }

    fn iq_with(bot: Node) -> Node {
        NodeBuilder::new("iq")
            .attr("type", "result")
            .attr("from", "s.whatsapp.net")
            .children([bot])
            .build()
    }

    fn parse(iq: &Node) -> Result<BotList, BotParseError> {
        GetBotListSpec.parse_response(&iq.as_node_ref())
    }

    #[test]
    fn request_asks_for_v2_on_the_bot_namespace() {
        let iq = GetBotListSpec.build_iq();
        assert_eq!(iq.namespace, "bot");
        assert_eq!(iq.query_type, crate::request::InfoQueryType::Get);
        assert_eq!(iq.to.to_string(), "s.whatsapp.net");

        let Some(NodeContent::Nodes(children)) = iq.content else {
            panic!("bot list request must carry a <bot> child");
        };
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].tag, "bot");
        assert!(children[0].attrs.get("v").is_some_and(|v| v == "2"));
    }

    #[test]
    fn parses_v2_response_with_default_sections_and_themes() {
        let iq = iq_with(
            NodeBuilder::new("bot")
                .attr("v", "2")
                .children([
                    NodeBuilder::new("default")
                        .attr("jid", "10000000000000@bot")
                        .attr("persona_id", "persona-default")
                        .build(),
                    NodeBuilder::new("section")
                        .attr("name", "All")
                        .attr("type", "all")
                        .children([
                            bot_node("10000000000000@bot", "persona-default")
                                .attr("count", "7")
                                .children([NodeBuilder::new("theme")
                                    .attr("mode", "light")
                                    .children([
                                        NodeBuilder::new("background")
                                            .string_content("#FFFFFF")
                                            .build(),
                                        NodeBuilder::new("primary_text")
                                            .string_content("#111111")
                                            .build(),
                                        NodeBuilder::new("secondary_text")
                                            .string_content("#666666")
                                            .build(),
                                    ])
                                    .build()])
                                .build(),
                            bot_node("20000000000000@bot", "persona-second").build(),
                        ])
                        .build(),
                ])
                .build(),
        );

        let list = parse(&iq).expect("v2 payload parses");
        assert_eq!(list.version, BotListVersion::V2);
        assert_eq!(list.bhash, None);
        assert_eq!(
            list.default_jid().map(|jid| jid.to_string()),
            Some("10000000000000@bot".to_string())
        );

        assert_eq!(list.sections.len(), 1);
        let section = &list.sections[0];
        assert_eq!(section.name.as_deref(), Some("All"));
        assert_eq!(section.section_type, BotSectionType::All);
        assert_eq!(section.display_type, None);
        assert_eq!(section.bots.len(), 2);

        let first = &section.bots[0];
        assert_eq!(first.persona_id, "persona-default");
        assert_eq!(first.count, Some(7));
        assert_eq!(first.card_title, None);
        assert_eq!(first.themes.len(), 1);
        assert_eq!(first.themes[0].mode, BotThemeMode::Light);
        assert_eq!(first.themes[0].background.as_deref(), Some("#FFFFFF"));
        assert_eq!(first.themes[0].primary_text.as_deref(), Some("#111111"));
        assert_eq!(first.themes[0].secondary_text.as_deref(), Some("#666666"));

        // The default bot is already in a section, so flattening must not duplicate it.
        assert_eq!(list.flatten().len(), 2);
    }

    #[test]
    fn parses_v3_response_with_bhash_display_type_and_card_title() {
        let iq = iq_with(
            NodeBuilder::new("bot")
                .attr("v", "3")
                .attr("bhash", "cafebabe")
                .children([
                    NodeBuilder::new("default")
                        .attr("jid", "10000000000000@bot")
                        .attr("persona_id", "persona-default")
                        .build(),
                    NodeBuilder::new("section")
                        .attr("name", "Featured")
                        .attr("type", "featured")
                        .attr("display_type", "hscroll_large")
                        .children([bot_node("20000000000000@bot", "persona-second")
                            .attr("card_title", "Try me")
                            .build()])
                        .build(),
                ])
                .build(),
        );

        let list = parse(&iq).expect("v3 payload parses");
        assert_eq!(list.version, BotListVersion::V3);
        assert_eq!(list.bhash.as_deref(), Some("cafebabe"));
        assert_eq!(
            list.sections[0].display_type,
            Some(BotSectionDisplayType::HscrollLarge)
        );
        assert_eq!(list.sections[0].section_type, BotSectionType::Featured);
        assert_eq!(
            list.sections[0].bots[0].card_title.as_deref(),
            Some("Try me")
        );
        assert!(list.sections[0].bots[0].themes.is_empty());

        // The default bot is in no section, so flattening prepends it.
        let flattened = list.flatten();
        assert_eq!(flattened.len(), 2);
        assert_eq!(flattened[0].persona_id, "persona-default");
    }

    #[test]
    fn keeps_sections_whose_type_is_not_recognised() {
        let iq = iq_with(
            NodeBuilder::new("bot")
                .attr("v", "2")
                .children([
                    NodeBuilder::new("default")
                        .attr("jid", "10000000000000@bot")
                        .attr("persona_id", "persona-default")
                        .build(),
                    NodeBuilder::new("section")
                        .attr("type", "all")
                        .children([bot_node("10000000000000@bot", "persona-all").build()])
                        .build(),
                    NodeBuilder::new("section")
                        .attr("type", "carousel_v9")
                        .children([bot_node("20000000000000@bot", "persona-new").build()])
                        .build(),
                ])
                .build(),
        );

        let list = parse(&iq).expect("unknown section types must not fail the parse");
        assert_eq!(list.sections.len(), 2);
        assert_eq!(
            list.sections[1].section_type,
            BotSectionType::Other("carousel_v9".to_string())
        );
        // The bot only the unknown section carries is still reachable.
        let personas: Vec<String> = list
            .flatten()
            .into_iter()
            .map(|bot| bot.persona_id)
            .collect();
        assert_eq!(personas, vec!["persona-all", "persona-new"]);
    }

    #[test]
    fn keeps_an_unknown_protocol_version() {
        // An unknown version is an unknown contract, so v2's <default> rule
        // must not be applied to it.
        let iq = iq_with(NodeBuilder::new("bot").attr("v", "4").build());
        let list = parse(&iq).expect("unknown version must not fail the parse");
        assert_eq!(list.version, BotListVersion::Other("4".to_string()));
        assert_eq!(list.default_bot, None);
    }

    #[test]
    fn v2_response_without_a_default_is_an_error() {
        // The official v2 parser requires <default>; a response without one makes
        // it fall through to v3, which then fails on the missing bhash.
        let iq = iq_with(
            NodeBuilder::new("bot")
                .attr("v", "2")
                .children([NodeBuilder::new("section")
                    .attr("type", "all")
                    .children([bot_node("10000000000000@bot", "persona-all").build()])
                    .build()])
                .build(),
        );
        let err = parse(&iq).expect_err("a v2 list with no <default> must fail");
        assert!(err.to_string().contains("<default>"), "got: {err}");
    }

    #[test]
    fn v3_response_without_a_default_is_accepted() {
        let iq = iq_with(
            NodeBuilder::new("bot")
                .attr("v", "3")
                .attr("bhash", "cafebabe")
                .children([NodeBuilder::new("section")
                    .attr("type", "all")
                    .attr("display_type", "listview")
                    .children([bot_node("10000000000000@bot", "persona-all").build()])
                    .build()])
                .build(),
        );
        let list = parse(&iq).expect("v3 makes <default> optional");
        assert_eq!(list.default_bot, None);
        assert_eq!(list.flatten().len(), 1);
    }

    #[test]
    fn v3_response_without_a_bhash_is_an_error() {
        // bhash is required by the official v3 parser the same way <default> is
        // required by v2, so a v3 response without it is one no client accepts.
        let iq = iq_with(
            NodeBuilder::new("bot")
                .attr("v", "3")
                .children([NodeBuilder::new("section")
                    .attr("type", "all")
                    .children([bot_node("10000000000000@bot", "persona-all").build()])
                    .build()])
                .build(),
        );
        let err = parse(&iq).expect_err("a v3 list with no bhash must fail");
        assert!(err.to_string().contains("bhash"), "got: {err}");
    }

    #[test]
    fn v2_response_without_a_bhash_is_accepted() {
        // The v2 variant has no bhash at all; the v3 rule must not leak into it.
        let iq = iq_with(
            NodeBuilder::new("bot")
                .attr("v", "2")
                .children([NodeBuilder::new("default")
                    .attr("jid", "10000000000000@bot")
                    .attr("persona_id", "persona-default")
                    .build()])
                .build(),
        );
        let list = parse(&iq).expect("v2 carries no bhash");
        assert_eq!(list.bhash, None);
    }

    #[test]
    fn default_without_persona_id_is_an_error() {
        let iq = iq_with(
            NodeBuilder::new("bot")
                .attr("v", "2")
                .children([NodeBuilder::new("default")
                    .attr("jid", "10000000000000@bot")
                    .build()])
                .build(),
        );
        let err = parse(&iq).expect_err("a <default> with no persona_id must fail");
        assert!(err.to_string().contains("persona_id"), "got: {err}");
    }

    #[test]
    fn response_without_a_bot_node_is_an_error() {
        let iq = NodeBuilder::new("iq").attr("type", "result").build();
        let err = parse(&iq).expect_err("a response with no <bot> child must fail");
        assert!(err.to_string().contains("<bot>"), "got: {err}");
    }

    #[test]
    fn server_error_response_is_an_error() {
        // The request layer turns `type="error"` into `IqError::ServerError` before
        // the spec sees it; this pins the behaviour if one ever reaches the parser.
        let iq = NodeBuilder::new("iq")
            .attr("type", "error")
            .attr("from", "s.whatsapp.net")
            .children([NodeBuilder::new("error")
                .attr("code", "403")
                .attr("text", "forbidden")
                .build()])
            .build();
        let err = parse(&iq).expect_err("an error IQ must not parse as a bot list");
        assert!(err.to_string().contains("<bot>"), "got: {err}");
    }

    #[test]
    fn response_without_a_version_attribute_is_an_error() {
        let iq = iq_with(NodeBuilder::new("bot").build());
        let err = parse(&iq).expect_err("a <bot> with no v attribute must fail");
        assert!(err.to_string().contains("v attribute"), "got: {err}");
    }

    #[test]
    fn bot_without_persona_id_is_an_error() {
        let iq = iq_with(
            NodeBuilder::new("bot")
                .attr("v", "2")
                .children([
                    NodeBuilder::new("default")
                        .attr("jid", "10000000000000@bot")
                        .attr("persona_id", "persona-default")
                        .build(),
                    NodeBuilder::new("section")
                        .attr("type", "all")
                        .children([NodeBuilder::new("bot")
                            .attr("jid", "10000000000000@bot")
                            .build()])
                        .build(),
                ])
                .build(),
        );
        let err = parse(&iq).expect_err("a <bot> with no persona_id must fail");
        assert!(err.to_string().contains("persona_id"), "got: {err}");
    }

    #[test]
    fn section_without_a_type_is_an_error() {
        let iq = iq_with(
            NodeBuilder::new("bot")
                .attr("v", "2")
                .children([
                    NodeBuilder::new("default")
                        .attr("jid", "10000000000000@bot")
                        .attr("persona_id", "persona-default")
                        .build(),
                    NodeBuilder::new("section").attr("name", "All").build(),
                ])
                .build(),
        );
        let err = parse(&iq).expect_err("a <section> with no type must fail");
        assert!(err.to_string().contains("type attribute"), "got: {err}");
    }

    #[test]
    fn bot_list_round_trips_through_a_node() {
        let list = BotList {
            version: BotListVersion::V3,
            bhash: Some("cafebabe".to_string()),
            default_bot: Some(BotDefault::new(
                "10000000000000@bot".parse().expect("jid"),
                "persona-default".to_string(),
            )),
            sections: vec![BotListSection {
                name: Some("All".to_string()),
                section_type: BotSectionType::All,
                display_type: Some(BotSectionDisplayType::Listview),
                bots: vec![BotListEntry {
                    card_title: Some("Try me".to_string()),
                    count: Some(3),
                    themes: vec![BotTheme {
                        mode: BotThemeMode::Dark,
                        background: Some("#000000".to_string()),
                        primary_text: Some("#FFFFFF".to_string()),
                        secondary_text: None,
                    }],
                    ..BotListEntry::new(
                        "20000000000000@bot".parse().expect("jid"),
                        "persona-second".to_string(),
                    )
                }],
            }],
        };

        let node = list.clone().into_node();
        assert_eq!(BotList::try_from_node(&node).expect("round trip"), list);
    }

    #[test]
    fn muse_bot_jid_helpers_match_only_hatch_bot_server_and_user() {
        let jid = muse_bot_jid();
        assert_eq!(jid.to_string(), "1807055946647697@bot");
        assert!(is_muse_bot_jid(&jid));
        assert!(!is_muse_bot_jid(&Jid::new(MUSE_BOT_USER, Server::Pn)));
        assert!(!is_muse_bot_jid(&Jid::new("10000000000000", Server::Bot)));
    }

    #[test]
    fn hatch_bot_profile_parses_ab_prop_and_ignores_invalid_fields() {
        assert_eq!(HatchBotProfile::parse_ab_prop(""), None);
        assert_eq!(HatchBotProfile::parse_ab_prop("not-json"), None);
        assert_eq!(HatchBotProfile::parse_ab_prop("[]"), None);
        assert_eq!(HatchBotProfile::parse_ab_prop("{}"), None);
        assert_eq!(
            HatchBotProfile::parse_ab_prop(r#"{"name":"","profile_thumb":""}"#),
            None
        );

        let full = HatchBotProfile::parse_ab_prop(
            r#"{"name":"Muse","profile_thumb":"https://static.whatsapp.net/muse.png"}"#,
        )
        .expect("valid profile");
        assert_eq!(full.name.as_deref(), Some("Muse"));
        assert_eq!(
            full.profile_thumb.as_deref(),
            Some("https://static.whatsapp.net/muse.png")
        );

        // Non-string fields are ignored independently, matching WAWebHatchGating.
        let partial = HatchBotProfile::parse_ab_prop(
            r#"{"name":123,"profile_thumb":"https://static.whatsapp.net/muse.png"}"#,
        )
        .expect("partial profile");
        assert_eq!(partial.name, None);
        assert_eq!(
            partial.profile_thumb.as_deref(),
            Some("https://static.whatsapp.net/muse.png")
        );

        // Whitespace-only fields are blank and dropped independently, while a
        // valid sibling survives. Non-blank values are kept verbatim, matching
        // the string WAWebHatchGating returns.
        assert_eq!(
            HatchBotProfile::parse_ab_prop(r#"{"name":"  ","profile_thumb":"\t"}"#),
            None
        );
        let blank_name = HatchBotProfile::parse_ab_prop(
            r#"{"name":"  ","profile_thumb":"https://static.whatsapp.net/muse.png"}"#,
        )
        .expect("profile with blank name but valid thumbnail");
        assert_eq!(blank_name.name, None);
        assert_eq!(
            blank_name.profile_thumb.as_deref(),
            Some("https://static.whatsapp.net/muse.png")
        );
        let blank_thumb =
            HatchBotProfile::parse_ab_prop(r#"{"name":" Muse ","profile_thumb":"  "}"#)
                .expect("profile with valid name but blank thumbnail");
        assert_eq!(blank_thumb.name.as_deref(), Some(" Muse "));
        assert_eq!(blank_thumb.profile_thumb, None);
    }

    #[test]
    fn hatch_identity_update_parses_name_secure_image_and_video_variants() {
        let media_key = [7u8; 32];
        let enc_hash = [8u8; 32];
        let plain_hash = [9u8; 32];
        let key_b64 = STANDARD.encode(media_key);
        let enc_b64 = STANDARD.encode(enc_hash);
        let plain_b64 = STANDARD.encode(plain_hash);

        let payload = serde_json::json!({
            "version": 1,
            "payload": {
                "event": "identity.updated",
                "ts_ms": 1_700_000_000_123_i64,
                "seq": 42,
                "payload": {
                    "session_id": "sess-1",
                    "name": "Muse Assistant",
                    "avatar": {
                        "secure_image": {
                            "media_type": "image",
                            "direct_path": "/v/t62.7118-24/sample",
                            "media_key_b64": key_b64,
                            "file_enc_sha256_b64": enc_b64,
                            "file_sha256_b64": plain_b64,
                            "mime_type": "image/webp",
                            "file_length": 4096,
                            "url": "https://mmg.whatsapp.net/v/t62.7118-24/sample"
                        },
                        "secure_video_variants": [
                            {
                                "variant": "working",
                                "media": {
                                    "media_type": "video",
                                    "direct_path": "/v/t62.7161-24/working",
                                    "media_key_b64": key_b64,
                                    "file_enc_sha256_b64": enc_b64,
                                    "file_sha256_b64": plain_b64,
                                    "mime_type": "video/mp4",
                                    "sidecar_b64": "AAAA",
                                    "url": "https://evil.example.com/blocked"
                                }
                            },
                            {
                                "variant": "",
                                "media": {
                                    "media_type": "video",
                                    "direct_path": "/ignored"
                                }
                            }
                        ]
                    }
                }
            }
        });

        let update = parse_hatch_identity_update(&serde_json::to_vec(&payload).unwrap(), Some(99))
            .expect("valid identity update")
            .expect("some identity");
        assert_eq!(update.name.as_deref(), Some("Muse Assistant"));
        assert_eq!(update.timestamp_ms, Some(1_700_000_000_123));
        assert_eq!(update.seq, Some(42));
        assert_eq!(update.session_id.as_deref(), Some("sess-1"));

        let image = update.secure_image.expect("secure_image");
        assert_eq!(image.media_type, HatchSecureMediaType::Image);
        assert_eq!(image.app_info(), MediaType::Image);
        assert_eq!(image.direct_path(), Some("/v/t62.7118-24/sample"));
        assert_eq!(image.media_key(), Some(media_key.as_slice()));
        assert_eq!(image.file_enc_sha256(), Some(enc_hash.as_slice()));
        assert_eq!(image.file_sha256(), Some(plain_hash.as_slice()));
        assert_eq!(image.file_length(), Some(4096));
        assert_eq!(image.mime_type.as_deref(), Some("image/webp"));
        assert_eq!(
            image.static_url(),
            Some("https://mmg.whatsapp.net/v/t62.7118-24/sample")
        );

        assert_eq!(update.secure_video_variants.len(), 1);
        let working = update
            .secure_video_variants
            .get("working")
            .expect("working variant");
        assert_eq!(working.media_type, HatchSecureMediaType::Video);
        assert_eq!(working.app_info(), MediaType::Video);
        assert_eq!(working.sidecar_b64.as_deref(), Some("AAAA"));
        // Non-whatsapp.net URLs are stripped, matching validateWhatsAppNetUrl.
        assert_eq!(working.static_url(), None);
    }

    #[test]
    fn hatch_identity_update_rejects_short_media_keys_and_digests_but_keeps_valid_entries() {
        let key_b64 = STANDARD.encode([7u8; 32]);
        let enc_b64 = STANDARD.encode([8u8; 32]);
        let plain_b64 = STANDARD.encode([9u8; 32]);
        let short_b64 = STANDARD.encode([0u8; 1]);
        let short_key_b64 = STANDARD.encode([7u8; 16]);
        let long_b64 = STANDARD.encode([9u8; 33]);

        let media =
            |media_type: &str, direct_path: &str, media_key: &str, enc: &str, plain: &str| {
                serde_json::json!({
                    "media_type": media_type,
                    "direct_path": direct_path,
                    "media_key_b64": media_key,
                    "file_enc_sha256_b64": enc,
                    "file_sha256_b64": plain,
                })
            };

        // Both one-byte digests decode as base64 but are not SHA-256 digests.
        // The still image is dropped while the valid name is preserved.
        let payload = serde_json::json!({
            "version": 1,
            "payload": {
                "event": "identity.updated",
                "payload": {
                    "name": "Muse",
                    "avatar": {
                        "secure_image": media("image", "/bad-image", &key_b64, &short_b64, &short_b64),
                        "secure_video_variants": [
                            {
                                "variant": "short-key",
                                "media": media("video", "/short-key", &short_key_b64, &enc_b64, &plain_b64)
                            },
                            {
                                "variant": "short-enc",
                                "media": media("video", "/short-enc", &key_b64, &short_b64, &plain_b64)
                            },
                            {
                                "variant": "short-plain",
                                "media": media("video", "/short-plain", &key_b64, &enc_b64, &short_b64)
                            },
                            {
                                "variant": "long-plain",
                                "media": media("video", "/long-plain", &key_b64, &enc_b64, &long_b64)
                            },
                            {
                                "variant": "working",
                                "media": media("video", "/working", &key_b64, &enc_b64, &plain_b64)
                            }
                        ]
                    }
                }
            }
        });
        let update = parse_hatch_identity_update(&serde_json::to_vec(&payload).unwrap(), None)
            .expect("payload parses")
            .expect("name keeps the update");
        assert_eq!(update.name.as_deref(), Some("Muse"));
        assert_eq!(update.secure_image, None);
        assert_eq!(update.secure_video_variants.len(), 1);
        let working = update
            .secure_video_variants
            .get("working")
            .expect("valid variant");
        assert_eq!(working.direct_path(), Some("/working"));
        assert_eq!(working.media_key(), Some([7u8; 32].as_slice()));
        assert_eq!(working.file_enc_sha256(), Some([8u8; 32].as_slice()));
        assert_eq!(working.file_sha256(), Some([9u8; 32].as_slice()));

        // With no valid name or media left, a short digest alone is no update.
        let image_only = serde_json::json!({
            "version": 1,
            "payload": {
                "event": "identity.updated",
                "payload": {
                    "avatar": {
                        "secure_image": media("image", "/bad", &key_b64, &short_b64, &plain_b64)
                    }
                }
            }
        });
        assert_eq!(
            parse_hatch_identity_update(&serde_json::to_vec(&image_only).unwrap(), None)
                .expect("payload parses"),
            None
        );
    }

    #[test]
    fn hatch_identity_update_uses_fallback_timestamp_and_skips_non_identity_envelopes() {
        let name_only = serde_json::json!({
            "version": 1,
            "payload": {
                "event": "identity.updated",
                "payload": { "name": "Muse" }
            }
        });
        let parsed =
            parse_hatch_identity_update(&serde_json::to_vec(&name_only).unwrap(), Some(555))
                .expect("parses")
                .expect("some");
        assert_eq!(parsed.name.as_deref(), Some("Muse"));
        assert_eq!(parsed.timestamp_ms, Some(555));
        assert!(parsed.secure_image.is_none());
        assert!(parsed.secure_video_variants.is_empty());

        for ignored in [
            serde_json::json!({ "version": 1, "type": "req", "payload": {} }),
            serde_json::json!({ "version": 1, "type": "res", "payload": {} }),
            serde_json::json!({ "version": 2, "payload": { "method": "ideas.execute.record" } }),
            serde_json::json!({ "version": 1, "payload": { "event": "agent.status", "payload": {} } }),
            serde_json::json!({ "version": 1, "payload": { "event": "identity.updated", "payload": { "name": "   " } } }),
        ] {
            let res = parse_hatch_identity_update(&serde_json::to_vec(&ignored).unwrap(), None)
                .expect("ignored envelope must not error");
            assert_eq!(res, None, "payload={ignored}");
        }
    }

    #[test]
    fn hatch_identity_update_rejects_malformed_envelopes_and_validates_urls() {
        assert!(matches!(
            parse_hatch_identity_update(b"{not json", None),
            Err(HatchMetadataError::InvalidJson(_))
        ));
        assert!(matches!(
            parse_hatch_identity_update(b"[]", None),
            Err(HatchMetadataError::NonObjectPayload)
        ));
        assert!(matches!(
            parse_hatch_identity_update(br#"{"version":2,"payload":{}}"#, None),
            Err(HatchMetadataError::UnsupportedVersion(Some(2)))
        ));
        assert!(matches!(
            parse_hatch_identity_update(br#"{"version":1,"payload":"bad"}"#, None),
            Err(HatchMetadataError::InvalidPayload)
        ));
        assert!(matches!(
            parse_hatch_identity_update(br#"{"version":1,"payload":{"event":""}}"#, None),
            Err(HatchMetadataError::MissingOpKey)
        ));

        assert!(is_valid_whatsapp_net_url("https://mmg.whatsapp.net/a"));
        assert!(is_valid_whatsapp_net_url("https://a-1.b2.whatsapp.net/"));
        assert!(!is_valid_whatsapp_net_url("http://mmg.whatsapp.net/a"));
        assert!(!is_valid_whatsapp_net_url("https://whatsapp.net/a"));
        assert!(!is_valid_whatsapp_net_url("https://MMG.whatsapp.net/a"));
        assert!(!is_valid_whatsapp_net_url("https://mmg.whatsapp.net"));
        assert!(!is_valid_whatsapp_net_url(
            "https://evil.com/mmg.whatsapp.net/"
        ));
    }
}
