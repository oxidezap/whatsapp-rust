//! Enum expansion for the `ProtocolNode` derive: a variant per child
//! tag (`<ib><unified_session/></ib>`), or a variant per discriminating
//! attribute (`<prop config_code=...>` vs `<prop event_code=...>`).

use quote::quote;

use crate::node::{const_attr_setter, tag_check};
use crate::node_config::ProtocolConfig;
use crate::node_emit::const_child_setter;

struct VariantInfo {
    ident: syn::Ident,
    field_ty: syn::Type,
    child_tag: Option<String>,
    attr: Option<String>,
}

fn variant_info(variant: &syn::Variant) -> Result<VariantInfo, syn::Error> {
    let syn::Fields::Unnamed(fields) = &variant.fields else {
        return Err(syn::Error::new_spanned(
            variant,
            "ProtocolNode enum variants carry one unnamed field",
        ));
    };
    if fields.unnamed.len() != 1 {
        return Err(syn::Error::new_spanned(
            variant,
            "ProtocolNode enum variants carry one unnamed field",
        ));
    }
    let field_ty = fields
        .unnamed
        .first()
        .expect("one field checked")
        .ty
        .clone();
    let mut child_tag = None;
    let mut attr = None;
    for attribute in &variant.attrs {
        if attribute.path().is_ident("child") {
            attribute.parse_nested_meta(|meta| {
                if meta.path.is_ident("name") {
                    child_tag = Some(meta.value()?.parse::<syn::LitStr>()?.value());
                    Ok(())
                } else {
                    Err(meta.error("unknown child option"))
                }
            })?;
        } else if attribute.path().is_ident("protocol") {
            attribute.parse_nested_meta(|meta| {
                if meta.path.is_ident("attr") {
                    attr = Some(meta.value()?.parse::<syn::LitStr>()?.value());
                    Ok(())
                } else {
                    Err(meta.error("unknown protocol option"))
                }
            })?;
        }
    }
    if child_tag.is_none() && attr.is_none() {
        return Err(syn::Error::new_spanned(
            variant,
            "ProtocolNode enum variant requires #[child(name = \"...\")] or #[protocol(attr = \"...\")]",
        ));
    }
    if child_tag.is_some() && attr.is_some() {
        return Err(syn::Error::new_spanned(
            variant,
            "ProtocolNode enum variant takes one discriminator, not both",
        ));
    }
    Ok(VariantInfo {
        ident: variant.ident.clone(),
        field_ty,
        child_tag,
        attr,
    })
}

