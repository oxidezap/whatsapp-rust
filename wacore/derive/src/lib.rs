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
use quote::quote;
use syn::{Data, DeriveInput, Fields, parse_macro_input};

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
///
/// Child fields declare their cardinality in the field type: `Vec<T>` is
/// every child with that tag, `Option<T>` is at most one, and `Option<String>`
/// with `text` is the child's text content. Required single children and
/// duplicate handling stay explicit, because they differ across protocol
/// responses.
///
/// # Attributes
///
/// - `#[protocol(tag = "tagname")]` - Required. Specifies the XML tag name.
/// - `#[attr(name = "attrname")]` - Marks a text field as an XML attribute. The
///   field is built with `Into`, so any type a `Cow<str>` and a `&str` literal
///   convert into works: `String`, or `CompactString` for the short attributes
///   (up to 24 bytes) that would otherwise take a heap allocation each.
/// - `#[attr(name = "attrname", default = "value")]` - Attribute with default value.
///   For optional text fields, a default always yields `Some(default)`.
/// - `#[attr(name = "attrname", jid)]` - Marks a Jid field as a JID attribute (required).
/// - `#[attr(name = "attrname", jid, optional)]` - Marks an `Option<Jid>` field as optional.
/// - `#[attr(name = "attrname", string_enum)]` - Marks a field whose type derives `WireEnum` in unit-string mode (uses `as_str()`/`TryFrom`).
/// - `#[attr(name = "attrname", u64)]` - Marks a u64 numeric attribute.
/// - `#[attr(name = "attrname", u32)]` - Marks a u32 numeric attribute.
/// - `#[attr(name = "attrname", i32)]` - Marks an i32 numeric attribute.
///   Numeric fields can also be `Option<...>` for optional attributes; an
///   optional field reads an unparseable value as absent, and for `u32` an
///   overflowing value is an error unless `lenient` is added. An optional
///   field's default covers only a missing attribute, never an unparseable
///   or (lenient) overflowing one. A required
///   field without a default reads an unparseable value as missing, matching
///   the hand-written parsers this derive replaced; `strict` distinguishes
///   the two (`InvalidInteger`).
///   A required numeric field with `default = "0"` reads the default when the
///   attribute is missing or does not parse, matching the `unwrap_or(0)` reads
///   this crate already had in hand-written parsers. For a `u32` field a value
///   that parses as `u64` but exceeds `u32::MAX` is still an overflow error,
///   not the default. The default only covers a missing attribute or a value
///   that does not parse as `u64` at all.
/// - `#[protocol(tag = "...", error = "ParseError")]` - Use a custom error type.
///   It must implement `ProtocolNodeErrorFactory`, plus `From` for each child
///   error type.
/// - `#[protocol(tag = "...", validate = "method")]` - Call `method` on the
///   parsed value before returning it. The method takes `&self` and returns
///   `Result<(), Error>`. This is where a type keeps validation that depends
///   on more than one field, so the wire mapping stays derived and the rule
///   stays in one named method instead of moving into a hand-written parser.
/// - `#[protocol(tag = "...", no_default)]` - Do not generate the `Default`
///   impl otherwise emitted when every field can default.
/// - `#[protocol(tag = "...", empty_children)]` - Always emit a children list,
///   even when no child field produced a node. Without it, an all-empty child
///   set emits no content, matching a node built without `.children(...)`.
/// - `#[child(name = "tag")]` - Repeated (`Vec<T>`) or optional (`Option<T>`)
///   child nodes parsed through `T`'s `ProtocolNode` implementation.
/// - `#[child(name = "tag", text)]` - Optional text-content child (`Option<String>`).
/// - `#[child(name = "tag", presence)]` - Flag child (`bool`): the field is
///   whether an empty `<tag/>` child is present, and `true` emits one.
///
/// # Example
///
/// ```ignore
/// #[derive(ProtocolNode)]
/// #[protocol(tag = "message")]
/// pub struct MessageStanza {
///     #[attr(name = "from", jid)]
///     pub from: Jid,
///     
///     #[attr(name = "to", jid)]
///     pub to: Jid,
///     
///     #[attr(name = "id")]
///     pub id: String,
///     
///     #[attr(name = "sender_lid", jid, optional)]
///     pub sender_lid: Option<Jid>,
/// }
/// ```
#[proc_macro_derive(ProtocolNode, attributes(protocol, attr, child))]
pub fn derive_protocol_node(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    let name = &input.ident;

    let ProtocolConfig {
        tag,
        error_ty,
        empty_children,
        custom_error,
        validate_method,
        no_default,
    } = match extract_protocol_config(&input.attrs) {
        Ok(Some(config)) => config,
        Ok(None) => {
            return syn::Error::new_spanned(
                &input.ident,
                "ProtocolNode requires #[protocol(tag = \"...\")]",
            )
            .to_compile_error()
            .into();
        }
        Err(e) => return e.to_compile_error().into(),
    };

    let fields = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) => &fields.named,
            Fields::Unit => {
                return generate_empty_impl(
                    name,
                    &tag,
                    &error_ty,
                    empty_children,
                    validate_method.as_ref(),
                    no_default,
                )
                .into();
            }
            _ => {
                return syn::Error::new_spanned(
                    &input.ident,
                    "ProtocolNode only supports named fields or unit structs",
                )
                .to_compile_error()
                .into();
            }
        },
        _ => {
            return syn::Error::new_spanned(
                &input.ident,
                "ProtocolNode can only be derived for structs",
            )
            .to_compile_error()
            .into();
        }
    };

    let mut attr_fields = Vec::with_capacity(fields.len());
    let mut child_fields = Vec::new();
    for field in fields {
        match (extract_attr_info(field), extract_child_info(field)) {
            (Ok(Some(_)), Ok(Some(_))) => {
                return syn::Error::new_spanned(
                    field,
                    "field cannot carry both #[attr(...)] and #[child(...)]",
                )
                .to_compile_error()
                .into();
            }
            (Ok(Some(attr_info)), Ok(None)) => attr_fields.push(attr_info),
            (Ok(None), Ok(Some(child_info))) => child_fields.push(child_info),
            (Ok(None), Ok(None)) => {}
            (Err(e), _) | (_, Err(e)) => return e.to_compile_error().into(),
        }
    }

    let attr_setters: Vec<_> = attr_fields
        .iter()
        .map(|info| {
            let field_ident = &info.field_ident;
            let attr_name = &info.attr_name;
            match (&info.attr_type, info.optional) {
                (AttrType::Jid, true) => quote! {
                    if let Some(jid) = self.#field_ident {
                        builder = builder.attr(#attr_name, jid);
                    }
                },
                (AttrType::StringEnum, true) => quote! {
                    if let Some(ref v) = self.#field_ident {
                        builder = builder.attr(#attr_name, v.as_str());
                    }
                },
                (_, true) => quote! {
                    if let Some(v) = self.#field_ident {
                        builder = builder.attr(#attr_name, v);
                    }
                },
                (AttrType::StringEnum, false) => quote! {
                    builder = builder.attr(#attr_name, self.#field_ident.as_str());
                },
                (_, false) => quote! {
                    builder = builder.attr(#attr_name, self.#field_ident);
                },
            }
        })
        .collect();

    // Helpers return `ProtocolNodeError`; this maps it through the node's
    // factory, which is the one place a custom error records the tag.
    let factory_map = quote! {
        .map_err(|e| <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(#tag, e))?
    };
    let missing_attr = |attr_name: &str| {
        quote! {
            .ok_or_else(|| <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
                #tag,
                ::wacore::protocol::ProtocolNodeError::MissingAttribute { name: #attr_name },
            ))?
        }
    };
    let field_parsers: Vec<_> = attr_fields
        .iter()
        .map(|info| {
            let field_ident = &info.field_ident;
            let attr_name = &info.attr_name;
            let missing = missing_attr(attr_name);
            // A numeric default is validated when the attribute is parsed, so
            // the expansion carries the value itself instead of re-parsing
            // the literal on every node.
            let numeric_default = match (&info.attr_type, info.default.as_deref()) {
                (AttrType::U64 | AttrType::U32, Some(literal)) => {
                    let value: u64 = literal.parse().expect("validated numeric default");
                    Some(quote!(#value))
                }
                (AttrType::I32, Some(literal)) => {
                    let value: i32 = literal.parse().expect("validated numeric default");
                    Some(quote!(#value))
                }
                _ => None,
            };
            match (&info.attr_type, info.optional, &info.default, info.strict, info.lenient) {
                (AttrType::Jid, false, _, _, _) => quote! {
                    #field_ident: node.attrs().optional_jid(#attr_name)#missing
                },
                (AttrType::Jid, true, _, _, _) => quote! {
                    #field_ident: node.attrs().optional_jid(#attr_name)
                },
                (AttrType::String, false, Some(default), _, _) => quote! {
                    #field_ident: node.attrs().optional_string(#attr_name)
                        .map(::core::convert::Into::into)
                        .unwrap_or_else(|| #default.into())
                },
                (AttrType::String, false, None, _, _) => {
                    if custom_error {
                        quote! {
                            #field_ident: node.attrs().optional_string(#attr_name)#missing.into()
                        }
                    } else {
                        quote! {
                            #field_ident: node.attrs().required_string(#attr_name)?.into()
                        }
                    }
                }
                (AttrType::String, true, Some(default), _, _) => quote! {
                    #field_ident: node.attrs().optional_string(#attr_name)
                        .map(::core::convert::Into::into)
                        .or_else(|| Some(#default.into()))
                },
                (AttrType::String, true, None, _, _) => quote! {
                    #field_ident: node.attrs().optional_string(#attr_name)
                        .map(::core::convert::Into::into)
                },
                (AttrType::StringEnum, false, Some(default), _, _) => quote! {
                    #field_ident: ::wacore::protocol::parse_string_enum(
                        node.attrs().optional_string(#attr_name).as_deref().unwrap_or(#default)
                    ).map_err(|e| <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(#tag, ::wacore::protocol::ProtocolNodeError::UnknownWireValue(e)))?
                },
                (AttrType::StringEnum, false, None, _, _) => quote! {
                    #field_ident: ::wacore::protocol::parse_string_enum(
                        &node.attrs().optional_string(#attr_name)#missing
                    ).map_err(|e| <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(#tag, ::wacore::protocol::ProtocolNodeError::UnknownWireValue(e)))?
                },
                (AttrType::StringEnum, true, Some(default), _, _) => quote! {
                    #field_ident: Some(::wacore::protocol::parse_string_enum(
                        node.attrs().optional_string(#attr_name).as_deref().unwrap_or(#default)
                    ).map_err(|e| <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(#tag, ::wacore::protocol::ProtocolNodeError::UnknownWireValue(e)))?)
                },
                (AttrType::StringEnum, true, None, _, _) => quote! {
                    #field_ident: node.attrs().optional_string(#attr_name)
                        .map(|s| ::wacore::protocol::parse_string_enum(&s))
                        .transpose()
                        .map_err(|e| <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(#tag, ::wacore::protocol::ProtocolNodeError::UnknownWireValue(e)))?
                },
                (AttrType::U64, false, Some(_), _, _) => quote! {
                    #field_ident: node.attrs().optional_u64(#attr_name).unwrap_or(#numeric_default)
                },
                (AttrType::U64, false, None, false, _) => quote! {
                    #field_ident: node.attrs().optional_u64(#attr_name)#missing
                },
                (AttrType::U64, false, None, true, _) => quote! {
                    #field_ident: ::wacore::protocol::strict_numeric_attr::<u64>(node, #attr_name)#factory_map
                },
                // The default covers a missing attribute only: a present but
                // unparseable value reads as absent, per the docs above.
                (AttrType::U64, true, Some(_), _, _) => quote! {
                    #field_ident: match node.attrs().optional_string(#attr_name) {
                        None => Some(#numeric_default),
                        Some(s) => s.parse().ok(),
                    }
                },
                (AttrType::U64, true, None, _, _) => quote! {
                    #field_ident: node.attrs().optional_u64(#attr_name)
                },
                (AttrType::U32, false, Some(_), _, _) => quote! {
                    #field_ident: node.attrs().optional_u64(#attr_name)
                        .map(|v| u32::try_from(v))
                        .transpose()
                        .map_err(|_| <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(#tag, ::wacore::protocol::ProtocolNodeError::AttributeOverflow { name: #attr_name }))?
                        .unwrap_or(#numeric_default as u32)
                },
                (AttrType::U32, false, None, false, _) => quote! {
                    #field_ident: node.attrs().optional_u64(#attr_name)
                        .map(|v| u32::try_from(v))
                        .transpose()
                        .map_err(|_| <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(#tag, ::wacore::protocol::ProtocolNodeError::AttributeOverflow { name: #attr_name }))?
                        #missing
                },
                (AttrType::U32, false, None, true, _) => quote! {
                    #field_ident: ::wacore::protocol::strict_numeric_attr::<u32>(node, #attr_name)#factory_map
                },
                (AttrType::U32, true, Some(_), _, true) => quote! {
                    #field_ident: match node.attrs().optional_string(#attr_name) {
                        None => Some(#numeric_default as u32),
                        Some(s) => s.parse().ok(),
                    }
                },
                (AttrType::U32, true, None, _, true) => quote! {
                    #field_ident: ::wacore::protocol::optional_u32_lenient_attr(node, #attr_name)
                },
                (AttrType::U32, true, Some(_), _, false) => quote! {
                    #field_ident: match node.attrs().optional_string(#attr_name) {
                        None => Some(#numeric_default as u32),
                        Some(s) => match s.parse::<u64>() {
                            Ok(v) => Some(u32::try_from(v).map_err(|_| <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(#tag, ::wacore::protocol::ProtocolNodeError::AttributeOverflow { name: #attr_name }))?),
                            Err(_) => None,
                        },
                    }
                },
                (AttrType::U32, true, None, _, false) => quote! {
                    #field_ident: node.attrs().optional_u64(#attr_name)
                        .map(|v| u32::try_from(v))
                        .transpose()
                        .map_err(|_| <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(#tag, ::wacore::protocol::ProtocolNodeError::AttributeOverflow { name: #attr_name }))?
                },
                (AttrType::I32, false, Some(_), _, _) => quote! {
                    #field_ident: node.attrs().optional_string(#attr_name)
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(#numeric_default)
                },
                (AttrType::I32, false, None, false, _) => quote! {
                    #field_ident: node.attrs().optional_string(#attr_name)
                        .and_then(|s| s.parse().ok())
                        #missing
                },
                (AttrType::I32, false, None, true, _) => quote! {
                    #field_ident: ::wacore::protocol::strict_numeric_attr::<i32>(node, #attr_name)#factory_map
                },
                (AttrType::I32, true, Some(_), _, _) => quote! {
                    #field_ident: match node.attrs().optional_string(#attr_name) {
                        None => Some(#numeric_default),
                        Some(s) => s.parse().ok(),
                    }
                },
                (AttrType::I32, true, None, _, _) => quote! {
                    #field_ident: node.attrs().optional_string(#attr_name)
                        .and_then(|s| s.parse().ok())
                },
            }
        })
        .collect();

    let child_setters: Vec<_> = child_fields
        .iter()
        .map(|info| {
            let field_ident = &info.field_ident;
            let child_name = &info.child_name;
            match &info.kind {
                ChildKind::Many(elem_ty) => quote! {
                    children.extend(
                        self.#field_ident
                            .into_iter()
                            .map(<#elem_ty as ::wacore::protocol::ProtocolNode>::into_node),
                    );
                },
                ChildKind::OptionalSingle(elem_ty) => quote! {
                    if let Some(child) = self.#field_ident {
                        children.push(<#elem_ty as ::wacore::protocol::ProtocolNode>::into_node(child));
                    }
                },
                ChildKind::Text => quote! {
                    if let Some(text) = self.#field_ident {
                        children.push(
                            ::wacore_binary::builder::NodeBuilder::new(#child_name)
                                .string_content(text)
                                .build(),
                        );
                    }
                },
                ChildKind::Presence => quote! {
                    if self.#field_ident {
                        children.push(
                            ::wacore_binary::builder::NodeBuilder::new(#child_name).build(),
                        );
                    }
                },
            }
        })
        .collect();

    let child_parsers: Vec<_> = child_fields
        .iter()
        .map(|info| {
            let field_ident = &info.field_ident;
            let child_name = &info.child_name;
            match &info.kind {
                ChildKind::Many(elem_ty) => quote! {
                    #field_ident: node
                        .get_children_by_tag(#child_name)
                        .map(|child| {
                            <#elem_ty as ::wacore::protocol::ProtocolNode>::try_from_node_ref(child)
                                .map_err(::core::convert::Into::into)
                        })
                        .collect::<::core::result::Result<::std::vec::Vec<_>, #error_ty>>()?
                },
                ChildKind::OptionalSingle(elem_ty) => quote! {
                    #field_ident: node
                        .get_optional_child(#child_name)
                        .map(<#elem_ty as ::wacore::protocol::ProtocolNode>::try_from_node_ref)
                        .transpose()
                        .map_err(<#error_ty as ::core::convert::From<<#elem_ty as ::wacore::protocol::ProtocolNode>::Error>>::from)?
                },
                ChildKind::Text => quote! {
                    #field_ident: ::wacore::protocol::optional_child_text(node, #child_name)
                },
                ChildKind::Presence => quote! {
                    #field_ident: node.get_optional_child(#child_name).is_some()
                },
            }
        })
        .collect();

    let children_finish = if empty_children {
        quote! { builder = builder.children(children); }
    } else {
        quote! {
            if !children.is_empty() {
                builder = builder.children(children);
            }
        }
    };

    // Only generate Default impl if all fields have defaults or are optional or have Default impl
    let all_have_defaults = !no_default
        && attr_fields.iter().all(|info| {
            info.default.is_some()
                || info.optional
                || matches!(info.attr_type, AttrType::StringEnum)
        });

    let default_impl = if all_have_defaults {
        let default_fields: Vec<_> = attr_fields
            .iter()
            .map(|info| {
                let field_ident = &info.field_ident;
                let numeric_default = match (&info.attr_type, info.default.as_deref()) {
                    (AttrType::U64, Some(literal)) => {
                        let value: u64 = literal.parse().expect("validated numeric default");
                        Some(quote!(#value))
                    }
                    (AttrType::U32, Some(literal)) => {
                        let value: u32 = literal.parse().expect("validated numeric default");
                        Some(quote!(#value))
                    }
                    (AttrType::I32, Some(literal)) => {
                        let value: i32 = literal.parse().expect("validated numeric default");
                        Some(quote!(#value))
                    }
                    _ => None,
                };
                match (&info.attr_type, info.optional, &info.default) {
                    (AttrType::U64 | AttrType::U32 | AttrType::I32, true, Some(_)) => {
                        quote! { #field_ident: Some(#numeric_default) }
                    }
                    (AttrType::StringEnum, true, Some(default)) => {
                        quote! { #field_ident: Some(::wacore::protocol::parse_string_enum(#default)
                        .expect("invalid default for StringEnum field")) }
                    }
                    (_, true, Some(default)) => quote! { #field_ident: Some(#default.into()) },
                    (_, true, None) => quote! { #field_ident: None },
                    (AttrType::String, false, Some(default)) => {
                        quote! { #field_ident: #default.into() }
                    }
                    (AttrType::StringEnum, false, Some(default)) => {
                        quote! { #field_ident: ::wacore::protocol::parse_string_enum(#default)
                        .expect("invalid default for StringEnum field") }
                    }
                    (AttrType::StringEnum, false, None) => {
                        quote! { #field_ident: ::core::default::Default::default() }
                    }
                    (AttrType::U64 | AttrType::U32 | AttrType::I32, false, Some(_)) => {
                        quote! { #field_ident: #numeric_default }
                    }
                    _ => unreachable!("all_have_defaults check should prevent this branch"),
                }
            })
            .collect();
        let mut default_fields = default_fields;
        default_fields.extend(child_fields.iter().map(|info| {
            let field_ident = &info.field_ident;
            match &info.kind {
                ChildKind::Many(_) => {
                    quote! { #field_ident: ::std::vec::Vec::new() }
                }
                ChildKind::OptionalSingle(_) | ChildKind::Text => {
                    quote! { #field_ident: None }
                }
                ChildKind::Presence => quote! { #field_ident: false },
            }
        }));

        quote! {
            impl ::core::default::Default for #name {
                fn default() -> Self {
                    Self {
                        #(#default_fields),*
                    }
                }
            }
        }
    } else {
        quote! {}
    };

    let into_node_body = if child_fields.is_empty() && !empty_children {
        quote! {
            let mut builder = ::wacore_binary::builder::NodeBuilder::new(#tag);
            #(#attr_setters)*
            builder.build()
        }
    } else {
        quote! {
            let mut builder = ::wacore_binary::builder::NodeBuilder::new(#tag);
            #(#attr_setters)*
            let mut children: ::std::vec::Vec<::wacore_binary::node::Node> =
                ::std::vec::Vec::new();
            #(#child_setters)*
            #children_finish
            builder.build()
        }
    };

    // The struct literal needs a comma between the attribute and child
    // groups when both are present; an empty group expands to nothing.
    let all_field_parsers: Vec<_> = field_parsers.iter().chain(child_parsers.iter()).collect();

    let validate_call = match &validate_method {
        Some(method) => quote! { value.#method()?; },
        None => quote! {},
    };

    let expanded = quote! {
        impl ::wacore::protocol::ProtocolNode for #name {
            type Error = #error_ty;

            fn tag(&self) -> &'static str {
                #tag
            }

            fn into_node(self) -> ::wacore_binary::node::Node {
                #into_node_body
            }

            fn try_from_node_ref(node: &::wacore_binary::node::NodeRef<'_>) -> ::core::result::Result<Self, Self::Error> {
                if node.tag != #tag {
                    return Err(<#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
                        #tag,
                        ::wacore::protocol::unexpected_tag_error(#tag, node.tag.as_ref()),
                    ));
                }
                let value = Self {
                    #(#all_field_parsers),*
                };
                #validate_call
                Ok(value)
            }
        }

        #default_impl
    };

    expanded.into()
}

/// Derive macro for empty protocol nodes (tag only, no attributes).
///
/// # Attributes
///
/// - `#[protocol(tag = "tagname")]` - Required. Specifies the XML tag name.
///
/// # Example
///
/// ```ignore
/// #[derive(EmptyNode)]
/// #[protocol(tag = "participants")]
/// pub struct ParticipantsRequest;
/// ```
#[proc_macro_derive(EmptyNode, attributes(protocol))]
pub fn derive_empty_node(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    let name = &input.ident;

    let tag = match extract_tag(&input.attrs) {
        Ok(Some(tag)) => tag,
        Ok(None) => {
            return syn::Error::new_spanned(
                &input.ident,
                "EmptyNode requires #[protocol(tag = \"...\")]",
            )
            .to_compile_error()
            .into();
        }
        Err(e) => return e.to_compile_error().into(),
    };

    generate_empty_impl(
        name,
        &tag,
        &quote!(::wacore::protocol::ProtocolNodeError),
        false,
        None,
        false,
    )
    .into()
}

fn generate_empty_impl(
    name: &syn::Ident,
    tag: &str,
    error_ty: &proc_macro2::TokenStream,
    empty_children: bool,
    validate_method: Option<&syn::Ident>,
    no_default: bool,
) -> proc_macro2::TokenStream {
    let into_node = if empty_children {
        quote! {
            ::wacore_binary::builder::NodeBuilder::new(#tag)
                .children(::core::iter::empty())
                .build()
        }
    } else {
        quote! {
            ::wacore_binary::builder::NodeBuilder::new(#tag).build()
        }
    };
    let validate_call = match validate_method {
        Some(method) => quote! { value.#method()?; },
        None => quote! {},
    };
    let default_impl = if no_default {
        quote! {}
    } else {
        quote! {
            impl ::core::default::Default for #name {
                fn default() -> Self {
                    Self
                }
            }
        }
    };
    quote! {
        impl ::wacore::protocol::ProtocolNode for #name {
            type Error = #error_ty;

            fn tag(&self) -> &'static str {
                #tag
            }

            fn into_node(self) -> ::wacore_binary::node::Node {
                #into_node
            }

            fn try_from_node_ref(node: &::wacore_binary::node::NodeRef<'_>) -> ::core::result::Result<Self, Self::Error> {
                if node.tag != #tag {
                    return Err(<#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
                        #tag,
                        ::wacore::protocol::unexpected_tag_error(#tag, node.tag.as_ref()),
                    ));
                }
                let value = Self;
                #validate_call
                Ok(value)
            }
        }

        #default_impl
    }
}

enum ChildKind {
    Many(syn::Type),
    OptionalSingle(syn::Type),
    Text,
    Presence,
}

struct ChildFieldInfo {
    field_ident: syn::Ident,
    child_name: String,
    kind: ChildKind,
}

struct ProtocolConfig {
    tag: String,
    error_ty: proc_macro2::TokenStream,
    empty_children: bool,
    custom_error: bool,
    validate_method: Option<syn::Ident>,
    no_default: bool,
}

fn extract_protocol_config(attrs: &[syn::Attribute]) -> Result<Option<ProtocolConfig>, syn::Error> {
    for attr in attrs {
        if attr.path().is_ident("protocol") {
            let mut tag = None;
            let mut error_ty: Option<proc_macro2::TokenStream> = None;
            let mut empty_children = false;
            let mut validate_method: Option<syn::Ident> = None;
            let mut no_default = false;
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("tag") {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    tag = Some(value.value());
                } else if meta.path.is_ident("error") {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    let path: syn::Path = value.parse()?;
                    error_ty = Some(quote!(#path));
                } else if meta.path.is_ident("empty_children") {
                    empty_children = true;
                } else if meta.path.is_ident("no_default") {
                    no_default = true;
                } else if meta.path.is_ident("validate") {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    validate_method = Some(value.parse()?);
                }
                Ok(())
            })?;
            if let Some(tag) = tag {
                let custom_error = error_ty.is_some();
                let error_ty =
                    error_ty.unwrap_or_else(|| quote!(::wacore::protocol::ProtocolNodeError));
                return Ok(Some(ProtocolConfig {
                    tag,
                    error_ty,
                    empty_children,
                    custom_error,
                    validate_method,
                    no_default,
                }));
            }
        }
    }
    Ok(None)
}

fn extract_child_info(field: &syn::Field) -> Result<Option<ChildFieldInfo>, syn::Error> {
    let field_ident = match field.ident.clone() {
        Some(ident) => ident,
        None => return Ok(None),
    };

    for attr in &field.attrs {
        if attr.path().is_ident("child") {
            let mut child_name = None;
            let mut is_text = false;
            let mut is_presence = false;
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("name") {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    child_name = Some(value.value());
                } else if meta.path.is_ident("text") {
                    is_text = true;
                } else if meta.path.is_ident("presence") {
                    is_presence = true;
                }
                Ok(())
            })?;

            let child_name = match child_name {
                Some(name) => name,
                None => {
                    return Err(syn::Error::new_spanned(
                        attr,
                        "missing required `name` in #[child(...)]",
                    ));
                }
            };

            let kind = if is_text {
                if is_option_type(&field.ty) {
                    ChildKind::Text
                } else {
                    return Err(syn::Error::new_spanned(
                        field,
                        "#[child(..., text)] requires an Option<String> field",
                    ));
                }
            } else if is_presence {
                if is_bool_type(&field.ty) {
                    ChildKind::Presence
                } else {
                    return Err(syn::Error::new_spanned(
                        field,
                        "#[child(..., presence)] requires a bool field",
                    ));
                }
            } else if is_vec_type(&field.ty) {
                let elem_ty = inner_generic_type(&field.ty).ok_or_else(|| {
                    syn::Error::new_spanned(
                        field,
                        "#[child(...)] on Vec<T> requires a type argument",
                    )
                })?;
                ChildKind::Many(elem_ty)
            } else if is_option_type(&field.ty) {
                let elem_ty = inner_generic_type(&field.ty).ok_or_else(|| {
                    syn::Error::new_spanned(
                        field,
                        "#[child(...)] on Option<T> requires a type argument",
                    )
                })?;
                ChildKind::OptionalSingle(elem_ty)
            } else {
                return Err(syn::Error::new_spanned(
                    field,
                    "#[child(...)] requires Vec<T>, Option<T>, or Option<String> with text",
                ));
            };

            return Ok(Some(ChildFieldInfo {
                field_ident,
                child_name,
                kind,
            }));
        }
    }
    Ok(None)
}

fn is_bool_type(ty: &syn::Type) -> bool {
    if let syn::Type::Path(type_path) = ty
        && let Some(segment) = type_path.path.segments.last()
    {
        return segment.ident == "bool";
    }
    false
}

/// Check if a type is Vec<T>
fn is_vec_type(ty: &syn::Type) -> bool {
    if let syn::Type::Path(type_path) = ty
        && let Some(segment) = type_path.path.segments.last()
    {
        return segment.ident == "Vec";
    }
    false
}

fn inner_generic_type(ty: &syn::Type) -> Option<syn::Type> {
    if let syn::Type::Path(type_path) = ty
        && let Some(segment) = type_path.path.segments.last()
        && let syn::PathArguments::AngleBracketed(args) = &segment.arguments
        && let Some(syn::GenericArgument::Type(inner)) = args.args.first()
    {
        return Some(inner.clone());
    }
    None
}

enum AttrType {
    String,
    Jid,
    /// A type implementing StringEnum (has `as_str()` and `TryFrom<&str>` or `From<&str>`).
    StringEnum,
    /// A u64 numeric attribute.
    U64,
    /// A u32 numeric attribute.
    U32,
    /// An i32 numeric attribute.
    I32,
}

struct AttrFieldInfo {
    field_ident: syn::Ident,
    attr_name: String,
    attr_type: AttrType,
    optional: bool,
    default: Option<String>,
    strict: bool,
    lenient: bool,
}

fn extract_tag(attrs: &[syn::Attribute]) -> Result<Option<String>, syn::Error> {
    for attr in attrs {
        if attr.path().is_ident("protocol") {
            let mut tag = None;
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("tag") {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    tag = Some(value.value());
                }
                Ok(())
            })?;
            if tag.is_some() {
                return Ok(tag);
            }
        }
    }
    Ok(None)
}

fn extract_attr_info(field: &syn::Field) -> Result<Option<AttrFieldInfo>, syn::Error> {
    let field_ident = match field.ident.clone() {
        Some(ident) => ident,
        None => return Ok(None),
    };

    // Check if field type is Option<T>
    let is_optional = is_option_type(&field.ty);

    for attr in &field.attrs {
        if attr.path().is_ident("attr") {
            let mut attr_name = None;
            let mut default = None;
            let mut is_jid = false;
            let mut is_string_enum = false;
            let mut is_u64 = false;
            let mut is_u32 = false;
            let mut is_i32 = false;
            let mut explicit_optional = false;
            let mut strict = false;
            let mut lenient = false;

            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("name") {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    attr_name = Some(value.value());
                } else if meta.path.is_ident("default") {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    default = Some(value.value());
                } else if meta.path.is_ident("jid") {
                    is_jid = true;
                } else if meta.path.is_ident("string_enum") {
                    is_string_enum = true;
                } else if meta.path.is_ident("u64") {
                    is_u64 = true;
                } else if meta.path.is_ident("u32") {
                    is_u32 = true;
                } else if meta.path.is_ident("i32") {
                    is_i32 = true;
                } else if meta.path.is_ident("optional") {
                    explicit_optional = true;
                } else if meta.path.is_ident("strict") {
                    strict = true;
                } else if meta.path.is_ident("lenient") {
                    lenient = true;
                }
                Ok(())
            })?;

            match attr_name {
                Some(name) => {
                    let attr_type = if is_jid {
                        AttrType::Jid
                    } else if is_string_enum {
                        AttrType::StringEnum
                    } else if is_u64 {
                        AttrType::U64
                    } else if is_u32 {
                        AttrType::U32
                    } else if is_i32 {
                        AttrType::I32
                    } else {
                        AttrType::String
                    };

                    // The expansion carries a numeric default as a literal, so
                    // reject one that cannot parse here, at the attribute.
                    if let Some(literal) = &default {
                        let (valid, type_name) = match &attr_type {
                            AttrType::U64 => (literal.parse::<u64>().is_ok(), "u64"),
                            AttrType::U32 => (literal.parse::<u32>().is_ok(), "u32"),
                            AttrType::I32 => (literal.parse::<i32>().is_ok(), "i32"),
                            _ => (true, ""),
                        };
                        if !valid {
                            return Err(syn::Error::new_spanned(
                                attr,
                                format!("default `{literal}` is not a valid {type_name}"),
                            ));
                        }
                    }

                    // Determine if optional: either explicit marker or Option<T> type
                    let optional = explicit_optional || is_optional;

                    return Ok(Some(AttrFieldInfo {
                        field_ident,
                        attr_name: name,
                        attr_type,
                        optional,
                        default,
                        strict,
                        lenient,
                    }));
                }
                None => {
                    return Err(syn::Error::new_spanned(
                        attr,
                        "missing required `name` in #[attr(...)]",
                    ));
                }
            }
        }
    }
    Ok(None)
}

/// Check if a type is Option<T>
fn is_option_type(ty: &syn::Type) -> bool {
    if let syn::Type::Path(type_path) = ty
        && let Some(segment) = type_path.path.segments.last()
    {
        return segment.ident == "Option";
    }
    false
}

// =====================================================================
// WireEnum — the unified replacement for StringEnum + manual impl Serialize
// for tagged-with-payload and int-discriminated enums.
//
// Modes, inferred from attributes:
//
//   1. unit-string  (default when no #[wire(tag=...)] and no #[wire(kind="int")])
//      Every variant is a unit (or a single #[wire_fallback] tuple with String).
//      Emits: as_str, TryFrom<&str>/From<&str>, Default, Display, Serialize,
//             Deserialize, ParseStringEnum. Drop-in replacement for StringEnum.
//
//   2. tagged       (enum has #[wire(tag = "type")])
//      Variants carry payload (named fields or unit). One #[wire = "..."] per
//      variant; optional #[wire_alias = "..."] adds parser-side aliases;
//      #[wire(skip)] on a field excludes it from JSON; #[wire_fallback] with
//      { tag: String } catches unknown tags.
//      Emits: wire_tag(), impl Serialize (SerializeStruct), and a sibling
//             <Name>Tag unit enum (unit-string WireEnum) for parser dispatch.
//      Adding `content = "data"` selects Serde's adjacent representation,
//      supports tuple payloads, and emits both Serialize and Deserialize.
//
//   3. int          (enum has #[wire(kind = "int")])
//      Unit variants + optional #[wire_fallback] tuple with i32. Each variant
//      has #[wire = NUM].
//      Emits: code(), Serialize (as i32), Deserialize (from i32), and either
//             From<i32> with a fallback or strict TryFrom<i32> without one.
//
// The wire string/number lives exactly once per variant, in the #[wire = ...]
// attribute. Everything else is derived.
// =====================================================================

#[proc_macro_derive(WireEnum, attributes(wire, wire_alias, wire_default, wire_fallback))]
pub fn derive_wire_enum(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    let variants = match &input.data {
        Data::Enum(e) => e.variants.clone(),
        _ => {
            return syn::Error::new_spanned(&input.ident, "WireEnum can only be derived for enums")
                .to_compile_error()
                .into();
        }
    };

    let cfg = match parse_enum_level_wire(&input.attrs) {
        Ok(c) => c,
        Err(e) => return e.to_compile_error().into(),
    };

    match cfg.kind {
        WireKind::IntTagged => expand_wire_enum_int(&input.ident, &variants).into(),
        WireKind::StringTagged {
            discriminator,
            content,
        } => expand_wire_enum_tagged(&input, &variants, &discriminator, content.as_deref()).into(),
        WireKind::UnitString => expand_wire_enum_unit(&input.ident, &variants).into(),
    }
}

// ----- enum-level config -----

enum WireKind {
    UnitString,
    StringTagged {
        discriminator: String,
        content: Option<String>,
    },
    IntTagged,
}

struct WireEnumCfg {
    kind: WireKind,
}

fn parse_enum_level_wire(attrs: &[syn::Attribute]) -> syn::Result<WireEnumCfg> {
    let mut tag_field: Option<String> = None;
    let mut content_field: Option<String> = None;
    let mut kind_is_int = false;

    for attr in attrs {
        if !attr.path().is_ident("wire") {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("tag") {
                let lit: syn::LitStr = meta.value()?.parse()?;
                tag_field = Some(lit.value());
            } else if meta.path.is_ident("content") {
                let lit: syn::LitStr = meta.value()?.parse()?;
                content_field = Some(lit.value());
            } else if meta.path.is_ident("kind") {
                let lit: syn::LitStr = meta.value()?.parse()?;
                match lit.value().as_str() {
                    "int" => kind_is_int = true,
                    "string" => kind_is_int = false,
                    other => {
                        return Err(meta.error(format!(
                            "unknown wire kind {other:?}; expected \"string\" or \"int\""
                        )));
                    }
                }
            } else {
                return Err(meta.error("unknown attribute inside #[wire(...)]"));
            }
            Ok(())
        })?;
    }

    let kind = if kind_is_int {
        if tag_field.is_some() || content_field.is_some() {
            return Err(syn::Error::new_spanned(
                &attrs[0],
                "#[wire(kind = \"int\")] is incompatible with tagged string fields",
            ));
        }
        WireKind::IntTagged
    } else if let Some(discriminator) = tag_field {
        WireKind::StringTagged {
            discriminator,
            content: content_field,
        }
    } else if content_field.is_some() {
        return Err(syn::Error::new_spanned(
            &attrs[0],
            "#[wire(content = \"...\")] requires #[wire(tag = \"...\")]",
        ));
    } else {
        WireKind::UnitString
    };

    Ok(WireEnumCfg { kind })
}

// ----- variant-level helpers -----

enum VariantWire {
    Str(String),
    Int(i32),
}

struct VariantInfo {
    ident: syn::Ident,
    fields: Fields,
    wire: Option<VariantWire>,
    aliases: Vec<String>,
    is_default: bool,
    is_fallback: bool,
}

fn read_variant(v: &syn::Variant) -> syn::Result<VariantInfo> {
    let mut wire: Option<VariantWire> = None;
    let mut aliases: Vec<String> = Vec::new();
    let mut is_default = false;
    let mut is_fallback = false;

    for attr in &v.attrs {
        if attr.path().is_ident("wire_default") {
            is_default = true;
        } else if attr.path().is_ident("wire_fallback") {
            is_fallback = true;
        } else if attr.path().is_ident("wire_alias") {
            if let syn::Meta::NameValue(nv) = &attr.meta
                && let syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(s),
                    ..
                }) = &nv.value
            {
                aliases.push(s.value());
            } else {
                return Err(syn::Error::new_spanned(
                    attr,
                    "expected #[wire_alias = \"...\"] with a string literal",
                ));
            }
        } else if attr.path().is_ident("wire") {
            // Variant-level #[wire = "..."] or #[wire = 101]
            if let syn::Meta::NameValue(nv) = &attr.meta {
                match &nv.value {
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(s),
                        ..
                    }) => wire = Some(VariantWire::Str(s.value())),
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Int(n),
                        ..
                    }) => {
                        // Reject out-of-range literals at macro parse time rather
                        // than silently wrapping with `as i32`.
                        let parsed: i32 = n.base10_parse().map_err(|_| {
                            syn::Error::new_spanned(
                                n,
                                format!(
                                    "#[wire = {}] does not fit in i32 ({}..={})",
                                    n,
                                    i32::MIN,
                                    i32::MAX
                                ),
                            )
                        })?;
                        wire = Some(VariantWire::Int(parsed));
                    }
                    _ => {
                        return Err(syn::Error::new_spanned(
                            &nv.value,
                            "#[wire = ...] expects a string or integer literal",
                        ));
                    }
                }
            }
        }
    }

    Ok(VariantInfo {
        ident: v.ident.clone(),
        fields: v.fields.clone(),
        wire,
        aliases,
        is_default,
        is_fallback,
    })
}

fn field_has_wire_skip(attrs: &[syn::Attribute]) -> bool {
    for attr in attrs {
        if !attr.path().is_ident("wire") {
            continue;
        }
        let mut found_skip = false;
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("skip") {
                found_skip = true;
            }
            Ok(())
        });
        if found_skip {
            return true;
        }
    }
    false
}

// ================== unit-string mode ==================

fn expand_wire_enum_unit(
    name: &syn::Ident,
    variants: &syn::punctuated::Punctuated<syn::Variant, syn::Token![,]>,
) -> proc_macro2::TokenStream {
    let mut infos = Vec::with_capacity(variants.len());
    for v in variants {
        match read_variant(v) {
            Ok(info) => infos.push(info),
            Err(e) => return e.to_compile_error(),
        }
    }

    let mut seen: std::collections::HashMap<String, syn::Ident> = Default::default();
    let mut fallback: Option<&VariantInfo> = None;
    let mut default_variant: Option<&VariantInfo> = None;

    for info in &infos {
        if info.is_fallback {
            if fallback.is_some() {
                return syn::Error::new_spanned(
                    &info.ident,
                    "only one #[wire_fallback] variant is allowed",
                )
                .to_compile_error();
            }
            match &info.fields {
                Fields::Unnamed(fields) if fields.unnamed.len() == 1 => {}
                _ => {
                    return syn::Error::new_spanned(
                        &info.ident,
                        "#[wire_fallback] on a unit-string enum requires VariantName(String)",
                    )
                    .to_compile_error();
                }
            }
            if info.wire.is_some() {
                return syn::Error::new_spanned(
                    &info.ident,
                    "#[wire_fallback] variant must not carry #[wire = \"...\"]",
                )
                .to_compile_error();
            }
            fallback = Some(info);
            if info.is_default {
                default_variant = Some(info);
            }
            continue;
        }
        if !matches!(info.fields, Fields::Unit) {
            return syn::Error::new_spanned(
                &info.ident,
                "unit-string WireEnum only supports unit variants (use #[wire_fallback] for a catch-all)",
            )
            .to_compile_error();
        }
        let Some(VariantWire::Str(s)) = &info.wire else {
            return syn::Error::new_spanned(&info.ident, "variant needs #[wire = \"...\"]")
                .to_compile_error();
        };
        if let Some(prev) = seen.insert(s.clone(), info.ident.clone()) {
            return syn::Error::new_spanned(
                &info.ident,
                format!("duplicate #[wire = \"{s}\"]; already used by {prev}"),
            )
            .to_compile_error();
        }
        if info.is_default {
            if default_variant.is_some() {
                return syn::Error::new_spanned(&info.ident, "only one #[wire_default] is allowed")
                    .to_compile_error();
            }
            default_variant = Some(info);
        }
        for alias in &info.aliases {
            if let Some(prev) = seen.insert(alias.clone(), info.ident.clone()) {
                return syn::Error::new_spanned(
                    &info.ident,
                    format!(
                        "#[wire_alias = \"{alias}\"] collides with existing wire tag from variant {prev}"
                    ),
                )
                .to_compile_error();
            }
        }
    }

    let first_known: Option<&VariantInfo> = infos.iter().find(|i| !i.is_fallback);
    let default_info = match (default_variant, first_known, fallback) {
        (Some(d), _, _) => d,
        (None, Some(f), _) => f,
        (None, None, Some(fb)) => fb,
        (None, None, None) => {
            return syn::Error::new_spanned(name, "WireEnum cannot be derived for empty enums")
                .to_compile_error();
        }
    };
    let default_ident = &default_info.ident;
    let default_ctor = if default_info.is_fallback {
        quote! { #name::#default_ident(::std::string::String::new()) }
    } else {
        quote! { #name::#default_ident }
    };

    let known: Vec<(&syn::Ident, &String)> = infos
        .iter()
        .filter(|i| !i.is_fallback)
        .map(|i| {
            let VariantWire::Str(s) = i.wire.as_ref().unwrap() else {
                unreachable!()
            };
            (&i.ident, s)
        })
        .collect();

    // `as_str()` always returns the PRIMARY tag — aliases are parser-only and
    // must never surface in serialization.
    let as_str_arms: Vec<_> = known
        .iter()
        .map(|(id, s)| quote! { #name::#id => #s })
        .collect();

    // For parsing, include primary + each alias; all map to the same variant.
    let try_from_arms: Vec<proc_macro2::TokenStream> = infos
        .iter()
        .filter(|i| !i.is_fallback)
        .flat_map(|i| {
            let id = &i.ident;
            let VariantWire::Str(primary) = i.wire.as_ref().unwrap() else {
                unreachable!()
            };
            std::iter::once(primary.clone())
                .chain(i.aliases.iter().cloned())
                .map(move |s| quote! { #s => ::core::result::Result::Ok(#name::#id) })
        })
        .collect();

    let from_arms: Vec<proc_macro2::TokenStream> = infos
        .iter()
        .filter(|i| !i.is_fallback)
        .flat_map(|i| {
            let id = &i.ident;
            let VariantWire::Str(primary) = i.wire.as_ref().unwrap() else {
                unreachable!()
            };
            std::iter::once(primary.clone())
                .chain(i.aliases.iter().cloned())
                .map(move |s| quote! { #s => #name::#id })
        })
        .collect();

    let as_str_return_ty;
    let as_str_block;
    let conversion_impls;

    if let Some(fb) = fallback {
        let fb_ident = &fb.ident;
        as_str_return_ty = quote! { &str };
        as_str_block = quote! {
            match self {
                #(#as_str_arms,)*
                #name::#fb_ident(s) => s.as_str(),
            }
        };
        conversion_impls = quote! {
            impl ::core::convert::From<&str> for #name {
                fn from(value: &str) -> Self {
                    match value {
                        #(#from_arms,)*
                        other => #name::#fb_ident(other.to_string()),
                    }
                }
            }

            impl ::wacore::protocol::ParseStringEnum for #name {
                fn parse_from_str(s: &str) -> ::core::result::Result<Self, ::wacore::protocol::UnknownWireValue> {
                    ::core::result::Result::Ok(::core::convert::From::from(s))
                }
            }
        };
    } else {
        as_str_return_ty = quote! { &'static str };
        as_str_block = quote! {
            match self {
                #(#as_str_arms),*
            }
        };
        conversion_impls = quote! {
            impl ::core::convert::TryFrom<&str> for #name {
                type Error = ::wacore::protocol::UnknownWireValue;
                fn try_from(value: &str) -> ::core::result::Result<Self, Self::Error> {
                    match value {
                        #(#try_from_arms),*,
                        _ => ::core::result::Result::Err(
                            ::wacore::protocol::UnknownWireValue::new(stringify!(#name), value)
                        ),
                    }
                }
            }

            impl ::wacore::protocol::ParseStringEnum for #name {
                fn parse_from_str(s: &str) -> ::core::result::Result<Self, ::wacore::protocol::UnknownWireValue> {
                    ::core::convert::TryFrom::try_from(s)
                }
            }
        };
    }

    let deserialize_impl = if let Some(fb) = fallback {
        let fb_ident = &fb.ident;
        quote! {
            impl<'de> ::serde::Deserialize<'de> for #name {
                fn deserialize<D: ::serde::Deserializer<'de>>(
                    deserializer: D,
                ) -> ::core::result::Result<Self, D::Error> {
                    struct WireEnumVisitor;

                    impl<'de> ::serde::de::Visitor<'de> for WireEnumVisitor {
                        type Value = #name;

                        fn expecting(
                            &self,
                            formatter: &mut ::core::fmt::Formatter<'_>,
                        ) -> ::core::fmt::Result {
                            formatter.write_str("a wire enum string")
                        }

                        fn visit_str<E>(
                            self,
                            value: &str,
                        ) -> ::core::result::Result<Self::Value, E>
                        where
                            E: ::serde::de::Error,
                        {
                            ::core::result::Result::Ok(
                                <#name as ::core::convert::From<&str>>::from(value),
                            )
                        }

                        fn visit_string<E>(
                            self,
                            value: ::std::string::String,
                        ) -> ::core::result::Result<Self::Value, E>
                        where
                            E: ::serde::de::Error,
                        {
                            ::core::result::Result::Ok(match value.as_str() {
                                #(#from_arms,)*
                                _ => #name::#fb_ident(value),
                            })
                        }
                    }

                    deserializer.deserialize_str(WireEnumVisitor)
                }
            }
        }
    } else {
        quote! {
            impl<'de> ::serde::Deserialize<'de> for #name {
                fn deserialize<D: ::serde::Deserializer<'de>>(
                    deserializer: D,
                ) -> ::core::result::Result<Self, D::Error> {
                    struct WireEnumVisitor;

                    impl<'de> ::serde::de::Visitor<'de> for WireEnumVisitor {
                        type Value = #name;

                        fn expecting(
                            &self,
                            formatter: &mut ::core::fmt::Formatter<'_>,
                        ) -> ::core::fmt::Result {
                            formatter.write_str("a known wire enum string")
                        }

                        fn visit_str<E>(
                            self,
                            value: &str,
                        ) -> ::core::result::Result<Self::Value, E>
                        where
                            E: ::serde::de::Error,
                        {
                            <#name as ::core::convert::TryFrom<&str>>::try_from(value)
                                .map_err(E::custom)
                        }
                    }

                    deserializer.deserialize_str(WireEnumVisitor)
                }
            }
        }
    };

    quote! {
        impl #name {
            /// Wire string for this variant (single source of truth).
            pub fn as_str(&self) -> #as_str_return_ty {
                #as_str_block
            }
        }

        impl ::core::fmt::Display for #name {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        #conversion_impls

        impl ::core::default::Default for #name {
            fn default() -> Self {
                #default_ctor
            }
        }

        impl ::serde::Serialize for #name {
            fn serialize<S: ::serde::Serializer>(
                &self,
                serializer: S,
            ) -> ::core::result::Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        #deserialize_impl
    }
}

// ================== int mode ==================

fn expand_wire_enum_int(
    name: &syn::Ident,
    variants: &syn::punctuated::Punctuated<syn::Variant, syn::Token![,]>,
) -> proc_macro2::TokenStream {
    let mut infos = Vec::with_capacity(variants.len());
    for v in variants {
        match read_variant(v) {
            Ok(info) => infos.push(info),
            Err(e) => return e.to_compile_error(),
        }
    }

    let mut fallback: Option<&VariantInfo> = None;
    let mut seen: std::collections::HashMap<i32, syn::Ident> = Default::default();

    for info in &infos {
        if info.is_fallback {
            if fallback.is_some() {
                return syn::Error::new_spanned(
                    &info.ident,
                    "only one #[wire_fallback] is allowed",
                )
                .to_compile_error();
            }
            match &info.fields {
                Fields::Unnamed(fields) if fields.unnamed.len() == 1 => {}
                _ => {
                    return syn::Error::new_spanned(
                        &info.ident,
                        "#[wire_fallback] in int mode requires VariantName(i32)",
                    )
                    .to_compile_error();
                }
            }
            fallback = Some(info);
            continue;
        }
        if !matches!(info.fields, Fields::Unit) {
            return syn::Error::new_spanned(
                &info.ident,
                "int-mode WireEnum variants must be unit variants (except the #[wire_fallback])",
            )
            .to_compile_error();
        }
        let Some(VariantWire::Int(n)) = &info.wire else {
            return syn::Error::new_spanned(&info.ident, "variant needs #[wire = NUMBER]")
                .to_compile_error();
        };
        if let Some(prev) = seen.insert(*n, info.ident.clone()) {
            return syn::Error::new_spanned(
                &info.ident,
                format!("duplicate #[wire = {n}]; already used by {prev}"),
            )
            .to_compile_error();
        }
    }

    let code_arms: Vec<_> = infos
        .iter()
        .filter(|i| !i.is_fallback)
        .map(|i| {
            let id = &i.ident;
            let Some(VariantWire::Int(n)) = i.wire.as_ref() else {
                unreachable!()
            };
            let lit = proc_macro2::Literal::i32_suffixed(*n);
            quote! { #name::#id => #lit }
        })
        .collect();

    let from_arms: Vec<_> = infos
        .iter()
        .filter(|i| !i.is_fallback)
        .map(|i| {
            let id = &i.ident;
            let Some(VariantWire::Int(n)) = i.wire.as_ref() else {
                unreachable!()
            };
            let lit = proc_macro2::Literal::i32_suffixed(*n);
            quote! { #lit => #name::#id }
        })
        .collect();

    let strict_from_arms: Vec<_> = infos
        .iter()
        .filter(|i| !i.is_fallback)
        .map(|i| {
            let id = &i.ident;
            let Some(VariantWire::Int(n)) = i.wire.as_ref() else {
                unreachable!()
            };
            let lit = proc_macro2::Literal::i32_suffixed(*n);
            quote! { #lit => ::core::result::Result::Ok(#name::#id) }
        })
        .collect();

    let conversion = if let Some(fallback) = fallback {
        let fallback_ident = &fallback.ident;
        quote! {
            impl ::core::convert::From<i32> for #name {
                fn from(code: i32) -> Self {
                    match code {
                        #(#from_arms,)*
                        other => #name::#fallback_ident(other),
                    }
                }
            }
        }
    } else {
        quote! {
            impl ::core::convert::TryFrom<i32> for #name {
                type Error = i32;

                fn try_from(code: i32) -> ::core::result::Result<Self, Self::Error> {
                    match code {
                        #(#strict_from_arms,)*
                        other => ::core::result::Result::Err(other),
                    }
                }
            }
        }
    };

    let fallback_code_arm = fallback.map(|fallback| {
        let fallback_ident = &fallback.ident;
        quote! { #name::#fallback_ident(n) => *n, }
    });

    let deserialize = if fallback.is_some() {
        quote! {
            ::core::result::Result::Ok(<Self as ::core::convert::From<i32>>::from(n))
        }
    } else {
        quote! {
            <Self as ::core::convert::TryFrom<i32>>::try_from(n).map_err(|unknown| {
                <D::Error as ::serde::de::Error>::custom(::core::format_args!(
                    "unknown numeric wire code {unknown} for {}",
                    ::core::stringify!(#name),
                ))
            })
        }
    };

    quote! {
        impl #name {
            /// Numeric wire code for this variant (single source of truth).
            pub fn code(&self) -> i32 {
                match self {
                    #(#code_arms,)*
                    #fallback_code_arm
                }
            }
        }

        #conversion

        impl ::serde::Serialize for #name {
            fn serialize<S: ::serde::Serializer>(
                &self,
                serializer: S,
            ) -> ::core::result::Result<S::Ok, S::Error> {
                serializer.serialize_i32(self.code())
            }
        }

        impl<'de> ::serde::Deserialize<'de> for #name {
            fn deserialize<D: ::serde::Deserializer<'de>>(
                deserializer: D,
            ) -> ::core::result::Result<Self, D::Error> {
                let n = <i32 as ::serde::Deserialize>::deserialize(deserializer)?;
                #deserialize
            }
        }
    }
}

// ================== tagged mode ==================

fn expand_wire_enum_tagged(
    input: &DeriveInput,
    variants: &syn::punctuated::Punctuated<syn::Variant, syn::Token![,]>,
    discriminator: &str,
    content: Option<&str>,
) -> proc_macro2::TokenStream {
    let name = &input.ident;
    let visibility = &input.vis;
    let non_exhaustive = input
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("non_exhaustive"));
    let mut infos = Vec::with_capacity(variants.len());
    for v in variants {
        match read_variant(v) {
            Ok(info) => infos.push(info),
            Err(e) => return e.to_compile_error(),
        }
    }

    let mut seen: std::collections::HashMap<String, syn::Ident> = Default::default();
    let mut fallback: Option<&VariantInfo> = None;

    for info in &infos {
        if info.is_fallback {
            if fallback.is_some() {
                return syn::Error::new_spanned(
                    &info.ident,
                    "only one #[wire_fallback] is allowed",
                )
                .to_compile_error();
            }
            // Must be { tag: String }
            let ok = matches!(
                &info.fields,
                Fields::Named(n)
                    if n.named.len() == 1
                        && n.named
                            .first()
                            .unwrap()
                            .ident
                            .as_ref()
                            .map(|i| i == "tag")
                            .unwrap_or(false)
            );
            if !ok {
                return syn::Error::new_spanned(
                    &info.ident,
                    "tagged #[wire_fallback] must have exactly { tag: String }",
                )
                .to_compile_error();
            }
            if info.wire.is_some() {
                return syn::Error::new_spanned(
                    &info.ident,
                    "#[wire_fallback] variant must not have #[wire = \"...\"]",
                )
                .to_compile_error();
            }
            fallback = Some(info);
            continue;
        }
        let Some(VariantWire::Str(s)) = &info.wire else {
            return syn::Error::new_spanned(&info.ident, "variant needs #[wire = \"...\"]")
                .to_compile_error();
        };
        if let Some(prev) = seen.insert(s.clone(), info.ident.clone()) {
            return syn::Error::new_spanned(
                &info.ident,
                format!("duplicate #[wire = \"{s}\"]; already used by {prev}"),
            )
            .to_compile_error();
        }
        for alias in &info.aliases {
            if let Some(prev) = seen.insert(alias.clone(), info.ident.clone()) {
                return syn::Error::new_spanned(
                    &info.ident,
                    format!(
                        "#[wire_alias = \"{alias}\"] collides with wire tag from variant {prev}"
                    ),
                )
                .to_compile_error();
            }
        }
    }

    if content.is_some() {
        if let Some(info) = fallback {
            return syn::Error::new_spanned(
                &info.ident,
                "adjacently tagged WireEnum does not support #[wire_fallback]",
            )
            .to_compile_error();
        }
        for info in &infos {
            let fields = match &info.fields {
                Fields::Named(fields) => &fields.named,
                Fields::Unnamed(fields) => &fields.unnamed,
                Fields::Unit => continue,
            };
            if let Some(field) = fields
                .iter()
                .find(|field| field_has_wire_skip(&field.attrs))
            {
                return syn::Error::new_spanned(
                    field,
                    "adjacently tagged WireEnum does not support #[wire(skip)]",
                )
                .to_compile_error();
            }
        }
    }

    // --- wire_tag(&self) -> &str ---

    let wire_tag_arms: Vec<_> = infos
        .iter()
        .map(|info| {
            let id = &info.ident;
            if info.is_fallback {
                // { tag: String } — return borrowed from the field
                quote! { #name::#id { tag } => tag.as_str() }
            } else {
                let VariantWire::Str(s) = info.wire.as_ref().unwrap() else {
                    unreachable!()
                };
                match &info.fields {
                    Fields::Unit => quote! { #name::#id => #s },
                    Fields::Named(_) => quote! { #name::#id { .. } => #s },
                    Fields::Unnamed(_) => quote! { #name::#id(..) => #s },
                }
            }
        })
        .collect();
    let wire_tag_return = if fallback.is_some() {
        quote! { &str }
    } else {
        quote! { &'static str }
    };

    // --- Serde implementation ---

    let discriminator_lit = discriminator;
    let serde_impl = if let Some(content_lit) = content {
        let borrowed_ident = quote::format_ident!("__{}WireBorrowed", name);
        let owned_ident = quote::format_ident!("__{}WireOwned", name);

        let borrowed_variants: Vec<_> = infos
            .iter()
            .map(|info| {
                let id = &info.ident;
                let VariantWire::Str(primary) = info.wire.as_ref().unwrap() else {
                    unreachable!()
                };
                let aliases = info
                    .aliases
                    .iter()
                    .map(|alias| quote! { #[serde(alias = #alias)] });
                let fields = match &info.fields {
                    Fields::Unit => quote! {},
                    Fields::Named(fields) => {
                        let declarations = fields.named.iter().map(|field| {
                            let field_id = field.ident.as_ref().unwrap();
                            let ty = &field.ty;
                            quote! { #field_id: &'__wire #ty }
                        });
                        quote! { { #(#declarations),* } }
                    }
                    Fields::Unnamed(fields) => {
                        let declarations = fields.unnamed.iter().map(|field| {
                            let ty = &field.ty;
                            quote! { &'__wire #ty }
                        });
                        quote! { ( #(#declarations),* ) }
                    }
                };
                quote! {
                    #[serde(rename = #primary)]
                    #(#aliases)*
                    #id #fields
                }
            })
            .collect();

        let owned_variants: Vec<_> = infos
            .iter()
            .map(|info| {
                let id = &info.ident;
                let VariantWire::Str(primary) = info.wire.as_ref().unwrap() else {
                    unreachable!()
                };
                let aliases = info
                    .aliases
                    .iter()
                    .map(|alias| quote! { #[serde(alias = #alias)] });
                let fields = match &info.fields {
                    Fields::Unit => quote! {},
                    Fields::Named(fields) => {
                        let declarations = fields.named.iter().map(|field| {
                            let field_id = field.ident.as_ref().unwrap();
                            let ty = &field.ty;
                            quote! { #field_id: #ty }
                        });
                        quote! { { #(#declarations),* } }
                    }
                    Fields::Unnamed(fields) => {
                        let declarations = fields.unnamed.iter().map(|field| {
                            let ty = &field.ty;
                            quote! { #ty }
                        });
                        quote! { ( #(#declarations),* ) }
                    }
                };
                quote! {
                    #[serde(rename = #primary)]
                    #(#aliases)*
                    #id #fields
                }
            })
            .collect();

        let borrow_arms: Vec<_> = infos
            .iter()
            .map(|info| {
                let id = &info.ident;
                match &info.fields {
                    Fields::Unit => {
                        quote! { #name::#id => #borrowed_ident::#id }
                    }
                    Fields::Named(fields) => {
                        let bindings = fields
                            .named
                            .iter()
                            .map(|field| field.ident.as_ref().unwrap());
                        let values = bindings.clone();
                        quote! {
                            #name::#id { #(#bindings),* } =>
                                #borrowed_ident::#id { #(#values),* }
                        }
                    }
                    Fields::Unnamed(fields) => {
                        let bindings: Vec<_> = (0..fields.unnamed.len())
                            .map(|index| quote::format_ident!("__field_{index}"))
                            .collect();
                        let values = &bindings;
                        quote! {
                            #name::#id(#(#bindings),*) =>
                                #borrowed_ident::#id(#(#values),*)
                        }
                    }
                }
            })
            .collect();

        let own_arms: Vec<_> = infos
            .iter()
            .map(|info| {
                let id = &info.ident;
                match &info.fields {
                    Fields::Unit => quote! { #owned_ident::#id => #name::#id },
                    Fields::Named(fields) => {
                        let bindings = fields
                            .named
                            .iter()
                            .map(|field| field.ident.as_ref().unwrap());
                        let values = bindings.clone();
                        quote! {
                            #owned_ident::#id { #(#bindings),* } =>
                                #name::#id { #(#values),* }
                        }
                    }
                    Fields::Unnamed(fields) => {
                        let bindings: Vec<_> = (0..fields.unnamed.len())
                            .map(|index| quote::format_ident!("__field_{index}"))
                            .collect();
                        let values = &bindings;
                        quote! {
                            #owned_ident::#id(#(#bindings),*) =>
                                #name::#id(#(#values),*)
                        }
                    }
                }
            })
            .collect();

        quote! {
            #[doc(hidden)]
            #[derive(::serde::Serialize)]
            #[serde(tag = #discriminator_lit, content = #content_lit)]
            enum #borrowed_ident<'__wire> {
                #(#borrowed_variants),*
            }

            #[doc(hidden)]
            #[derive(::serde::Deserialize)]
            #[serde(tag = #discriminator_lit, content = #content_lit)]
            enum #owned_ident {
                #(#owned_variants),*
            }

            impl ::serde::Serialize for #name {
                fn serialize<S: ::serde::Serializer>(
                    &self,
                    serializer: S,
                ) -> ::core::result::Result<S::Ok, S::Error> {
                    let value = match self {
                        #(#borrow_arms),*
                    };
                    ::serde::Serialize::serialize(&value, serializer)
                }
            }

            impl<'de> ::serde::Deserialize<'de> for #name {
                fn deserialize<D: ::serde::Deserializer<'de>>(
                    deserializer: D,
                ) -> ::core::result::Result<Self, D::Error> {
                    let value = <#owned_ident as ::serde::Deserialize>::deserialize(deserializer)?;
                    ::core::result::Result::Ok(match value {
                        #(#own_arms),*
                    })
                }
            }
        }
    } else {
        let struct_name_lit = name.to_string();
        // Struct-field path, not map keys: serializers that intern struct keys
        // cannot intern a name that arrives as a value.
        let serialize_arms: Vec<_> = infos
            .iter()
            .map(|info| {
                let id = &info.ident;
                let emit_arm = |pattern: proc_macro2::TokenStream,
                                len_prelude: proc_macro2::TokenStream,
                                entries: Vec<proc_macro2::TokenStream>| {
                    quote! {
                        #pattern => {
                            #len_prelude
                            let mut __state = ::serde::Serializer::serialize_struct(
                                serializer, #struct_name_lit, __len
                            )?;
                            ::serde::ser::SerializeStruct::serialize_field(
                                &mut __state, #discriminator_lit, self.wire_tag()
                            )?;
                            #(#entries)*
                            ::serde::ser::SerializeStruct::end(__state)
                        }
                    }
                };
                if info.is_fallback {
                    emit_arm(
                        quote! { #name::#id { tag: _ } },
                        quote! { let __len = 1usize; },
                        Vec::new(),
                    )
                } else {
                    match &info.fields {
                        Fields::Unit => emit_arm(
                            quote! { #name::#id },
                            quote! { let __len = 1usize; },
                            Vec::new(),
                        ),
                        Fields::Named(named) => {
                            let bindings: Vec<proc_macro2::TokenStream> = named
                                .named
                                .iter()
                                .map(|field| {
                                    let id = field.ident.as_ref().unwrap();
                                    if field_has_wire_skip(&field.attrs) {
                                        quote! { #id: _ }
                                    } else {
                                        quote! { #id }
                                    }
                                })
                                .collect();
                            let serialized: Vec<&syn::Field> = named
                                .named
                                .iter()
                                .filter(|field| !field_has_wire_skip(&field.attrs))
                                .collect();
                            let optional: Vec<&syn::Field> = serialized
                                .iter()
                                .copied()
                                .filter(|field| is_option_type(&field.ty))
                                .collect();
                            // Exact, not an upper bound: length-prefixed formats
                            // encode this count.
                            let constant_count = serialized.len() - optional.len() + 1;
                            let len_prelude = if optional.is_empty() {
                                quote! { let __len = #constant_count; }
                            } else {
                                let increments = optional.iter().map(|field| {
                                    let id = field.ident.as_ref().unwrap();
                                    quote! {
                                        if ::core::option::Option::is_some(#id) {
                                            __len += 1;
                                        }
                                    }
                                });
                                quote! {
                                    let mut __len = #constant_count;
                                    #(#increments)*
                                }
                            };
                            let entries: Vec<proc_macro2::TokenStream> = serialized
                                .iter()
                                .map(|field| {
                                    let id = field.ident.as_ref().unwrap();
                                    let key = id.to_string();
                                    if is_option_type(&field.ty) {
                                        quote! {
                                            if let ::core::option::Option::Some(__v) = #id {
                                                ::serde::ser::SerializeStruct::serialize_field(
                                                    &mut __state, #key, __v
                                                )?;
                                            }
                                        }
                                    } else {
                                        quote! {
                                            ::serde::ser::SerializeStruct::serialize_field(
                                                &mut __state, #key, #id
                                            )?;
                                        }
                                    }
                                })
                                .collect();
                            emit_arm(
                                quote! { #name::#id { #(#bindings),* } },
                                len_prelude,
                                entries,
                            )
                        }
                        // Scoped to the offending variant so it cannot shadow
                        // the arms that follow it.
                        Fields::Unnamed(_) => quote! {
                            #name::#id(..) => compile_error!("tagged WireEnum tuple variants require #[wire(content = \"...\")]")
                        },
                    }
                }
            })
            .collect();

        quote! {
            impl ::serde::Serialize for #name {
                fn serialize<S: ::serde::Serializer>(
                    &self,
                    serializer: S,
                ) -> ::core::result::Result<S::Ok, S::Error> {
                    match self {
                        #(#serialize_arms,)*
                    }
                }
            }
        }
    };

    // --- Sibling <Name>Tag unit enum (unit-string WireEnum) ---
    // The dispatch API must have the same visibility and room to grow as its source.

    let tag_ident = quote::format_ident!("{}Tag", name);

    let mut tag_variant_tokens: Vec<proc_macro2::TokenStream> = Vec::new();
    for info in &infos {
        let id = &info.ident;
        if info.is_fallback {
            tag_variant_tokens.push(quote! {
                #[doc = "Unknown wire tag — captured for forward compatibility."]
                #[wire_fallback]
                Unknown(::std::string::String)
            });
            continue;
        }
        let VariantWire::Str(primary) = info.wire.as_ref().unwrap() else {
            unreachable!()
        };
        // Primary tag + aliases collapse into ONE tag variant. The unit-string
        // WireEnum derive on the tag enum expands `#[wire_alias = "..."]` into
        // extra `From<&str>` arms pointing at the same variant, so parsers see
        // `Tag::Foo` regardless of whether the wire tag was the primary or an
        // alias.
        let alias_attrs = info.aliases.iter().map(|a| quote! { #[wire_alias = #a] });
        tag_variant_tokens.push(quote! {
            #[wire = #primary]
            #(#alias_attrs)*
            #id
        });
    }

    // --- Final expansion ---

    quote! {
        impl #name {
            /// The wire tag this variant serializes as — the JSON discriminator
            /// and the exact tag the parser dispatches on.
            pub fn wire_tag(&self) -> #wire_tag_return {
                match self {
                    #(#wire_tag_arms,)*
                }
            }

            /// Back-compat alias of [`Self::wire_tag`].
            #[inline]
            pub fn tag_name(&self) -> &str {
                self.wire_tag()
            }
        }

        #serde_impl

        /// Sibling unit enum listing every canonical wire tag for parser
        /// dispatch. Primary wire tags and any `#[wire_alias]` entries all
        /// resolve to the same variant via `From<&str>`.
        #[doc = "Auto-generated by `#[derive(WireEnum)]`."]
        #[derive(Debug, Clone, PartialEq, Eq, ::wacore::WireEnum)]
        #[allow(clippy::enum_variant_names)]
        #(#non_exhaustive)*
        #visibility enum #tag_ident {
            #(#tag_variant_tokens,)*
        }
    }
}

#[cfg(test)]
mod tag_contract_tests;
