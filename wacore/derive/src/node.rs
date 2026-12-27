//! Struct expansion for the `ProtocolNode` derive. Field declaration
//! order is wire order: attributes emit in declaration order, children
//! emit in declaration order, and parsing evaluates fields in
//! declaration order so error precedence follows the declaration.

use quote::{format_ident, quote};
use syn::{Data, DeriveInput, Fields};

use crate::node_config::{
    AttrFieldInfo, ChildFieldInfo, ContentFieldInfo, ProtocolConfig, boxed_inner_type,
    extract_attr_info, extract_child_info, extract_content_info, extract_protocol_config,
};
use crate::node_emit::{child_group_setters, default_impl};
use crate::node_field::{attr_parser, attr_setter, child_parser};

pub(crate) enum FieldInfo {
    Attr(AttrFieldInfo),
    Child(ChildFieldInfo),
    Content(ContentFieldInfo),
}

impl FieldInfo {
    pub(crate) fn ident(&self) -> &syn::Ident {
        match self {
            Self::Attr(info) => &info.field_ident,
            Self::Child(info) => &info.field_ident,
            Self::Content(info) => &info.field_ident,
        }
    }
}

pub(crate) fn expand(input: DeriveInput) -> proc_macro2::TokenStream {
    let config = match extract_protocol_config(&input.attrs) {
        Ok(Some(config)) => config,
        Ok(None) => {
            return syn::Error::new_spanned(
                &input.ident,
                "ProtocolNode requires #[protocol(tag = \"...\")]",
            )
            .to_compile_error();
        }
        Err(error) => return error.to_compile_error(),
    };
    if let Err(error) = validate_container(&input, &config) {
        return error.to_compile_error();
    }
    match &input.data {
        Data::Struct(data) => expand_struct(&input, &config, data),
        Data::Enum(data) => crate::node_enum::expand_enum(&input, &config, data),
        Data::Union(_) => syn::Error::new_spanned(
            &input.ident,
            "ProtocolNode can only be derived for structs and enums",
        )
        .to_compile_error(),
    }
}

fn validate_container(input: &DeriveInput, config: &ProtocolConfig) -> Result<(), syn::Error> {
    let reject = |message: &str| Err(syn::Error::new_spanned(&input.ident, message.to_string()));
    if config.transparent && config.attrs_only {
        return reject("transparent and attrs are mutually exclusive");
    }
    if config.transparent
        && (config.tag.is_some()
            || !config.aliases.is_empty()
            || config.any_tag
            || config.empty_children
            || config.validate_method.is_some()
            || config.no_default
            || !config.const_attrs.is_empty()
            || !config.const_children.is_empty())
    {
        return reject("transparent takes only the error option");
    }
    if config.attrs_only
        && (config.tag.is_some()
            || !config.aliases.is_empty()
            || config.any_tag
            || config.empty_children
            || config.validate_method.is_some()
            || !config.const_attrs.is_empty()
            || !config.const_children.is_empty())
    {
        return reject("attrs takes only the error and no_default options");
    }
    if matches!(input.data, Data::Enum(_)) && config.no_default {
        return reject("no_default does not apply to enums: no Default is generated");
    }
    Ok(())
}

/// The tag policy every shape shares: `any_tag` parses any tag,
/// `alias` adds accepted tags, emission always uses `tag`.
pub(crate) fn tag_check(config: &ProtocolConfig, tag: &str) -> proc_macro2::TokenStream {
    if config.any_tag {
        return quote! {};
    }
    let error_ty = &config.error_ty;
    let aliases = &config.aliases;
    quote! {
        if node.tag != #tag #( && node.tag != #aliases)* {
            return Err(<#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
                #tag,
                ::wacore::protocol::unexpected_tag_error(#tag, node.tag.as_ref()),
            ));
        }
    }
}

