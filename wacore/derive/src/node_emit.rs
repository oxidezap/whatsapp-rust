//! Emit-side expansion for the `ProtocolNode` derive: child groups
//! merged by tag, and the `Default` impl a declaration can carry.

use quote::{format_ident, quote};

use crate::node::FieldInfo;
use crate::node_config::{AttrFieldInfo, AttrType, ChildFieldInfo, ChildKind, ProtocolConfig};
use crate::node_field::attr_setter;

/// Emit statements for the child fields, merging fields that share a
/// child tag into one emitted child.
pub(crate) fn child_group_setters(
    config: &ProtocolConfig,
    field_infos: &[FieldInfo],
) -> Vec<proc_macro2::TokenStream> {
    let mut groups: Vec<(&str, Vec<&ChildFieldInfo>)> = Vec::new();
    for field in field_infos {
        let FieldInfo::Child(info) = field else {
            continue;
        };
        if let Some((_, group)) = groups
            .iter_mut()
            .find(|(name, _)| *name == info.child_name.as_str())
        {
            group.push(info);
        } else {
            groups.push((info.child_name.as_str(), vec![info]));
        }
    }

    let mut setters = Vec::new();
    for (child_name, group) in &groups {
        setters.push(child_group_setter(child_name, group));
        for const_child in config.const_children.iter().filter(|child| {
            child
                .after
                .as_ref()
                .is_some_and(|after| group.iter().any(|info| &info.field_ident == after))
        }) {
            setters.push(const_child_setter(const_child));
        }
    }
    for const_child in config
        .const_children
        .iter()
        .filter(|child| child.after.is_none())
    {
        setters.push(const_child_setter(const_child));
    }
    setters
}

