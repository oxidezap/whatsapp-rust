//! Shared parse helpers for `ProtocolNode` derive expansions.
//!
//! Each helper is the one outlined copy of a shape the derive would
//! otherwise duplicate per field (bounded integers, strict booleans,
//! byte-content children, lenient child lists). They return
//! [`ProtocolNodeError`] for the expansion to map through the node's
//! [`ProtocolNodeErrorFactory`](super::ProtocolNodeErrorFactory), so a
//! custom error type rebuilds its exact variant from the payload.

use super::{ParseStringEnum, ProtocolNode, ProtocolNodeError, parse_string_enum};
use wacore_binary::{Jid, NodeContentRef, NodeRef};

/// An enum over two presence children (`presence_pair`): the first
/// tag named in the attribute, the second the field's own child name.
/// `Default` is the neither-present variant.
#[doc(hidden)]
pub trait PresencePair: Default {
    fn from_presence(first: bool, second: bool) -> Self;
    fn allows_first(&self) -> bool;
    fn allows_second(&self) -> bool;
}

/// A sibling field that can gate a child's emission (`requires`):
/// a `bool` flag, or a presence-pair enum gating on its second child.
#[doc(hidden)]
pub trait ChildGate {
    fn is_open(&self) -> bool;
}

impl ChildGate for bool {
    fn is_open(&self) -> bool {
        *self
    }
}

/// Optional strict integer attribute: absent is `None`, present but
/// unparseable is `InvalidInteger` carrying the offending value.
#[doc(hidden)]
#[inline(never)]
pub fn optional_strict_numeric_attr<T>(
    node: &NodeRef<'_>,
    name: &'static str,
) -> Result<Option<T>, ProtocolNodeError>
where
    T: std::str::FromStr<Err = std::num::ParseIntError>,
{
    optional_strict_numeric_value(node.attrs().optional_string(name), name)
}

/// [`optional_strict_numeric_attr`] over an already-read value, for
/// attributes with an alias fallback.
#[doc(hidden)]
#[inline(never)]
pub fn optional_strict_numeric_value<T>(
    value: Option<std::borrow::Cow<'_, str>>,
    name: &'static str,
) -> Result<Option<T>, ProtocolNodeError>
where
    T: std::str::FromStr<Err = std::num::ParseIntError>,
{
    match value {
        None => Ok(None),
        Some(value) => {
            value
                .parse()
                .map(Some)
                .map_err(|source| ProtocolNodeError::InvalidInteger {
                    name,
                    value: value.into_owned(),
                    source,
                })
        }
    }
}

/// Optional bounded `u32` attribute: absent is `None`, unparseable is
/// `InvalidInteger`, and a value above `maximum` (or above `u32::MAX`)
/// is `AttributeOverflow` carrying both numbers.
#[doc(hidden)]
#[inline(never)]
pub fn optional_bounded_u32_attr(
    node: &NodeRef<'_>,
    name: &'static str,
    maximum: u32,
) -> Result<Option<u32>, ProtocolNodeError> {
    optional_bounded_u32_value(node.attrs().optional_string(name), name, maximum)
}

/// [`optional_bounded_u32_attr`] over an already-read value.
#[doc(hidden)]
#[inline(never)]
pub fn optional_bounded_u32_value(
    raw: Option<std::borrow::Cow<'_, str>>,
    name: &'static str,
    maximum: u32,
) -> Result<Option<u32>, ProtocolNodeError> {
    let Some(value) = optional_strict_numeric_value::<u64>(raw, name)? else {
        return Ok(None);
    };
    if value > u64::from(maximum) {
        return Err(ProtocolNodeError::AttributeOverflow {
            name,
            value,
            maximum: u64::from(maximum),
        });
    }
    Ok(Some(value as u32))
}

/// Required bounded `u32` attribute on a child node: the child being
/// present makes the attribute required, so absence is
/// `MissingAttribute` for the factory to name the child from.
#[doc(hidden)]
#[inline(never)]
pub fn required_bounded_u32_attr(
    node: &NodeRef<'_>,
    name: &'static str,
    maximum: u32,
) -> Result<u32, ProtocolNodeError> {
    optional_bounded_u32_attr(node, name, maximum)?
        .ok_or(ProtocolNodeError::MissingAttribute { name })
}