fn expand_struct(
    input: &DeriveInput,
    config: &ProtocolConfig,
    data: &syn::DataStruct,
) -> proc_macro2::TokenStream {
    let name = &input.ident;
    if config.transparent {
        return expand_transparent(input, config, data);
    }
    let fields = match &data.fields {
        Fields::Named(fields) => &fields.named,
        Fields::Unit => {
            return match config.require_tag(name) {
                Ok(tag) => generate_empty_impl(name, &tag, config),
                Err(error) => error.to_compile_error(),
            };
        }
        Fields::Unnamed(_) => {
            return syn::Error::new_spanned(
                name,
                "ProtocolNode only supports named fields or unit structs",
            )
            .to_compile_error();
        }
    };

    let mut field_infos = Vec::with_capacity(fields.len());
    for field in fields {
        let parsed = (
            extract_attr_info(field),
            extract_child_info(field),
            extract_content_info(field),
        );
        match parsed {
            (Ok(Some(attr)), Ok(None), Ok(None)) => field_infos.push(FieldInfo::Attr(attr)),
            (Ok(None), Ok(Some(child)), Ok(None)) => field_infos.push(FieldInfo::Child(child)),
            (Ok(None), Ok(None), Ok(Some(content))) => {
                field_infos.push(FieldInfo::Content(content));
            }
            (Ok(None), Ok(None), Ok(None)) => {
                return syn::Error::new_spanned(
                    field,
                    "ProtocolNode field requires #[attr(...)], #[child(...)] or #[content(...)]",
                )
                .to_compile_error();
            }
            (Err(error), _, _) | (_, Err(error), _) | (_, _, Err(error)) => {
                return error.to_compile_error();
            }
            _ => {
                return syn::Error::new_spanned(
                    field,
                    "field cannot carry more than one of #[attr(...)], #[child(...)] and #[content(...)]",
                )
                .to_compile_error();
            }
        }
    }

    if config.attrs_only {
        return expand_attrs_only(name, config, fields, &field_infos);
    }
    let tag = match config.require_tag(name) {
        Ok(tag) => tag,
        Err(error) => return error.to_compile_error(),
    };
    if let Err(error) = validate_infallible(name, config, &field_infos) {
        return error.to_compile_error();
    }
    let has_children = field_infos
        .iter()
        .any(|field| matches!(field, FieldInfo::Child(_)))
        || !config.const_children.is_empty();
    let has_content = field_infos
        .iter()
        .any(|field| matches!(field, FieldInfo::Content(_)));
    if has_children && has_content {
        return syn::Error::new_spanned(
            name,
            "ProtocolNode cannot combine #[content(...)] with child fields",
        )
        .to_compile_error();
    }
    if let Err(error) = validate_struct(name, config, &field_infos) {
        return error.to_compile_error();
    }
    if let Err(error) = validate_child_groups(name, &field_infos) {
        return error.to_compile_error();
    }

    let error_ty = &config.error_ty;
    let builder = format_ident!("builder");
    let mut attr_setters = Vec::new();
    for const_attr in config.const_attrs.iter().filter(|attr| attr.first) {
        attr_setters.push(const_attr_setter(const_attr));
    }
    for field in &field_infos {
        if let FieldInfo::Attr(info) = field {
            attr_setters.push(attr_setter(info, &builder, false));
        }
    }
    for const_attr in config.const_attrs.iter().filter(|attr| !attr.first) {
        attr_setters.push(const_attr_setter(const_attr));
    }

    let child_setters = child_group_setters(config, &field_infos);
    let content_setter = field_infos.iter().find_map(|field| match field {
        FieldInfo::Content(info) => {
            let field_ident = &info.field_ident;
            Some(quote! {
                if let Some(bytes) = self.#field_ident {
                    builder = builder.bytes(::core::convert::AsRef::<[u8]>::as_ref(&bytes).to_vec());
                }
            })
        }
        _ => None,
    });

    let into_node_body = if has_children || config.empty_children {
        let children_finish = if config.empty_children {
            quote! { builder = builder.children(children); }
        } else {
            quote! {
                if !children.is_empty() {
                    builder = builder.children(children);
                }
            }
        };
        quote! {
            let mut builder = ::wacore_binary::builder::NodeBuilder::new(#tag);
            #(#attr_setters)*
            let mut children: ::std::vec::Vec<::wacore_binary::node::Node> =
                ::std::vec::Vec::new();
            #(#child_setters)*
            #children_finish
            builder.build()
        }
    } else {
        quote! {
            let mut builder = ::wacore_binary::builder::NodeBuilder::new(#tag);
            #(#attr_setters)*
            #content_setter
            builder.build()
        }
    };

    let field_parsers: Vec<_> = field_infos
        .iter()
        .map(|field| {
            let field_ident = field.ident();
            let parser = match field {
                FieldInfo::Attr(info) if info.flatten => flatten_parser(info, fields, error_ty),
                FieldInfo::Attr(info) => {
                    attr_parser(info, &quote!(node), &tag, error_ty, config.custom_error)
                }
                FieldInfo::Child(info) => child_parser(info, &tag, error_ty),
                FieldInfo::Content(_) => {
                    quote! {
                        ::wacore::protocol::derive_support::optional_content_bytes(node)
                            .map(|bytes| {
                                let actual = bytes.len();
                                ::core::convert::TryFrom::try_from(bytes).map_err(|_| {
                                    <#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
                                        #tag,
                                        ::wacore::protocol::ProtocolNodeError::InvalidLength {
                                            tag: #tag,
                                            expected: actual,
                                            actual,
                                        },
                                    )
                                })
                            })
                            .transpose()?
                    }
                }
            };
            quote! { #field_ident: #parser }
        })
        .collect();

    let tag_check = tag_check(config, &tag);
    let validate_call = match &config.validate_method {
        Some(method) => quote! { value.#method()?; },
        None => quote! {},
    };
    let default_impl = default_impl(name, config, &field_infos);

    quote! {
        impl ::wacore::protocol::ProtocolNode for #name {
            type Error = #error_ty;

            fn tag(&self) -> &'static str {
                #tag
            }

            fn into_node(self) -> ::wacore_binary::node::Node {
                #into_node_body
            }

            fn try_from_node_ref(
                node: &::wacore_binary::node::NodeRef<'_>,
            ) -> ::core::result::Result<Self, Self::Error> {
                #tag_check
                let value = Self {
                    #(#field_parsers),*
                };
                #validate_call
                Ok(value)
            }
        }

        #default_impl
    }
}

