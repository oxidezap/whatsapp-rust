//! Per-field expansion for the `ProtocolNode` derive: one attribute
//! conversion used for both `#[attr]` fields and child attributes, and
//! one child parser per `#[child]` shape. `node.rs` assembles them.

use quote::quote;

use crate::node_config::{AttrFieldInfo, AttrType, ChildFieldInfo, ChildKind};

/// Maps a `ProtocolNodeError` through the node's error factory, which
/// records `tag` (the child tag for child-attribute failures).
pub(crate) fn factory_map(
    error_ty: &proc_macro2::TokenStream,
    tag: &str,
) -> proc_macro2::TokenStream {
    quote! {
        .map_err(|e| <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(#tag, e))?
    }
}

fn missing_attr(
    error_ty: &proc_macro2::TokenStream,
    tag: &str,
    attr_name: &str,
) -> proc_macro2::TokenStream {
    quote! {
        .ok_or_else(|| <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
            #tag,
            ::wacore::protocol::ProtocolNodeError::MissingAttribute { name: #attr_name },
        ))?
    }
}

fn overflow_map(
    error_ty: &proc_macro2::TokenStream,
    tag: &str,
    attr_name: &str,
    maximum: proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    quote! {
        .map_err(|value| <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
            #tag,
            ::wacore::protocol::ProtocolNodeError::AttributeOverflow {
                name: #attr_name,
                value,
                maximum: #maximum,
            },
        ))?
    }
}

/// Read the raw attribute text, falling back to the alias name.
fn optional_string(
    info: &AttrFieldInfo,
    node: &proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    let attr_name = &info.attr_name;
    match &info.alias {
        Some(alias) => quote! {
            #node.attrs().optional_string(#attr_name)
                .or_else(|| #node.attrs().optional_string(#alias))
        },
        None => quote! { #node.attrs().optional_string(#attr_name) },
    }
}

/// The parse expression for one attribute field read from `node`.
/// `tag` is what the error factory records for failures on this field.
pub(crate) fn attr_parser(
    info: &AttrFieldInfo,
    node: &proc_macro2::TokenStream,
    tag: &str,
    error_ty: &proc_macro2::TokenStream,
    custom_error: bool,
) -> proc_macro2::TokenStream {
    let attr_name = &info.attr_name;
    let missing = missing_attr(error_ty, tag, attr_name);
    let map = factory_map(error_ty, tag);
    let raw = optional_string(info, node);

    if let Some(parse_fn) = &info.parse_fn {
        return if info.optional {
            quote! { #raw.map(|s| #parse_fn(s.as_ref())) }
        } else {
            quote! { #parse_fn(#raw #missing.as_ref()) }
        };
    }
    if let Some(try_parse_fn) = &info.try_parse_fn {
        return if info.optional {
            quote! {
                #raw.map(|s| #try_parse_fn(s.as_ref()))
                    .transpose()
                    .map_err(|e| -> #error_ty { e.into() })?
            }
        } else {
            quote! { #try_parse_fn(#raw #missing.as_ref()).map_err(|e| -> #error_ty { e.into() })? }
        };
    }

    // A numeric default is validated when the attribute is parsed, so
    // the expansion carries the value itself instead of re-parsing the
    // literal on every node.
    let numeric_default = match (info.attr_type, info.default.as_deref()) {
        (AttrType::U64 | AttrType::U32, Some(literal)) => {
            let value: u64 = literal.parse().expect("validated numeric default");
            Some(quote!(#value))
        }
        (AttrType::I32, Some(literal)) => {
            let value: i32 = literal.parse().expect("validated numeric default");
            Some(quote!(#value))
        }
        (AttrType::I64, Some(literal)) => {
            let value: i64 = literal.parse().expect("validated numeric default");
            Some(quote!(#value))
        }
        _ => None,
    };

    match info.attr_type {
        AttrType::Jid => {
            if info.alias.is_some() {
                let parsed = quote! {
                    #raw.and_then(|s| {
                        <::wacore_binary::Jid as ::core::str::FromStr>::from_str(&s).ok()
                    })
                };
                if info.optional {
                    parsed
                } else {
                    quote! { #parsed #missing }
                }
            } else if info.optional {
                quote! { #node.attrs().optional_jid(#attr_name) }
            } else {
                quote! { #node.attrs().optional_jid(#attr_name)#missing }
            }
        }
        AttrType::String => match (info.optional, &info.default) {
            (false, Some(default)) => quote! {
                #raw.map(::core::convert::Into::into)
                    .unwrap_or_else(|| #default.into())
            },
            (false, None) => {
                if custom_error || info.alias.is_some() {
                    quote! { #raw #missing.into() }
                } else {
                    quote! { #node.attrs().required_string(#attr_name)?.into() }
                }
            }
            (true, Some(default)) => quote! {
                #raw.map(::core::convert::Into::into)
                    .or_else(|| Some(#default.into()))
            },
            (true, None) => quote! { #raw.map(::core::convert::Into::into) },
        },
        AttrType::StringEnum => {
            let unknown_map = quote! {
                .map_err(|e| <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
                    #tag,
                    ::wacore::protocol::ProtocolNodeError::UnknownWireValue(e),
                ))?
            };
            match (info.optional, &info.default, info.lenient) {
                (false, Some(default), true) => quote! {
                    #raw.and_then(|s| ::wacore::protocol::parse_string_enum(&s).ok())
                        .unwrap_or_else(|| ::wacore::protocol::parse_string_enum(#default)
                            .expect("invalid default for StringEnum field"))
                },
                (false, Some(default), false) => quote! {
                    ::wacore::protocol::parse_string_enum(#raw.as_deref().unwrap_or(#default))
                        #unknown_map
                },
                (false, None, _) => quote! {
                    ::wacore::protocol::parse_string_enum(&#raw #missing)#unknown_map
                },
                (true, Some(default), _) => quote! {
                    Some(::wacore::protocol::parse_string_enum(#raw.as_deref().unwrap_or(#default))
                        #unknown_map)
                },
                (true, None, true) => quote! {
                    #raw.and_then(|s| ::wacore::protocol::parse_string_enum(&s).ok())
                },
                (true, None, false) => quote! {
                    #raw.map(|s| ::wacore::protocol::parse_string_enum(&s))
                        .transpose()
                        #unknown_map
                },
            }
        }
        AttrType::Bool => {
            let default = info.default.as_deref() == Some("true");
            // Strict reads go through the attribute parser so a
            // malformed value surfaces its recorded error; with an
            // alias, whichever name is present is the one read.
            let strict_read = match &info.alias {
                Some(alias) => quote! {
                    match #node.attrs().optional_string(#attr_name) {
                        Some(_) => ::wacore::protocol::derive_support::optional_strict_bool_attr(
                            #node, #attr_name,
                        ),
                        None => ::wacore::protocol::derive_support::optional_strict_bool_attr(
                            #node, #alias,
                        ),
                    }#map
                },
                None => quote! {
                    ::wacore::protocol::derive_support::optional_strict_bool_attr(#node, #attr_name)#map
                },
            };
            if info.optional {
                if info.literal_true {
                    if info.default.is_some() {
                        quote! {
                            match #raw {
                                None => Some(#default),
                                Some(s) => Some(s == "true"),
                            }
                        }
                    } else {
                        quote! { #raw.map(|s| s == "true") }
                    }
                } else if info.strict {
                    if info.default.is_some() {
                        quote! { #strict_read.or(Some(#default)) }
                    } else {
                        strict_read
                    }
                } else if info.default.is_some() {
                    // The default covers a missing attribute only: a
                    // present but malformed value reads as absent.
                    quote! {
                        match #raw {
                            None => Some(#default),
                            Some(s) => ::wacore_binary::coerce_protocol_bool(&s),
                        }
                    }
                } else if info.alias.is_some() {
                    quote! { #raw.and_then(|s| ::wacore_binary::coerce_protocol_bool(&s)) }
                } else {
                    quote! { #node.attrs().optional_bool_value(#attr_name) }
                }
            } else if info.literal_true {
                quote! { #raw.map(|s| s == "true").unwrap_or(#default) }
            } else if info.strict {
                quote! { #strict_read.unwrap_or(#default) }
            } else if info.alias.is_some() {
                quote! {
                    #raw.and_then(|s| ::wacore_binary::coerce_protocol_bool(&s))
                        .unwrap_or(#default)
                }
            } else {
                quote! { #node.attrs().optional_bool_value(#attr_name).unwrap_or(#default) }
            }
        }
        AttrType::U64 => match (info.optional, &info.default, info.strict) {
            (false, Some(_), true) => quote! {
                ::wacore::protocol::derive_support::optional_strict_numeric_value::<u64>(
                    #raw, #attr_name,
                )#map
                .unwrap_or(#numeric_default)
            },
            (false, Some(_), false) => {
                quote! { #raw.and_then(|s| s.parse().ok()).unwrap_or(#numeric_default) }
            }
            (false, None, false) => {
                quote! { #raw.and_then(|s| s.parse().ok())#missing }
            }
            (false, None, true) => quote! {
                ::wacore::protocol::derive_support::optional_strict_numeric_value::<u64>(
                    #raw, #attr_name,
                )#map
                #missing
            },
            // The default covers a missing attribute only: a present
            // but unparseable value reads as absent (or errors, when
            // strict).
            (true, Some(_), true) => quote! {
                ::wacore::protocol::derive_support::optional_strict_numeric_value::<u64>(
                    #raw, #attr_name,
                )#map
                .or(Some(#numeric_default))
            },
            (true, Some(_), false) => quote! {
                match #raw {
                    None => Some(#numeric_default),
                    Some(s) => s.parse().ok(),
                }
            },
            (true, None, true) => quote! {
                ::wacore::protocol::derive_support::optional_strict_numeric_value::<u64>(
                    #raw, #attr_name,
                )#map
            },
            (true, None, false) => quote! { #raw.and_then(|s| s.parse().ok()) },
        },
        AttrType::U32 => {
            if let Some(bounded) = &info.bounded {
                let bounded_read = quote! {
                    ::wacore::protocol::derive_support::optional_bounded_u32_value(
                        #raw, #attr_name, #bounded,
                    )#map
                };
                return match (info.optional, &info.default) {
                    (true, Some(_)) => quote! {
                        #bounded_read.or(Some(#numeric_default as u32))
                    },
                    (true, None) => bounded_read,
                    (false, Some(_)) => {
                        quote! { #bounded_read.unwrap_or(#numeric_default as u32) }
                    }
                    (false, None) => quote! { #bounded_read #missing },
                };
            }
            let overflow = overflow_map(error_ty, tag, attr_name, quote!(u64::from(u32::MAX)));
            match (info.optional, &info.default, info.strict, info.lenient) {
                (false, Some(_), true, _) => quote! {
                    ::wacore::protocol::derive_support::optional_strict_numeric_value::<u32>(
                        #raw, #attr_name,
                    )#map
                    .unwrap_or(#numeric_default as u32)
                },
                (false, Some(_), _, _) => quote! {
                    #raw.and_then(|s| s.parse::<u64>().ok())
                        .map(|v| u32::try_from(v).map_err(|_| v))
                        .transpose()
                        #overflow
                        .unwrap_or(#numeric_default as u32)
                },
                (false, None, false, _) => quote! {
                    #raw.and_then(|s| s.parse::<u64>().ok())
                        .map(|v| u32::try_from(v).map_err(|_| v))
                        .transpose()
                        #overflow
                        #missing
                },
                (false, None, true, _) => quote! {
                    ::wacore::protocol::derive_support::optional_strict_numeric_value::<u32>(
                        #raw, #attr_name,
                    )#map
                    #missing
                },
                (true, Some(_), _, true) => quote! {
                    match #raw {
                        None => Some(#numeric_default as u32),
                        Some(s) => s.parse().ok(),
                    }
                },
                (true, None, _, true) => quote! {
                    #raw.and_then(|s| s.parse::<u32>().ok())
                },
                (true, Some(_), true, false) => quote! {
                    ::wacore::protocol::derive_support::optional_strict_numeric_value::<u32>(
                        #raw, #attr_name,
                    )#map
                    .or(Some(#numeric_default as u32))
                },
                (true, Some(_), _, false) => quote! {
                    match #raw {
                        None => Some(#numeric_default as u32),
                        Some(s) => match s.parse::<u64>() {
                            Ok(v) => Some(u32::try_from(v).map_err(|_| v)#overflow),
                            Err(_) => None,
                        },
                    }
                },
                (true, None, true, false) => quote! {
                    ::wacore::protocol::derive_support::optional_strict_numeric_value::<u32>(
                        #raw, #attr_name,
                    )#map
                },
                (true, None, false, false) => quote! {
                    #raw.and_then(|s| s.parse::<u64>().ok())
                        .map(|v| u32::try_from(v).map_err(|_| v))
                        .transpose()
                        #overflow
                },
            }
        }
        AttrType::I32 => match (info.optional, &info.default, info.strict) {
            (false, Some(_), true) => quote! {
                ::wacore::protocol::derive_support::optional_strict_numeric_value::<i32>(
                    #raw, #attr_name,
                )#map
                .unwrap_or(#numeric_default)
            },
            (false, Some(_), false) => quote! {
                #raw.and_then(|s| s.parse().ok()).unwrap_or(#numeric_default)
            },
            (false, None, false) => quote! {
                #raw.and_then(|s| s.parse().ok())#missing
            },
            (false, None, true) => quote! {
                ::wacore::protocol::derive_support::optional_strict_numeric_value::<i32>(
                    #raw, #attr_name,
                )#map
                #missing
            },
            (true, Some(_), true) => quote! {
                ::wacore::protocol::derive_support::optional_strict_numeric_value::<i32>(
                    #raw, #attr_name,
                )#map
                .or(Some(#numeric_default))
            },
            (true, Some(_), false) => quote! {
                match #raw {
                    None => Some(#numeric_default),
                    Some(s) => s.parse().ok(),
                }
            },
            (true, None, true) => quote! {
                ::wacore::protocol::derive_support::optional_strict_numeric_value::<i32>(
                    #raw, #attr_name,
                )#map
            },
            (true, None, false) => quote! { #raw.and_then(|s| s.parse().ok()) },
        },
        AttrType::I64 => {
            let overflow = overflow_map(error_ty, tag, attr_name, quote!(i64::MAX as u64));
            let narrowed = quote! {
                #raw.and_then(|s| s.parse::<u64>().ok())
                    .map(|v| i64::try_from(v).map_err(|_| v))
                    .transpose()
                    #overflow
            };
            let strict_narrowed = quote! {
                ::wacore::protocol::derive_support::optional_strict_numeric_value::<u64>(
                    #raw, #attr_name,
                )#map
                .map(|v| i64::try_from(v).map_err(|_| v))
                .transpose()
                #overflow
            };
            match (info.optional, &info.default, info.strict) {
                (false, Some(_), true) => {
                    quote! { #strict_narrowed.unwrap_or(#numeric_default) }
                }
                (false, Some(_), false) => {
                    quote! { #narrowed.unwrap_or(#numeric_default) }
                }
                (false, None, true) => quote! { #strict_narrowed #missing },
                (false, None, false) => quote! { #narrowed #missing },
                (true, Some(_), true) => quote! {
                    #strict_narrowed.or(Some(#numeric_default))
                },
                (true, Some(_), false) => quote! {
                    if #raw.is_none() {
                        Some(#numeric_default)
                    } else {
                        #narrowed
                    }
                },
                (true, None, true) => quote! { #strict_narrowed },
                (true, None, false) => quote! { #narrowed },
            }
        }
    }
}

/// The emit statement for one attribute field onto `builder`.
pub(crate) fn attr_setter(
    info: &AttrFieldInfo,
    builder: &syn::Ident,
    field_optional: bool,
) -> proc_macro2::TokenStream {
    let field_ident = &info.field_ident;
    let attr_name = &info.attr_name;
    if info.flatten {
        return quote! {
            if let Some(group) = self.#field_ident {
                #builder = ::wacore::protocol::ProtocolAttrs::apply_to_builder(*group, #builder);
            }
        };
    }
    if info.skip_default {
        return match info.attr_type {
            AttrType::StringEnum => {
                let default = info.default.as_deref().unwrap_or_default();
                quote! {
                    if self.#field_ident.as_str() != #default {
                        #builder = #builder.attr(#attr_name, self.#field_ident.as_str());
                    }
                }
            }
            AttrType::Bool => {
                let default = info.default.as_deref() == Some("true");
                quote! {
                    if self.#field_ident != #default {
                        #builder = #builder.attr(#attr_name, self.#field_ident);
                    }
                }
            }
            _ => quote! {
                #builder = #builder.attr(#attr_name, self.#field_ident);
            },
        };
    }
    match (
        info.attr_type,
        info.optional || field_optional,
        &info.emit_method,
    ) {
        (_, true, Some(method)) => quote! {
            if let Some(value) = self.#field_ident {
                #builder = #builder.attr(#attr_name, value.#method());
            }
        },
        (_, false, Some(method)) => quote! {
            #builder = #builder.attr(#attr_name, self.#field_ident.#method());
        },
        (AttrType::StringEnum, true, None) => quote! {
            if let Some(ref value) = self.#field_ident {
                #builder = #builder.attr(#attr_name, value.as_str());
            }
        },
        (AttrType::StringEnum, false, None) => quote! {
            #builder = #builder.attr(#attr_name, self.#field_ident.as_str());
        },
        (_, true, None) => quote! {
            if let Some(value) = self.#field_ident {
                #builder = #builder.attr(#attr_name, value);
            }
        },
        (_, false, None) => quote! {
            #builder = #builder.attr(#attr_name, self.#field_ident);
        },
    }
}

/// The parse expression for one child field read from `node`.
pub(crate) fn child_parser(
    info: &ChildFieldInfo,
    tag: &str,
    error_ty: &proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    let child_name = &info.child_name;
    let map = factory_map(error_ty, tag);
    let child_map = factory_map(error_ty, child_name);
    match &info.kind {
        ChildKind::Many(elem_ty) => {
            if info.lenient {
                let container = match &info.container {
                    Some(container) => quote!(Some(#container)),
                    None => quote!(None),
                };
                let warn_target = info.warn_target.as_deref().unwrap_or("protocol_node");
                let collected = quote! {
                    ::wacore::protocol::derive_support::collect_lenient_children::<#elem_ty>(
                        node, #child_name, #container, #warn_target,
                    )
                };
                match &info.max_len {
                    Some(max_len) => quote! {
                        {
                            let children = #collected;
                            if children.len() > #max_len as usize {
                                return Err(<#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
                                    #tag,
                                    ::wacore::protocol::ProtocolNodeError::TooManyChildren {
                                        tag: #child_name,
                                        count: children.len(),
                                        maximum: u64::from(#max_len),
                                    },
                                ));
                            }
                            children
                        }
                    },
                    None => collected,
                }
            } else if let Some(max_len) = &info.max_len {
                quote! {
                    {
                        let children = node
                            .get_children_by_tag(#child_name)
                            .map(|child| {
                                <#elem_ty as ::wacore::protocol::ProtocolNode>::try_from_node_ref(child)
                                    .map_err(::core::convert::Into::into)
                            })
                            .collect::<::core::result::Result<::std::vec::Vec<_>, #error_ty>>()?;
                        if children.len() > #max_len as usize {
                            return Err(<#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
                                #tag,
                                ::wacore::protocol::ProtocolNodeError::TooManyChildren {
                                    tag: #child_name,
                                    count: children.len(),
                                    maximum: u64::from(#max_len),
                                },
                            ));
                        }
                        children
                    }
                }
            } else if let Some(parent_alias) = &info.parent_alias {
                // The envelope tag selects the child alias: a
                // `<communities>` parent holds `<community>` children
                // where `<groups>` holds `<group>`.
                let alias = info.alias.as_deref().unwrap_or(child_name);
                quote! {
                    node.get_children_by_tag(
                        if node.tag.as_ref() == #parent_alias { #alias } else { #child_name },
                    )
                    .map(|child| {
                        <#elem_ty as ::wacore::protocol::ProtocolNode>::try_from_node_ref(child)
                            .map_err(::core::convert::Into::into)
                    })
                    .collect::<::core::result::Result<::std::vec::Vec<_>, #error_ty>>()?
                }
            } else {
                quote! {
                    node.get_children_by_tag(#child_name)
                        .map(|child| {
                            <#elem_ty as ::wacore::protocol::ProtocolNode>::try_from_node_ref(child)
                                .map_err(::core::convert::Into::into)
                        })
                        .collect::<::core::result::Result<::std::vec::Vec<_>, #error_ty>>()?
                }
            }
        }
        ChildKind::OptionalSingle(elem_ty) => {
            if info.lenient {
                let alias = match &info.alias {
                    Some(alias) => quote! {
                        .or_else(|| node.get_optional_child(#alias))
                    },
                    None => quote! {},
                };
                quote! {
                    node.get_optional_child(#child_name)
                        #alias
                        .and_then(|child| {
                            <#elem_ty as ::wacore::protocol::ProtocolNode>::try_from_node_ref(child).ok()
                        })
                }
            } else {
                quote! {
                    node.get_optional_child(#child_name)
                        .map(<#elem_ty as ::wacore::protocol::ProtocolNode>::try_from_node_ref)
                        .transpose()
                        .map_err(<#error_ty as ::core::convert::From<<#elem_ty as ::wacore::protocol::ProtocolNode>::Error>>::from)?
                }
            }
        }
        ChildKind::RequiredSingle(elem_ty) => quote! {
            <#elem_ty as ::wacore::protocol::ProtocolNode>::try_from_node_ref(
                node.get_optional_child(#child_name)
                    .ok_or(::wacore::protocol::ProtocolNodeError::MissingChild { tag: #child_name })#map,
            )
            .map_err(<#error_ty as ::core::convert::From<<#elem_ty as ::wacore::protocol::ProtocolNode>::Error>>::from)?
        },
        ChildKind::Text => quote! {
            ::wacore::protocol::optional_child_text(node, #child_name)
        },
        ChildKind::TextEnum(elem_ty) => quote! {
            ::wacore::protocol::derive_support::optional_child_text_enum::<#elem_ty>(node, #child_name)
        },
        ChildKind::Presence => quote! {
            node.get_optional_child(#child_name).is_some()
        },
        ChildKind::PresencePair { pair } => quote! {
            ::wacore::protocol::derive_support::PresencePair::from_presence(
                node.get_optional_child(#pair).is_some(),
                node.get_optional_child(#child_name).is_some(),
            )
        },
        ChildKind::Attr(attr_info) => {
            if let Some(equals) = &attr_info.equals {
                let attr_name = &attr_info.attr_name;
                return quote! {
                    node.get_optional_child(#child_name)
                        .and_then(|child| child.attrs().optional_string(#attr_name))
                        .is_some_and(|value| value == #equals)
                };
            }
            if attr_info.attr_type == AttrType::Jid && attr_info.strict {
                let attr_name = &attr_info.attr_name;
                return quote! {
                    match node.get_optional_child(#child_name) {
                        None => None,
                        Some(child) => Some(
                            ::wacore::protocol::derive_support::required_child_jid_attr(child, #attr_name)
                                #child_map,
                        ),
                    }
                };
            }
            // A child attribute field is Option<_>: the child being
            // absent reads as None, while a present child converts
            // with the attribute rules (`optional` there decides
            // whether a missing attribute is also None or an error).
            let inner = attr_parser(attr_info, &quote!(child), child_name, error_ty, true);
            if attr_info.optional {
                // The attribute itself is optional: absent child and
                // absent attribute both read as None.
                quote! {
                    match node.get_optional_child(#child_name) {
                        None => None,
                        Some(child) => #inner,
                    }
                }
            } else if info.field_optional {
                quote! {
                    match node.get_optional_child(#child_name) {
                        None => None,
                        Some(child) => Some(#inner),
                    }
                }
            } else {
                // A plain field (a bool flag) reads its default when
                // the child is absent.
                let default = if attr_info.attr_type == AttrType::Bool {
                    let value = attr_info.default.as_deref() == Some("true");
                    quote!(#value)
                } else {
                    quote!(::core::default::Default::default())
                };
                quote! {
                    match node.get_optional_child(#child_name) {
                        None => #default,
                        Some(child) => #inner,
                    }
                }
            }
        }
        ChildKind::NestedEquals {
            nested,
            attr,
            value,
        } => quote! {
            ::wacore::protocol::derive_support::nested_child_attr_equals(
                node, #child_name, #nested, #attr, #value,
            )
        },
        ChildKind::TextChild { nested } => quote! {
            ::wacore::protocol::derive_support::nested_child_text_lossy(
                node, #child_name, #nested,
            )
        },
        ChildKind::Bytes {
            be_width,
            optional,
            len,
        } => match (be_width, optional, len) {
            (Some(width), _, _) => quote! {
                ::wacore::protocol::derive_support::required_child_be_u32(node, #child_name, #width)#map
            },
            (None, true, Some(len)) => quote! {
                ::wacore::protocol::derive_support::optional_child_bytes_len(
                    node, #child_name, #len,
                )#map.map(|bytes| {
                    ::core::convert::TryFrom::try_from(bytes).map_err(|_| {
                        <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
                            #tag,
                            ::wacore::protocol::ProtocolNodeError::InvalidLength {
                                tag: #child_name,
                                expected: #len,
                                actual: #len,
                            },
                        )
                    })
                }).transpose()?
            },
            (None, true, None) => quote! {
                ::wacore::protocol::derive_support::optional_child_bytes(node, #child_name)#map
                    .map(|bytes| {
                        let actual = bytes.len();
                        ::core::convert::TryFrom::try_from(bytes).map_err(|_| {
                            <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
                                #tag,
                                ::wacore::protocol::ProtocolNodeError::InvalidLength {
                                    tag: #child_name,
                                    expected: actual,
                                    actual,
                                },
                            )
                        })
                    })
                    .transpose()?
            },
            (None, false, Some(len)) => quote! {
                {
                    let bytes = ::wacore::protocol::derive_support::required_child_bytes(
                        node, #child_name,
                    )#map;
                    if bytes.len() != #len {
                        return Err(<#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
                            #tag,
                            ::wacore::protocol::ProtocolNodeError::InvalidLength {
                                tag: #child_name,
                                expected: #len,
                                actual: bytes.len(),
                            },
                        ));
                    }
                    ::core::convert::TryFrom::try_from(bytes).map_err(|_| {
                        <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
                            #tag,
                            ::wacore::protocol::ProtocolNodeError::InvalidLength {
                                tag: #child_name,
                                expected: #len,
                                actual: #len,
                            },
                        )
                    })?
                }
            },
            (None, false, None) => quote! {
                {
                    let bytes = ::wacore::protocol::derive_support::required_child_bytes(
                        node, #child_name,
                    )#map;
                    let actual = bytes.len();
                    ::core::convert::TryFrom::try_from(bytes).map_err(|_| {
                        <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
                            #tag,
                            ::wacore::protocol::ProtocolNodeError::InvalidLength {
                                tag: #child_name,
                                expected: actual,
                                actual,
                            },
                        )
                    })?
                }
            },
        },
        ChildKind::DynamicTags => quote! {
            ::wacore::protocol::derive_support::dynamic_tag_children(node, #child_name)
        },
        ChildKind::With { parse, .. } => quote! { #parse(node) },
    }
}