/// [`required_bounded_u32_attr`] over an already-read value.
#[doc(hidden)]
#[inline(never)]
pub fn required_bounded_u32_value(
    raw: Option<std::borrow::Cow<'_, str>>,
    name: &'static str,
    maximum: u32,
) -> Result<u32, ProtocolNodeError> {
    optional_bounded_u32_value(raw, name, maximum)?
        .ok_or(ProtocolNodeError::MissingAttribute { name })
}

/// Optional protocol boolean whose malformed value is an error instead
/// of reading as absent: the attribute parser records the failure and
/// `finish` surfaces it, matching the hand-written parsers that called
/// `attrs.finish()?` after a boolean read.
#[doc(hidden)]
#[inline(never)]
pub fn optional_strict_bool_attr(
    node: &NodeRef<'_>,
    name: &'static str,
) -> Result<Option<bool>, ProtocolNodeError> {
    let mut attrs = node.attrs();
    let value = attrs.optional_bool_value(name);
    attrs.finish()?;
    Ok(value)
}

/// Text content of the first child with `tag`, parsed as a string enum;
/// a missing child, missing text, or unknown value all read as absent.
#[doc(hidden)]
pub fn optional_child_text_enum<T: ParseStringEnum>(node: &NodeRef<'_>, tag: &str) -> Option<T> {
    let text = super::optional_child_text(node, tag)?;
    parse_string_enum(&text).ok()
}

/// Lossy text of a nested child: invalid UTF-8 is replaced, matching
/// `NodeRef::content_as_string`, so a description with a stray byte
/// keeps its readable text instead of disappearing.
#[doc(hidden)]
pub fn nested_child_text_lossy(node: &NodeRef<'_>, tag: &str, nested: &str) -> Option<String> {
    crate::iq::node::optional_child(node, tag)?
        .get_optional_child(nested)?
        .content_as_string()
        .map(|text| text.into_string())
}

/// Whether `node` carries a `<child attr="value">` grandchild.
#[doc(hidden)]
pub fn nested_child_attr_equals(
    node: &NodeRef<'_>,
    child: &str,
    nested: &str,
    attr: &str,
    value: &str,
) -> bool {
    node.get_optional_child(child)
        .and_then(|child| child.get_optional_child(nested))
        .and_then(|nested| nested.attrs().optional_string(attr))
        .is_some_and(|actual| actual == value)
}

/// Tags of the children of the first `<tag>` child, in wire order.
#[doc(hidden)]
pub fn dynamic_tag_children(node: &NodeRef<'_>, tag: &str) -> Vec<String> {
    node.get_optional_child(tag)
        .and_then(|child| child.children())
        .map(|children| children.iter().map(|c| c.tag.to_string()).collect())
        .unwrap_or_default()
}

/// Every `<tag>` child that parses, skipping (and logging) the ones
/// that do not. With a container tag, children are read from the
/// container child when present and from `node` directly otherwise:
/// the two shapes a list response arrives in.
#[doc(hidden)]
pub fn collect_lenient_children<T: ProtocolNode>(
    node: &NodeRef<'_>,
    tag: &'static str,
    container: Option<&'static str>,
    warn_target: &'static str,
) -> Vec<T> {
    let parent = container.and_then(|name| node.get_optional_child(name));
    let parent = parent.unwrap_or(node);
    parent
        .get_children_by_tag(tag)
        .filter_map(|child| match T::try_from_node_ref(child) {
            Ok(value) => Some(value),
            Err(error) => {
                log::warn!(target: warn_target, "skipping unparseable <{tag}> child: {error}");
                None
            }
        })
        .collect()
}

/// A byte-string field the derive can read and write: raw `Vec<u8>`
/// or a role-typed wrapper over it. The conversion is the single
/// place a typed role meets the wire bytes, so a `#[child(bytes)]`
/// field keeps its role instead of falling back to `Vec<u8>`.
#[doc(hidden)]
pub trait ProtocolBytes: Sized {
    /// Wrap wire bytes. `Err((expected, actual))` when a fixed-width
    /// role rejects the length; the derive names the child tag.
    fn from_protocol_bytes(bytes: Vec<u8>) -> Result<Self, (usize, usize)>;
    fn into_protocol_bytes(self) -> Vec<u8>;
}