fn validate_struct(
    name: &syn::Ident,
    config: &ProtocolConfig,
    field_infos: &[FieldInfo],
) -> Result<(), syn::Error> {
    let contents = field_infos
        .iter()
        .filter(|field| matches!(field, FieldInfo::Content(_)))
        .count();
    if contents > 1 {
        return Err(syn::Error::new_spanned(
            name,
            "ProtocolNode takes at most one #[content(...)] field",
        ));
    }
    if contents == 1 && config.empty_children {
        return Err(syn::Error::new_spanned(
            name,
            "empty_children cannot combine with #[content(...)]",
        ));
    }
    // One wire name, one field: a duplicate attribute (or an alias
    // colliding with another field) would emit twice and parse once.
    let mut wire_names: Vec<&str> = Vec::new();
    for const_attr in &config.const_attrs {
        wire_names.push(&const_attr.name);
    }
    for field in field_infos {
        if let FieldInfo::Attr(info) = field
            && !info.flatten
        {
            for wire_name in std::iter::once(info.attr_name.as_str()).chain(info.alias.as_deref()) {
                if wire_names.contains(&wire_name) {
                    return Err(syn::Error::new_spanned(
                        &info.field_ident,
                        format!("duplicate attribute name `{wire_name}`"),
                    ));
                }
                wire_names.push(wire_name);
            }
        }
    }
    for const_child in &config.const_children {
        if let Some(after) = &const_child.after
            && !field_infos
                .iter()
                .any(|field| matches!(field, FieldInfo::Child(info) if &info.field_ident == after))
        {
            return Err(syn::Error::new_spanned(
                name,
                format!("const_child after = \"{after}\" names no child field"),
            ));
        }
    }
    for field in field_infos {
        if let FieldInfo::Child(info) = field
            && let Some(requires) = &info.requires
            && (requires == &info.field_ident
                || !field_infos
                    .iter()
                    .any(|sibling| sibling.ident() == requires))
        {
            return Err(syn::Error::new_spanned(
                &info.field_ident,
                format!("requires = \"{requires}\" must name a sibling field"),
            ));
        }
    }
    Ok(())
}

