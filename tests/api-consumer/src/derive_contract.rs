//! Expand the published macros in a downstream crate, including on WASM.

use core::convert::Infallible;
use wacore::protocol::ProtocolNode;

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(tag = "synthetic")]
pub struct Attributes {
    #[attr(name = "value")]
    pub value: String,
}

#[derive(wacore::ProtocolNode)]
#[protocol(tag = "synthetic-empty")]
pub struct Empty;

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(tag = "synthetic-marker", no_default)]
pub struct Marker;

impl Default for Marker {
    fn default() -> Self {
        Self
    }
}

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(tag = "synthetic-offset")]
pub struct Offset {
    #[attr(name = "offset", i32, default = "-1")]
    pub offset: Option<i32>,
}

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(tag = "synthetic-limits")]
pub struct Limits {
    #[attr(name = "a", u64, default = "7")]
    pub a: Option<u64>,
    #[attr(name = "b", u32, lenient, default = "8")]
    pub b: Option<u32>,
    #[attr(name = "c", u32, default = "9")]
    pub c: Option<u32>,
}

pub fn parse_attributes(
    node: &wacore_binary::Node,
) -> Result<Attributes, wacore::protocol::ProtocolNodeError> {
    Attributes::try_from_node(node)
}

#[derive(Debug, PartialEq, wacore::WireEnum)]
pub enum TextCode {
    #[wire = "known"]
    Known,
    #[wire_fallback]
    Unknown(String),
}

#[derive(Debug, PartialEq, wacore::WireEnum)]
#[wire(kind = "int")]
pub enum NumericCode {
    #[wire = 1]
    Known,
    #[wire_fallback]
    Unknown(i32),
}

#[derive(wacore::WireEnum)]
#[wire(tag = "kind")]
pub enum Payload {
    #[wire = "known"]
    Known { value: String },
}

pub fn serialize_payload(value: String) -> serde_json::Value {
    serde_json::to_value(Payload::Known { value }).expect("synthetic payload serializes")
}

pub fn recognize_tag(value: &str) -> bool {
    matches!(PayloadTag::try_from(value), Ok(PayloadTag::Known))
}

#[test]
fn expansion_preserves_unknown_values_and_generated_tag_dispatch() {
    let node = Attributes {
        value: "synthetic".into(),
    }
    .into_node();
    assert_eq!(parse_attributes(&node).unwrap().value, "synthetic");
    assert_eq!(Empty.into_node().tag, "synthetic-empty");
    assert_eq!(Marker::default().into_node().tag, "synthetic-marker");
    assert_eq!(Offset::default().offset, Some(-1));
    let offset_node = wacore_binary::builder::NodeBuilder::new("synthetic-offset").build();
    assert_eq!(
        Offset::try_from_node(&offset_node).unwrap().offset,
        Some(-1)
    );
    // A present but unparseable value reads as absent, not as the default.
    let invalid_offset = wacore_binary::builder::NodeBuilder::new("synthetic-offset")
        .attr("offset", "abc")
        .build();
    assert_eq!(Offset::try_from_node(&invalid_offset).unwrap().offset, None);
    let limits_node = wacore_binary::builder::NodeBuilder::new("synthetic-limits").build();
    assert_eq!(
        Limits::try_from_node(&limits_node).unwrap(),
        Limits {
            a: Some(7),
            b: Some(8),
            c: Some(9)
        }
    );
    let invalid_limits = wacore_binary::builder::NodeBuilder::new("synthetic-limits")
        .attr("a", "abc")
        .attr("b", "4294967296")
        .attr("c", "abc")
        .build();
    assert_eq!(
        Limits::try_from_node(&invalid_limits).unwrap(),
        Limits {
            a: None,
            b: None,
            c: None
        }
    );
    // Non-lenient u32 overflow stays an error even with a default.
    let overflow_limits = wacore_binary::builder::NodeBuilder::new("synthetic-limits")
        .attr("c", "4294967296")
        .build();
    assert!(matches!(
        Limits::try_from_node(&overflow_limits),
        Err(wacore::protocol::ProtocolNodeError::AttributeOverflow {
            name: "c",
            value: 4_294_967_296,
            maximum: 4_294_967_295,
        })
    ));
    let text: TextCode = serde_json::from_str("\"future-code\"").unwrap();
    assert_eq!(text, TextCode::Unknown("future-code".into()));
    assert_eq!(serde_json::to_string(&text).unwrap(), "\"future-code\"");
    let number: NumericCode = serde_json::from_str("987654").unwrap();
    assert_eq!(number, NumericCode::Unknown(987654));
    assert_eq!(serde_json::to_string(&number).unwrap(), "987654");
    assert!(recognize_tag("known"));
    assert!(!recognize_tag("future-code"));
    assert_eq!(
        serialize_payload("synthetic".into()),
        serde_json::json!({"kind":"known","value":"synthetic"})
    );
}