pub(crate) fn expand_enum(
    input: &syn::DeriveInput,
    config: &ProtocolConfig,
    data: &syn::DataEnum,
) -> proc_macro2::TokenStream {
    let name = &input.ident;
    let tag = match config.require_tag(name) {
        Ok(tag) => tag,
        Err(error) => return error.to_compile_error(),
    };
    let variants: Vec<VariantInfo> = match data.variants.iter().map(variant_info).collect() {
        Ok(variants) => variants,
        Err(error) => return error.to_compile_error(),
    };
    let error_ty = &config.error_ty;
    let discriminated = variants.iter().all(|variant| variant.attr.is_some());
    let child_variants = variants.iter().all(|variant| variant.child_tag.is_some());
    if variants.is_empty() || (!discriminated && !child_variants) {
        return syn::Error::new_spanned(
            name,
            "ProtocolNode enum variants must all use #[child(...)] or all use #[protocol(attr = ...)]",
        )
        .to_compile_error();
    }

    let mut discriminators: Vec<&str> = Vec::new();
    for variant in &variants {
        let discriminator = variant
            .child_tag
            .as_deref()
            .or(variant.attr.as_deref())
            .expect("discriminator checked");
        if discriminators.contains(&discriminator) {
            return syn::Error::new_spanned(
                &variant.ident,
                format!("duplicate variant discriminator `{discriminator}`"),
            )
            .to_compile_error();
        }
        discriminators.push(discriminator);
    }

    let tag_check = tag_check(config, &tag);
    // Constant attributes/children belong to the wrapper the enum
    // emits; a discriminated enum forwards the variant node, so
    // constants there would have no wrapper to attach to.
    let const_attr_setters: Vec<_> = config.const_attrs.iter().map(const_attr_setter).collect();
    let const_children: Vec<_> = config
        .const_children
        .iter()
        .map(const_child_setter)
        .collect();
    if discriminated
        && (!const_attr_setters.is_empty() || !const_children.is_empty() || config.empty_children)
    {
        return syn::Error::new_spanned(
            name,
            "const_attr, const_child and empty_children require a child-tag enum wrapper",
        )
        .to_compile_error();
    }
    if config
        .const_children
        .iter()
        .any(|child| child.after.is_some())
    {
        return syn::Error::new_spanned(
            name,
            "const_child after requires a named child field, which enums do not have",
        )
        .to_compile_error();
    }
    let validate_call = match &config.validate_method {
        Some(method) => quote! { value.#method()?; },
        None => quote! {},
    };

    let (into_node, parse) = if child_variants {
        let arms = variants.iter().map(|variant| {
            let ident = &variant.ident;
            quote! {
                Self::#ident(value) => {
                    let mut builder = ::wacore_binary::builder::NodeBuilder::new(#tag);
                    #(#const_attr_setters)*
                    let mut children: ::std::vec::Vec<::wacore_binary::node::Node> =
                        ::std::vec![::wacore::protocol::ProtocolNode::into_node(value)];
                    #(#const_children)*
                    builder.children(children).build()
                }
            }
        });
        let checks = variants.iter().map(|variant| {
            let ident = &variant.ident;
            let field_ty = &variant.field_ty;
            let child_tag = variant.child_tag.as_deref().expect("child variant");
            quote! {
                if child.tag == #child_tag {
                    let value = Self::#ident(
                        <#field_ty as ::wacore::protocol::ProtocolNode>::try_from_node_ref(child)
                            .map_err(<#error_ty as ::core::convert::From<<#field_ty as ::wacore::protocol::ProtocolNode>::Error>>::from)?,
                    );
                    #validate_call
                    return Ok(value);
                }
            }
        });
        (
            quote! { match self { #(#arms),* } },
            quote! {
                #tag_check
                if let Some(children) = node.children() {
                    for child in children {
                        #(#checks)*
                    }
                }
                Err(<#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
                    #tag,
                    ::wacore::protocol::ProtocolNodeError::MissingChild { tag: #tag },
                ))
            },
        )
    } else {
        let arms = variants.iter().map(|variant| {
            let ident = &variant.ident;
            quote! {
                Self::#ident(value) => ::wacore::protocol::ProtocolNode::into_node(value)
            }
        });
        let presence = variants.iter().map(|variant| {
            let attr = variant.attr.as_deref().expect("discriminated variant");
            quote! { node.attrs().optional_string(#attr).is_some() }
        });
        let checks = variants.iter().enumerate().map(|(index, variant)| {
            let ident = &variant.ident;
            let field_ty = &variant.field_ty;
            quote! {
                if present[#index] {
                    let value = Self::#ident(
                        <#field_ty as ::wacore::protocol::ProtocolNode>::try_from_node_ref(node)
                            .map_err(<#error_ty as ::core::convert::From<<#field_ty as ::wacore::protocol::ProtocolNode>::Error>>::from)?,
                    );
                    #validate_call
                    return Ok(value);
                }
            }
        });
        (
            quote! { match self { #(#arms),* } },
            quote! {
                #tag_check
                let present = [#(#presence),*];
                match present.iter().filter(|present| **present).count() {
                    0 => Err(<#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
                        #tag,
                        ::wacore::protocol::ProtocolNodeError::MissingVariant {
                            tag: #tag,
                            attrs: ::std::format!("{:?}", node.attrs),
                        },
                    )),
                    1 => {
                        #(#checks)*
                        unreachable!("exactly one variant attribute is present")
                    }
                    _ => Err(<#error_ty as ::wacore::protocol::ProtocolNodeErrorFactory>::from_node_error(
                        #tag,
                        ::wacore::protocol::ProtocolNodeError::AmbiguousVariant {
                            tag: #tag,
                            attrs: ::std::format!("{:?}", node.attrs),
                        },
                    )),
                }
            },
        )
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
                #parse
            }
        }
    }
}