pub(crate) fn const_attr_setter(
    const_attr: &crate::node_config::ConstAttr,
) -> proc_macro2::TokenStream {
    let attr_name = &const_attr.name;
    match (&const_attr.value, &const_attr.value_const) {
        (Some(value), _) => quote! { builder = builder.attr(#attr_name, #value); },
        (None, Some(value_const)) => {
            quote! { builder = builder.attr(#attr_name, #value_const); }
        }
        (None, None) => quote! {},
    }
}

/// Fields sharing a child tag merge into one emitted child, which
/// only the contribution shapes can do; anything else sharing a tag
/// would emit a second child with the same tag.
fn validate_child_groups(name: &syn::Ident, field_infos: &[FieldInfo]) -> Result<(), syn::Error> {
    use crate::node_config::ChildKind;
    let mut groups: Vec<(&str, usize)> = Vec::new();
    for field in field_infos {
        let FieldInfo::Child(info) = field else {
            continue;
        };
        match groups.iter_mut().find(|(tag, _)| *tag == info.child_name) {
            Some((_, count)) => *count += 1,
            None => groups.push((&info.child_name, 1)),
        }
    }
    for field in field_infos {
        let FieldInfo::Child(info) = field else {
            continue;
        };
        let shared = groups
            .iter()
            .any(|(tag, count)| *tag == info.child_name && *count > 1);
        if shared
            && !matches!(
                info.kind,
                ChildKind::Presence
                    | ChildKind::PresencePair { .. }
                    | ChildKind::Attr(_)
                    | ChildKind::TextChild { .. }
                    | ChildKind::DynamicTags
                    | ChildKind::Text
                    | ChildKind::TextEnum(_)
            )
        {
            return Err(syn::Error::new_spanned(
                name,
                "child fields sharing a tag must be presence, attr, text, text_child or dynamic_tags contributions",
            ));
        }
    }
    Ok(())
}

/// `Infallible` is a proof the parse cannot fail, so the derive only
/// accepts it where every field is lenient by construction.
fn validate_infallible(
    name: &syn::Ident,
    config: &ProtocolConfig,
    field_infos: &[FieldInfo],
) -> Result<(), syn::Error> {
    if !config.error_ty.to_string().contains("Infallible") {
        return Ok(());
    }
    let lenient = config.any_tag
        && config.validate_method.is_none()
        && field_infos.iter().all(|field| match field {
            // Only a lenient child list cannot fail: every other
            // shape (byte content, required single, attributes) has
            // a failure the Infallible factory cannot name.
            FieldInfo::Child(info) => {
                info.lenient
                    && info.max_len.is_none()
                    && matches!(
                        info.kind,
                        crate::node_config::ChildKind::Many(_)
                            | crate::node_config::ChildKind::OptionalSingle(_)
                    )
            }
            _ => false,
        });
    if lenient {
        Ok(())
    } else {
        Err(syn::Error::new_spanned(
            name,
            "error = \"Infallible\" requires any_tag and only lenient child fields",
        ))
    }
}

fn expand_transparent(
    input: &DeriveInput,
    config: &ProtocolConfig,
    data: &syn::DataStruct,
) -> proc_macro2::TokenStream {
    let name = &input.ident;
    let Fields::Named(fields) = &data.fields else {
        return syn::Error::new_spanned(name, "transparent ProtocolNode requires named fields")
            .to_compile_error();
    };
    if fields.named.len() != 1 {
        return syn::Error::new_spanned(name, "transparent ProtocolNode requires one field")
            .to_compile_error();
    }
    let field = fields.named.first().expect("one field checked");
    let field_ident = field.ident.as_ref().expect("named field");
    let field_ty = &field.ty;
    let error_ty = &config.error_ty;
    quote! {
        impl ::wacore::protocol::ProtocolNode for #name {
            type Error = #error_ty;

            fn tag(&self) -> &'static str {
                ::wacore::protocol::ProtocolNode::tag(&self.#field_ident)
            }

            fn into_node(self) -> ::wacore_binary::node::Node {
                ::wacore::protocol::ProtocolNode::into_node(self.#field_ident)
            }

            fn try_from_node_ref(
                node: &::wacore_binary::node::NodeRef<'_>,
            ) -> ::core::result::Result<Self, Self::Error> {
                Ok(Self {
                    #field_ident: <#field_ty as ::wacore::protocol::ProtocolNode>::try_from_node_ref(node)
                        .map_err(<#error_ty as ::core::convert::From<<#field_ty as ::wacore::protocol::ProtocolNode>::Error>>::from)?,
                })
            }
        }
    }
}

/// A flattened attribute group, present exactly when it differs
/// from its `Default` — the same rule in a node and in a group.
fn flatten_parser(
    info: &AttrFieldInfo,
    fields: &syn::punctuated::Punctuated<syn::Field, syn::token::Comma>,
    error_ty: &proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    let field_ident = &info.field_ident;
    let Some(group_ty) = fields
        .iter()
        .find(|candidate| candidate.ident.as_ref() == Some(field_ident))
        .and_then(|candidate| boxed_inner_type(&candidate.ty))
    else {
        return syn::Error::new_spanned(
            field_ident,
            "#[attr(flatten)] requires an Option<Box<Group>> field",
        )
        .to_compile_error();
    };
    quote! {
        {
            let group = <#group_ty as ::wacore::protocol::ProtocolAttrs>::from_node_ref(node)
                .map_err(<#error_ty as ::core::convert::From<<#group_ty as ::wacore::protocol::ProtocolAttrs>::Error>>::from)?;
            (group != ::core::default::Default::default())
                .then(|| ::std::boxed::Box::new(group))
        }
    }
}

fn expand_attrs_only(
    name: &syn::Ident,
    config: &ProtocolConfig,
    fields: &syn::punctuated::Punctuated<syn::Field, syn::token::Comma>,
    field_infos: &[FieldInfo],
) -> proc_macro2::TokenStream {
    let error_ty = &config.error_ty;
    let builder = format_ident!("builder");
    let mut setters = Vec::new();
    let mut parsers = Vec::new();
    for field in field_infos {
        let FieldInfo::Attr(info) = field else {
            return syn::Error::new_spanned(
                field.ident(),
                "#[protocol(attrs)] groups only support #[attr(...)] fields",
            )
            .to_compile_error();
        };
        setters.push(attr_setter(info, &builder, false));
        let field_ident = &info.field_ident;
        // The factory tag is empty: a group has no tag of its own, and
        // its error type records the attribute from the payload.
        let parser = if info.flatten {
            flatten_parser(info, fields, error_ty)
        } else {
            attr_parser(info, &quote!(node), "", error_ty, config.custom_error)
        };
        parsers.push(quote! { #field_ident: #parser });
    }
    let default_impl = default_impl(name, config, field_infos);
    quote! {
        impl ::wacore::protocol::ProtocolAttrs for #name {
            type Error = #error_ty;

            fn from_node_ref(
                node: &::wacore_binary::node::NodeRef<'_>,
            ) -> ::core::result::Result<Self, Self::Error> {
                Ok(Self {
                    #(#parsers),*
                })
            }

            fn apply_to_builder(
                self,
                mut builder: ::wacore_binary::builder::NodeBuilder,
            ) -> ::wacore_binary::builder::NodeBuilder {
                #(#setters)*
                builder
            }
        }

        #default_impl
    }
}

fn generate_empty_impl(
    name: &syn::Ident,
    tag: &str,
    config: &ProtocolConfig,
) -> proc_macro2::TokenStream {
    let error_ty = &config.error_ty;
    if config
        .const_children
        .iter()
        .any(|child| child.after.is_some())
    {
        return syn::Error::new_spanned(
            name,
            "const_child after requires a named child field, which unit structs do not have",
        )
        .to_compile_error();
    }
    let attr_setters: Vec<_> = config.const_attrs.iter().map(const_attr_setter).collect();
    let child_setters: Vec<_> = config
        .const_children
        .iter()
        .map(crate::node_emit::const_child_setter)
        .collect();
    let into_node = if child_setters.is_empty() && !config.empty_children {
        quote! {
            let mut builder = ::wacore_binary::builder::NodeBuilder::new(#tag);
            #(#attr_setters)*
            builder.build()
        }
    } else {
        let children_finish = if config.empty_children {
            quote! { builder = builder.children(children); }
        } else {
            quote! {
                if !children.is_empty() {
                    builder = builder.children(children);
                }
            }
        };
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
    let tag_check = tag_check(config, tag);
    let validate_call = match &config.validate_method {
        Some(method) => quote! { value.#method()?; },
        None => quote! {},
    };
    let default_impl = if config.no_default {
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

            fn try_from_node_ref(
                node: &::wacore_binary::node::NodeRef<'_>,
            ) -> ::core::result::Result<Self, Self::Error> {
                #tag_check
                let value = Self;
                #validate_call
                Ok(value)
            }
        }

        #default_impl
    }
}
