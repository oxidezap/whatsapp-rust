//! Derive macros for wacore protocol types.
//!
//! This crate provides derive macros for implementing the `ProtocolNode` trait
//! on structs that represent WhatsApp protocol nodes.
//!
//! # Example
//!
//! ```ignore
//! use wacore_derive::{ProtocolNode, WireEnum};
//!
//! /// A query request node.
//! /// Wire format: `<query request="interactive"/>`
//! #[derive(ProtocolNode)]
//! #[protocol(tag = "query")]
//! pub struct QueryRequest {
//!     #[attr(name = "request", default = "interactive")]
//!     pub request_type: String,
//! }
//!
//! /// An enum with string representation.
//! #[derive(WireEnum)]
//! pub enum MemberAddMode {
//!     #[wire = "admin_add"]
//!     AdminAdd,
//!     #[wire = "all_member_add"]
//!     AllMemberAdd,
//! }
//! ```

use proc_macro::TokenStream;
use syn::{DeriveInput, parse_macro_input};

#[cfg(feature = "verify-protobuf")]
mod verify_protobuf;

#[cfg(feature = "verify-protobuf")]
#[doc(hidden)]
#[proc_macro]
pub fn verify_generated_protobuf(input: TokenStream) -> TokenStream {
    verify_protobuf::expand(parse_macro_input!(input))
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derive macro for implementing `ProtocolNode` on structs with attributes.
mod node;
mod node_child_config;
mod node_config;
mod node_emit;
mod node_enum;
mod node_field;
mod node_validate;
mod wire;
mod wire_int;
mod wire_tagged;
mod wire_unit;

/// Derive `ProtocolNode` for a struct or enum, or `ProtocolAttrs` for
/// a flattened attribute group (`#[protocol(attrs, ...)]`).
///
/// Field declaration order is wire order: attributes emit in
/// declaration order, children emit in declaration order, and parsing
/// evaluates fields in declaration order, so error precedence follows
/// the declaration. Every field carries exactly one of `#[attr]`,
/// `#[child]`, or `#[content]`; an unannotated field is an error, not
/// a silently skipped one. When every field can default, a `Default`
/// impl is generated from the declaration (`no_default` opts out).
/// An option the expansion cannot honor for the declared shape is a
/// compile error, never silently dropped: every accepted option
/// either changes the wire behavior or rejects the declaration.
///
/// # Container: `#[protocol(...)]`
///
/// - `tag = "name"` - the XML tag (required except for `attrs` and
///   `transparent`). A unit struct derives an empty node.
/// - `alias = "name"` - also accept this tag when parsing
///   (`<group>`/`<community>`); emission always uses `tag`.
/// - `any_tag` - emit `tag`, parse any tag. With
///   `error = "Infallible"` every field must be a lenient child, so
///   the parse provably cannot fail.
/// - `error = "ParseError"` - custom error type. It implements
///   `ProtocolNodeErrorFactory`, which rebuilds its exact variants
///   from the `ProtocolNodeError` payload (offending value included),
///   plus `From` for each child error type.
/// - `validate = "method"` - call `method(&self) -> Result<(), Error>`
///   on the parsed value. Cross-field rules live in that one named
///   method instead of a hand-written parser.
/// - `empty_children` - always emit a children list, even when no
///   child field produced a node.
/// - `const_attr(name = "...", value = "...", first)` - an attribute
///   always emitted and never parsed; `value_const = "CONST"` emits a
///   named constant so the value cannot drift, and `first` emits it
///   before the field attributes instead of after.
/// - `const_child(name = "...", bytes = [5], after = "field")` - a
///   byte-content child always emitted and never parsed, after the
///   named field's child (or last).
/// - `transparent` - a one-field struct delegating to its field.
/// - `attrs` - derive `ProtocolAttrs`: the struct is a group of
///   attributes flattened onto a parent node.
///
/// Enums derive one variant per child tag
/// (`#[child(name = "...")]` on each variant) or one variant per
/// discriminating attribute (`#[protocol(attr = "...")]`); both or
/// neither discriminator present is an error the factory names.
///
/// # Attributes: `#[attr(name = "...", ...)]`
///
/// - Text by default, built with `Into` (`String`, `CompactString`).
///   `Option<T>` fields are optional; `optional` marks one explicitly.
/// - `jid`, `string_enum` (a `WireEnum` unit-string type), `u64`,
///   `u32`, `i32`, `i64` (parsed as `u64` and narrowed, so overflow
///   carries the value), and `bool` (protocol boolean coercion;
///   `literal_true` accepts only `"true"`) convert the wire text.
/// - `default = "value"` - a missing attribute reads as the default.
///   For optional numeric fields the default covers only a missing
///   attribute, never an unparseable one. `skip_default` omits the
///   attribute when the value equals the default (bool/string-enum).
/// - `strict` - a present but unparseable numeric or boolean value is
///   an error (`InvalidInteger` with the offending value) instead of
///   reading as absent. `lenient` is the opposite for `u32` overflow
///   and unknown string-enum values (which read as the default).
/// - `bounded = "MAX_CONST"` - a `u32` field rejecting values above
///   the bound with `AttributeOverflow` carrying value and maximum.
/// - `alias = "name"` - read this attribute when the primary name is
///   absent; emit only the primary name.
/// - `parse = "path"` / `try_parse = "path"` with `emit = "method"` -
///   a named conversion for a field type with no generic form
///   (`fn(&str) -> T`, or `fn(&str) -> Result<T, E>` with
///   `E: Into<Error>`; emission calls `field.method()`).
/// - `flatten` - an `Option<Box<Group>>` attribute group: present
///   exactly when the group differs from its `Default`.
///
/// # Children: `#[child(name = "tag", ...)]`
///
/// Cardinality is the field type: `Vec<T>` is every child with the
/// tag, `Option<T>` at most one, `T` exactly one. Several fields may
/// share a child tag (a presence flag plus its attributes, a grouped
/// `<description>`): they merge into one emitted child, gated by the
/// presence field when the group has one, and present exactly when
/// some contribution is present otherwise.
///
/// - `text` - `Option<String>` text content. `text_enum` - the text
///   as a string enum, unknown values reading as absent.
///   `text_child = "body"` - text of a grandchild.
/// - `presence` - `bool` flag child. `presence_pair = "first"` - an
///   enum over two presence children (the pair tag and this field's
///   name) implementing `derive_support::PresencePair`; merged with
///   sibling fields on the second tag, it gates that child, and a
///   `requires` naming it gates on the second child.
/// - `attr = "name"` plus the `#[attr]` conversion options - one
///   attribute of the child. An `Option<T>` field reads an absent
///   child as `None`; without `optional`, a present child missing
///   the attribute is an error the factory names from the child tag.
///   A `bool` field with `equals = "value"` is whether the attribute
///   equals that value. `nested = "tag"` with `attr`/`equals` reads
///   a grandchild attribute instead.
/// - `bytes` - byte content in a `ProtocolBytes` field (`Vec<u8>`
///   or a role-typed wrapper, optionally in `Option`), `len = N`
///   to require an exact length, or `be_u32 = 3|4` for a
///   big-endian `u32` id.
/// - `dynamic_tags` - `Vec<String>` tags of the child's children.
///   `requires = "field"` emits the group only when that sibling
///   bool field is true.
/// - `lenient` - skip children that fail to parse (logging under
///   `warn = "target"`), optionally reading them from a
///   `container = "list"` child when present. On an `Option<T>`
///   field a malformed child reads as absent, and `alias = "tag"`
///   accepts a legacy child tag.
/// - `alias = "community", parent_alias = "communities"` - the
///   child tag follows the envelope (`<communities>` carries
///   `<community>` children, `<groups>` carries `<group>`).
/// - `max_len = "MAX_CONST"` - reject more than that many children
///   (after `lenient` skipping, when both are declared).
/// - `with_parse = "path"` / `with_emit = "path"` - a named codec
///   for shapes with no generic form: `parse(&NodeRef) -> Field` and
///   `emit(Field) -> Vec<Node>`.
///
/// # Content: `#[content(bytes)]`
///
/// `Option<T: ProtocolBytes>` byte content of the node itself, present exactly
/// when non-empty. Content and child fields cannot combine.
///
#[proc_macro_derive(ProtocolNode, attributes(protocol, attr, child, content))]
pub fn derive_protocol_node(input: TokenStream) -> TokenStream {
    node::expand(parse_macro_input!(input as DeriveInput)).into()
}

/// Derive macro for wire-tagged enums. See the `wire` module for the three
/// modes (unit-string, tagged, int); the wire value lives exactly once per
/// variant, in its `#[wire = ...]` attribute.
#[proc_macro_derive(WireEnum, attributes(wire, wire_alias, wire_default, wire_fallback))]
pub fn derive_wire_enum(input: TokenStream) -> TokenStream {
    wire::expand(parse_macro_input!(input as DeriveInput)).into()
}

#[cfg(test)]
mod tag_contract_tests;