const SYNTHETIC_MAX: u32 = 10;

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(attrs)]
pub struct SyntheticDetails {
    #[attr(name = "label", optional)]
    pub label: Option<String>,
    #[attr(name = "enabled", bool, strict, default = "true", skip_default)]
    pub enabled: bool,
}

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(
    tag = "synthetic-root",
    alias = "synthetic-alias",
    const_attr(name = "version", value = "1", first)
)]
pub struct SyntheticRoot {
    #[attr(name = "count", u32, bounded = "SYNTHETIC_MAX")]
    pub count: Option<u32>,
    #[attr(flatten)]
    pub details: Option<Box<SyntheticDetails>>,
    #[child(name = "flag", presence)]
    pub flag: bool,
    #[child(name = "flag", attr = "mode", equals = "on")]
    pub flag_on: bool,
    #[child(name = "item", attr = "id", u64, strict)]
    pub item_id: Option<u64>,
    #[child(name = "payload", bytes, len = 3)]
    pub payload: Vec<u8>,
    #[child(name = "tags", dynamic_tags)]
    pub tags: Vec<String>,
}

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(tag = "synthetic-content")]
pub struct SyntheticContent {
    #[attr(name = "ts", i64)]
    pub ts: i64,
    #[content(bytes)]
    pub bytes: Option<Vec<u8>>,
}

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(tag = "synthetic-entry")]
pub struct SyntheticEntry {
    #[attr(name = "id", u32, strict)]
    pub id: u32,
}

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(tag = "synthetic-list", any_tag, error = "Infallible", empty_children)]
pub struct SyntheticList {
    #[child(name = "synthetic-entry", container = "list", lenient)]
    pub entries: Vec<SyntheticEntry>,
}

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(tag = "synthetic-choice")]
pub enum SyntheticChoice {
    #[child(name = "synthetic-entry")]
    Entry(SyntheticEntry),
}

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(tag = "synthetic-disc")]
pub struct SyntheticDiscEntry {
    #[attr(name = "a", u32, strict)]
    pub a: u32,
}

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(tag = "synthetic-disc")]
pub enum SyntheticDiscriminated {
    #[protocol(attr = "a")]
    A(SyntheticDiscEntry),
}

