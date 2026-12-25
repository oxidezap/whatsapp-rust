//! Expand the published macros in a downstream crate, including on WASM.

use wacore::protocol::ProtocolNode;

#[derive(Debug, PartialEq, wacore::ProtocolNode)]
#[protocol(tag = "synthetic")]
pub struct Attributes {
    #[attr(name = "value")]
    pub value: String,
}

#[derive(wacore::EmptyNode)]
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
        Err(wacore::protocol::ProtocolNodeError::AttributeOverflow { name: "c" })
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