pub(crate) fn const_child_setter(
    child: &crate::node_config::ConstChild,
) -> proc_macro2::TokenStream {
    let name = &child.name;
    let bytes = &child.bytes;
    quote! {
        children.push(
            ::wacore_binary::builder::NodeBuilder::new(#name)
                .bytes(::std::vec![#(#bytes),*])
                .build(),
        );
    }
}

fn child_group_setter(child_name: &str, group: &[&ChildFieldInfo]) -> proc_macro2::TokenStream {
    if group.len() == 1
        && !matches!(
            group[0].kind,
            ChildKind::Attr(_) | ChildKind::TextChild { .. }
        )
    {
        let info = group[0];
        let setter = standalone_child_setter(info);
        return match &info.requires {
            Some(requires) => quote! {
                if ::wacore::protocol::derive_support::ChildGate::is_open(&self.#requires) {
                    #setter
                }
            },
            None => setter,
        };
    }

    // A merged group: a presence field gates the child, attribute and
    // text contributions fill it, and without a presence field the
    // child exists exactly when some contribution is present.
    let child_builder = format_ident!("child_builder");
    let mut contributions = Vec::new();
    let mut pre_statements = Vec::new();
    let mut present_checks = Vec::new();
    let mut gate = None;
    let mut always_children = false;
    for info in group {
        let field_ident = &info.field_ident;
        if info.requires.is_some() {
            return quote! {
                compile_error!(
                    "requires cannot gate one field of a merged child group; gate the presence field instead"
                );
            };
        }
        match &info.kind {
            ChildKind::Presence => {
                if gate.is_some() {
                    return quote! {
                        compile_error!("only one presence field may gate a child group");
                    };
                }
                gate = Some(quote! { self.#field_ident })
            }
            ChildKind::PresencePair { pair } => {
                if gate.is_some() {
                    return quote! {
                        compile_error!("only one presence field may gate a child group");
                    };
                }
                gate = Some(quote! {
                    ::wacore::protocol::derive_support::PresencePair::allows_second(
                        &self.#field_ident,
                    )
                });
                pre_statements.push(quote! {
                    if ::wacore::protocol::derive_support::PresencePair::allows_first(
                        &self.#field_ident,
                    ) {
                        children.push(
                            ::wacore_binary::builder::NodeBuilder::new(#pair).build(),
                        );
                    }
                });
            }
            ChildKind::Attr(attr_info) => {
                if let Some(equals) = &attr_info.equals {
                    let attr_name = &attr_info.attr_name;
                    contributions.push(quote! {
                        if self.#field_ident {
                            child_builder = child_builder.attr(#attr_name, #equals);
                        }
                    });
                    present_checks.push(quote! { self.#field_ident });
                } else if attr_info.skip_default {
                    contributions.push(attr_setter(attr_info, &child_builder, info.field_optional));
                    let default = attr_info.default.as_deref() == Some("true");
                    present_checks.push(quote! { self.#field_ident != #default });
                } else {
                    contributions.push(attr_setter(attr_info, &child_builder, info.field_optional));
                    present_checks.push(quote! { self.#field_ident.is_some() });
                }
            }
            ChildKind::TextChild { nested } => {
                contributions.push(quote! {
                    if let Some(text) = self.#field_ident {
                        nested_children.push(
                            ::wacore_binary::builder::NodeBuilder::new(#nested)
                                .string_content(text)
                                .build(),
                        );
                    }
                });
                present_checks.push(quote! { self.#field_ident.is_some() });
            }
            ChildKind::Text => {
                contributions.push(quote! {
                    if let Some(text) = self.#field_ident {
                        child_builder = child_builder.string_content(text);
                    }
                });
                present_checks.push(quote! { self.#field_ident.is_some() });
            }
            ChildKind::DynamicTags => {
                always_children = true;
                contributions.push(quote! {
                    nested_children.extend(
                        self.#field_ident
                            .into_iter()
                            .map(|tag| ::wacore_binary::builder::NodeBuilder::new_dynamic(tag).build()),
                    );
                });
            }
            ChildKind::TextEnum(_) => {
                contributions.push(quote! {
                    if let Some(value) = self.#field_ident {
                        child_builder = child_builder.string_content(value.as_str());
                    }
                });
                present_checks.push(quote! { self.#field_ident.is_some() });
            }
            _ => {
                // A shape with no merged form must not fall back to
                // standalone emission: that would emit a second child
                // with the group's tag.
                return quote! {
                    compile_error!(
                        "this child shape cannot merge with sibling fields sharing its tag"
                    );
                };
            }
        }
    }
    let gate = gate.unwrap_or_else(|| {
        if present_checks.is_empty() {
            quote! { true }
        } else {
            quote! { #(#present_checks)||* }
        }
    });
    let children_finish = if always_children {
        quote! { child_builder = child_builder.children(nested_children); }
    } else {
        quote! {
            if !nested_children.is_empty() {
                child_builder = child_builder.children(nested_children);
            }
        }
    };
    quote! {
        #(#pre_statements)*
        if #gate {
            let mut child_builder = ::wacore_binary::builder::NodeBuilder::new(#child_name);
            let mut nested_children: ::std::vec::Vec<::wacore_binary::node::Node> =
                ::std::vec::Vec::new();
            #(#contributions)*
            #children_finish
            children.push(child_builder.build());
        }
    }
}

fn standalone_child_setter(info: &ChildFieldInfo) -> proc_macro2::TokenStream {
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
        ChildKind::RequiredSingle(elem_ty) => quote! {
            children.push(
                <#elem_ty as ::wacore::protocol::ProtocolNode>::into_node(self.#field_ident),
            );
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
        ChildKind::TextEnum(_) => quote! {
            if let Some(value) = self.#field_ident {
                children.push(
                    ::wacore_binary::builder::NodeBuilder::new(#child_name)
                        .string_content(value.as_str())
                        .build(),
                );
            }
        },
        ChildKind::Presence => quote! {
            if self.#field_ident {
                children.push(::wacore_binary::builder::NodeBuilder::new(#child_name).build());
            }
        },
        ChildKind::PresencePair { pair } => quote! {
            if ::wacore::protocol::derive_support::PresencePair::allows_first(
                &self.#field_ident,
            ) {
                children.push(::wacore_binary::builder::NodeBuilder::new(#pair).build());
            }
            if ::wacore::protocol::derive_support::PresencePair::allows_second(
                &self.#field_ident,
            ) {
                children.push(::wacore_binary::builder::NodeBuilder::new(#child_name).build());
            }
        },
        // Merged shapes are emitted by child_group_setter, never here.
        ChildKind::Attr(_) | ChildKind::TextChild { .. } => quote! {},
        ChildKind::NestedEquals {
            nested,
            attr,
            value,
        } => quote! {
            if self.#field_ident {
                children.push(
                    ::wacore_binary::builder::NodeBuilder::new(#child_name)
                        .children([
                            ::wacore_binary::builder::NodeBuilder::new(#nested)
                                .attr(#attr, #value)
                                .build(),
                        ])
                        .build(),
                );
            }
        },
        ChildKind::Bytes {
            be_width, optional, ..
        } => match (be_width, optional) {
            (Some(width), _) => {
                let start = 4 - width;
                let maximum = (1u64 << (8 * width)) - 1;
                quote! {
                    debug_assert!(
                        u64::from(self.#field_ident) <= #maximum,
                        "be_u32 id exceeds its wire width"
                    );
                    children.push(
                        ::wacore_binary::builder::NodeBuilder::new(#child_name)
                            .bytes(self.#field_ident.to_be_bytes()[#start..].to_vec())
                            .build(),
                    );
                }
            }
            (None, true) => quote! {
                if let Some(bytes) = self.#field_ident {
                    children.push(
                        ::wacore_binary::builder::NodeBuilder::new(#child_name)
                            .bytes(
                                ::wacore::protocol::derive_support::ProtocolBytes::into_protocol_bytes(bytes),
                            )
                            .build(),
                    );
                }
            },
            (None, false) => quote! {
                children.push(
                    ::wacore_binary::builder::NodeBuilder::new(#child_name)
                        .bytes(
                            ::wacore::protocol::derive_support::ProtocolBytes::into_protocol_bytes(
                                self.#field_ident,
                            ),
                        )
                        .build(),
                );
            },
        },
        ChildKind::DynamicTags => quote! {
            if !self.#field_ident.is_empty() {
                children.push(
                    ::wacore_binary::builder::NodeBuilder::new(#child_name)
                        .children(
                            self.#field_ident
                                .into_iter()
                                .map(|tag| {
                                    ::wacore_binary::builder::NodeBuilder::new_dynamic(tag).build()
                                }),
                        )
                        .build(),
                );
            }
        },
        ChildKind::With { emit, .. } => quote! {
            children.extend(#emit(self.#field_ident));
        },
    }
}

/// Generate `Default` when every field can default; the declaration
/// carries each field's default, so the impl cannot drift from it.
pub(crate) fn default_impl(
    name: &syn::Ident,
    config: &ProtocolConfig,
    field_infos: &[FieldInfo],
) -> proc_macro2::TokenStream {
    if config.no_default {
        return quote! {};
    }
    let mut default_fields = Vec::with_capacity(field_infos.len());
    for field in field_infos {
        let field_ident = field.ident();
        let value = match field {
            FieldInfo::Attr(info) => {
                let Some(value) = attr_default(info) else {
                    return quote! {};
                };
                value
            }
            FieldInfo::Child(info) => match &info.kind {
                ChildKind::Many(_) | ChildKind::DynamicTags => {
                    quote! { ::std::vec::Vec::new() }
                }
                ChildKind::OptionalSingle(_)
                | ChildKind::Text
                | ChildKind::TextEnum(_)
                | ChildKind::TextChild { .. } => quote! { None },
                ChildKind::Presence | ChildKind::NestedEquals { .. } => quote! { false },
                ChildKind::Attr(attr_info) => {
                    if attr_info.equals.is_some() {
                        quote! { false }
                    } else if info.field_optional {
                        quote! { None }
                    } else if attr_info.attr_type == AttrType::Bool {
                        let value = attr_info.default.as_deref() == Some("true");
                        quote! { #value }
                    } else {
                        return quote! {};
                    }
                }
                ChildKind::Bytes { optional, .. } => {
                    if *optional {
                        quote! { None }
                    } else {
                        return quote! {};
                    }
                }
                ChildKind::With { .. } | ChildKind::PresencePair { .. } => {
                    quote! { ::core::default::Default::default() }
                }
                ChildKind::RequiredSingle(_) => return quote! {},
            },
            FieldInfo::Content(_) => quote! { None },
        };
        default_fields.push(quote! { #field_ident: #value });
    }
    quote! {
        impl ::core::default::Default for #name {
            fn default() -> Self {
                Self {
                    #(#default_fields),*
                }
            }
        }
    }
}

fn attr_default(info: &AttrFieldInfo) -> Option<proc_macro2::TokenStream> {
    if info.flatten || info.optional {
        // An optional field with a default defaults to that default,
        // matching what parsing a missing attribute produces.
        return match (&info.attr_type, &info.default) {
            (AttrType::U64 | AttrType::U32, Some(literal)) => {
                let value: u64 = literal.parse().expect("validated numeric default");
                Some(quote! { Some(#value as _) })
            }
            (AttrType::I32, Some(literal)) => {
                let value: i32 = literal.parse().expect("validated numeric default");
                Some(quote! { Some(#value) })
            }
            (AttrType::I64, Some(literal)) => {
                let value: i64 = literal.parse().expect("validated numeric default");
                Some(quote! { Some(#value) })
            }
            (AttrType::StringEnum, Some(default)) => Some(quote! {
                Some(::wacore::protocol::parse_string_enum(#default)
                    .expect("invalid default for StringEnum field"))
            }),
            (AttrType::Bool, Some(default)) => {
                let value = default == "true";
                Some(quote! { Some(#value) })
            }
            (AttrType::String, Some(default)) => Some(quote! { Some(#default.into()) }),
            (_, Some(_)) => None,
            (_, None) => Some(quote! { None }),
        };
    }
    match (&info.attr_type, &info.default) {
        (AttrType::U64 | AttrType::U32, Some(literal)) => {
            let value: u64 = literal.parse().expect("validated numeric default");
            Some(quote! { #value as _ })
        }
        (AttrType::I32, Some(literal)) => {
            let value: i32 = literal.parse().expect("validated numeric default");
            Some(quote! { #value })
        }
        (AttrType::I64, Some(literal)) => {
            let value: i64 = literal.parse().expect("validated numeric default");
            Some(quote! { #value })
        }
        (AttrType::String, Some(default)) => Some(quote! { #default.into() }),
        (AttrType::StringEnum, Some(default)) => Some(quote! {
            ::wacore::protocol::parse_string_enum(#default)
                .expect("invalid default for StringEnum field")
        }),
        (AttrType::StringEnum, None) => Some(quote! { ::core::default::Default::default() }),
        (AttrType::Bool, default) => {
            let value = default.as_deref() == Some("true");
            Some(quote! { #value })
        }
        _ => None,
    }
}