#[test]
fn expansion_covers_grouped_children_aliases_and_lenient_lists() {
    use wacore_binary::builder::NodeBuilder;

    let node = NodeBuilder::new("synthetic-alias")
        .attr("count", "3")
        .attr("label", "synthetic")
        .attr("enabled", "false")
        .children([
            NodeBuilder::new("flag").attr("mode", "on").build(),
            NodeBuilder::new("item").attr("id", "7").build(),
            NodeBuilder::new("payload").bytes(vec![1, 2, 3]).build(),
            NodeBuilder::new("tags")
                .children([NodeBuilder::new("alpha").build()])
                .build(),
        ])
        .build();
    let parsed = SyntheticRoot::try_from_node(&node).unwrap();
    assert_eq!(parsed.count, Some(3));
    assert_eq!(
        parsed.details.as_deref(),
        Some(&SyntheticDetails {
            label: Some("synthetic".into()),
            enabled: false,
        })
    );
    assert!(parsed.flag && parsed.flag_on);
    assert_eq!(parsed.item_id, Some(7));
    assert_eq!(parsed.payload, vec![1, 2, 3]);
    assert_eq!(parsed.tags, vec!["alpha".to_string()]);
    let emitted = parsed.into_node();
    assert_eq!(emitted.tag, "synthetic-root");
    assert_eq!(
        emitted.attrs().optional_string("version").as_deref(),
        Some("1")
    );

    // A bounded attribute rejects above the bound with both numbers.
    let over = NodeBuilder::new("synthetic-root")
        .attr("count", "11")
        .build();
    assert!(matches!(
        SyntheticRoot::try_from_node(&over),
        Err(wacore::protocol::ProtocolNodeError::AttributeOverflow {
            name: "count",
            value: 11,
            maximum: 10,
        })
    ));

    let content = NodeBuilder::new("synthetic-content")
        .attr("ts", "5")
        .bytes(vec![9])
        .build();
    assert_eq!(
        SyntheticContent::try_from_node(&content).unwrap(),
        SyntheticContent {
            ts: 5,
            bytes: Some(vec![9]),
        }
    );

    // Lenient lists skip malformed entries and cannot fail.
    let list = NodeBuilder::new("iq")
        .children([NodeBuilder::new("list")
            .children([
                NodeBuilder::new("synthetic-entry").attr("id", "1").build(),
                NodeBuilder::new("synthetic-entry")
                    .attr("id", "bogus")
                    .build(),
            ])
            .build()])
        .build();
    assert_eq!(
        SyntheticList::try_from_node(&list).unwrap().entries,
        vec![SyntheticEntry { id: 1 }]
    );

    let choice = NodeBuilder::new("synthetic-choice")
        .children([NodeBuilder::new("synthetic-entry").attr("id", "2").build()])
        .build();
    assert_eq!(
        SyntheticChoice::try_from_node(&choice).unwrap(),
        SyntheticChoice::Entry(SyntheticEntry { id: 2 })
    );
    let disc = NodeBuilder::new("synthetic-disc").attr("a", "4").build();
    assert_eq!(
        SyntheticDiscriminated::try_from_node(&disc).unwrap(),
        SyntheticDiscriminated::A(SyntheticDiscEntry { a: 4 })
    );
    let neither = NodeBuilder::new("synthetic-disc").build();
    assert!(matches!(
        SyntheticDiscriminated::try_from_node(&neither),
        Err(wacore::protocol::ProtocolNodeError::MissingVariant {
            tag: "synthetic-disc",
            ..
        })
    ));

    let missing = NodeBuilder::new("synthetic-choice").build();
    assert!(matches!(
        SyntheticChoice::try_from_node(&missing),
        Err(wacore::protocol::ProtocolNodeError::MissingChild {
            tag: "synthetic-choice"
        })
    ));
}

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(tag = "synthetic-aliased")]
pub struct SyntheticAliased {
    #[attr(name = "count", alias = "legacy_count", u64)]
    pub count: Option<u64>,
    #[attr(name = "enabled", alias = "legacy_enabled", bool, strict)]
    pub enabled: Option<bool>,
    #[attr(name = "peer", alias = "legacy_peer", jid)]
    pub peer: Option<wacore_binary::Jid>,
    #[attr(
        name = "limit",
        alias = "legacy_limit",
        u32,
        bounded = "SYNTHETIC_MAX",
        default = "3"
    )]
    pub limit: Option<u32>,
    #[attr(name = "flag", bool, default = "true")]
    pub flag: Option<bool>,
    #[attr(name = "offset", i64, default = "7")]
    pub offset: Option<i64>,
    #[attr(name = "strict_count", u64, strict, default = "9")]
    pub strict_count: u64,
    #[attr(name = "literal", bool, literal_true)]
    pub literal: Option<bool>,
}

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(
    tag = "synthetic-unit",
    alias = "synthetic-unit-legacy",
    const_attr(name = "version", value = "1"),
    const_child(name = "marker", bytes = [5])
)]
pub struct SyntheticUnit;

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(
    tag = "synthetic-validated-choice",
    alias = "synthetic-validated-legacy",
    const_attr(name = "version", value = "1"),
    validate = "validate"
)]
pub enum SyntheticValidatedChoice {
    #[child(name = "synthetic-entry")]
    Entry(SyntheticEntry),
}

impl SyntheticValidatedChoice {
    fn validate(&self) -> Result<(), wacore::protocol::ProtocolNodeError> {
        match self {
            Self::Entry(entry) if entry.id == 0 => {
                Err(wacore::protocol::ProtocolNodeError::MissingAttribute { name: "id" })
            }
            _ => Ok(()),
        }
    }
}

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(tag = "synthetic-grouped-text")]
pub struct SyntheticGroupedText {
    #[child(name = "note", presence)]
    pub note_present: bool,
    #[child(name = "note", text)]
    pub note: Option<String>,
}