impl ProtocolBytes for Vec<u8> {
    fn from_protocol_bytes(bytes: Vec<u8>) -> Result<Self, (usize, usize)> {
        Ok(bytes)
    }
    fn into_protocol_bytes(self) -> Vec<u8> {
        self
    }
}

/// Wrap wire bytes in their field type, naming the child on a
/// fixed-width length mismatch.
#[doc(hidden)]
pub fn convert_protocol_bytes<T: ProtocolBytes>(
    bytes: Vec<u8>,
    tag: &'static str,
) -> Result<T, ProtocolNodeError> {
    T::from_protocol_bytes(bytes).map_err(|(expected, actual)| ProtocolNodeError::InvalidLength {
        tag,
        expected,
        actual,
    })
}

/// Byte content of a required child.
#[doc(hidden)]
#[inline(never)]
pub fn required_child_bytes(
    node: &NodeRef<'_>,
    tag: &'static str,
) -> Result<Vec<u8>, ProtocolNodeError> {
    let child = node
        .get_optional_child(tag)
        .ok_or(ProtocolNodeError::MissingChild { tag })?;
    match child.content.as_ref() {
        Some(NodeContentRef::Bytes(bytes)) => Ok(bytes.to_vec()),
        _ => Err(ProtocolNodeError::MissingBytes { tag }),
    }
}

/// Byte content of an optional child: absent is `None`, present with
/// non-byte content is `InvalidContent`.
#[doc(hidden)]
#[inline(never)]
pub fn optional_child_bytes_len(
    node: &NodeRef<'_>,
    tag: &'static str,
    len: usize,
) -> Result<Option<Vec<u8>>, ProtocolNodeError> {
    let bytes = optional_child_bytes(node, tag)?;
    if let Some(bytes) = &bytes
        && bytes.len() != len
    {
        return Err(ProtocolNodeError::InvalidLength {
            tag,
            expected: len,
            actual: bytes.len(),
        });
    }
    Ok(bytes)
}

pub fn optional_child_bytes(
    node: &NodeRef<'_>,
    tag: &'static str,
) -> Result<Option<Vec<u8>>, ProtocolNodeError> {
    let Some(child) = node.get_optional_child(tag) else {
        return Ok(None);
    };
    match child.content.as_ref() {
        Some(NodeContentRef::Bytes(bytes)) => Ok(Some(bytes.to_vec())),
        _ => Err(ProtocolNodeError::InvalidContent { tag }),
    }
}

/// Big-endian `u32` byte content of a required child, `width` bytes
/// wide (3 for pre-key ids, 4 for registration ids).
#[doc(hidden)]
#[inline(never)]
pub fn required_child_be_u32(
    node: &NodeRef<'_>,
    tag: &'static str,
    width: usize,
) -> Result<u32, ProtocolNodeError> {
    let child = node
        .get_optional_child(tag)
        .ok_or(ProtocolNodeError::MissingChild { tag })?;
    let bytes = match child.content.as_ref() {
        Some(NodeContentRef::Bytes(bytes)) => bytes,
        _ => return Err(ProtocolNodeError::MissingBytes { tag }),
    };
    if bytes.len() != width {
        return Err(ProtocolNodeError::InvalidLength {
            tag,
            expected: width,
            actual: bytes.len(),
        });
    }
    Ok(bytes
        .iter()
        .fold(0u32, |acc, byte| (acc << 8) | u32::from(*byte)))
}

/// Non-empty byte content of the node itself.
#[doc(hidden)]
pub fn optional_content_bytes(node: &NodeRef<'_>) -> Option<Vec<u8>> {
    match node.content.as_ref() {
        Some(NodeContentRef::Bytes(bytes)) if !bytes.is_empty() => Some(bytes.to_vec()),
        _ => None,
    }
}

/// Required JID attribute of a child node, failing on a present but
/// invalid value as well as a missing one.
#[doc(hidden)]
#[inline(never)]
pub fn required_child_jid_attr(
    node: &NodeRef<'_>,
    attr: &'static str,
) -> Result<Jid, ProtocolNodeError> {
    let mut attrs = node.attrs();
    let jid = attrs.required_jid(attr)?;
    attrs.finish()?;
    Ok(jid)
}