#[test]
fn expansion_honors_aliases_defaults_and_wrapper_options() {
    use wacore_binary::builder::NodeBuilder;

    let aliased = NodeBuilder::new("synthetic-aliased")
        .attr("legacy_count", "7")
        .attr("legacy_enabled", "true")
        .attr("legacy_peer", "12345@s.whatsapp.net")
        .build();
    let parsed = SyntheticAliased::try_from_node(&aliased).unwrap();
    assert_eq!(parsed.count, Some(7));
    assert_eq!(parsed.enabled, Some(true));
    assert_eq!(
        parsed.peer.map(|jid| jid.user.to_string()),
        Some("12345".to_string())
    );
    // Defaults cover absence for optional and bounded fields alike.
    assert_eq!(parsed.limit, Some(3));
    assert_eq!(parsed.flag, Some(true));
    assert_eq!(parsed.offset, Some(7));
    assert_eq!(parsed.strict_count, 9);
    assert_eq!(parsed.literal, None);
    assert_eq!(SyntheticAliased::default().flag, Some(true));
    // A present but malformed strict value errors instead of
    // falling back to the default.
    let malformed = NodeBuilder::new("synthetic-aliased")
        .attr("strict_count", "bogus")
        .build();
    assert!(matches!(
        SyntheticAliased::try_from_node(&malformed),
        Err(wacore::protocol::ProtocolNodeError::InvalidInteger {
            name: "strict_count",
            ..
        })
    ));
    let literal = NodeBuilder::new("synthetic-aliased")
        .attr("literal", "1")
        .build();
    assert_eq!(
        SyntheticAliased::try_from_node(&literal).unwrap().literal,
        Some(false)
    );

    // Unit structs emit their constants and parse their alias.
    let unit = SyntheticUnit.into_node();
    assert_eq!(
        unit.attrs().optional_string("version").as_deref(),
        Some("1")
    );
    assert_eq!(unit.children().map(|c| c.len()), Some(1));
    let legacy_unit = NodeBuilder::new("synthetic-unit-legacy").build();
    assert_eq!(
        SyntheticUnit::try_from_node(&legacy_unit).unwrap(),
        SyntheticUnit
    );

    // Child-tag enums honor the wrapper tag policy, constants and
    // the validator.
    let choice = SyntheticValidatedChoice::Entry(SyntheticEntry { id: 2 }).into_node();
    assert_eq!(
        choice.attrs().optional_string("version").as_deref(),
        Some("1")
    );
    let legacy_choice = NodeBuilder::new("synthetic-validated-legacy")
        .children([NodeBuilder::new("synthetic-entry").attr("id", "2").build()])
        .build();
    assert_eq!(
        SyntheticValidatedChoice::try_from_node(&legacy_choice).unwrap(),
        SyntheticValidatedChoice::Entry(SyntheticEntry { id: 2 })
    );
    let invalid_choice = NodeBuilder::new("synthetic-validated-choice")
        .children([NodeBuilder::new("synthetic-entry").attr("id", "0").build()])
        .build();
    assert!(SyntheticValidatedChoice::try_from_node(&invalid_choice).is_err());

    // A presence flag and a text field sharing a tag emit one child.
    let grouped = SyntheticGroupedText {
        note_present: true,
        note: Some("hello".to_string()),
    }
    .into_node();
    let children = grouped.children().expect("grouped child");
    assert_eq!(children.len(), 1);
    assert_eq!(
        SyntheticGroupedText::try_from_node(&grouped).unwrap(),
        SyntheticGroupedText {
            note_present: true,
            note: Some("hello".to_string()),
        }
    );
}

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(attrs)]
pub struct SyntheticNestedDetails {
    #[attr(flatten)]
    pub details: Option<Box<SyntheticDetails>>,
}

#[test]
fn expansion_honors_nested_flatten_and_const_child_order() {
    use wacore::protocol::ProtocolAttrs;
    use wacore_binary::builder::NodeBuilder;

    let node = NodeBuilder::new("synthetic-root")
        .attr("label", "synthetic")
        .attr("enabled", "false")
        .build();
    let parsed = SyntheticNestedDetails::from_node_ref(&node.as_node_ref()).unwrap();
    assert_eq!(
        parsed.details.as_deref(),
        Some(&SyntheticDetails {
            label: Some("synthetic".into()),
            enabled: false,
        })
    );

    // An unpositioned constant child emits last, after the payload.
    let unit = SyntheticUnit.into_node();
    let children = unit.children().expect("const child");
    assert_eq!(children[0].tag, "marker");
}
