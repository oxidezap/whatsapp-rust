use quote::quote;
use syn::{DeriveInput, Fields};

use crate::node_config::is_option_type;
use crate::wire::{VariantInfo, VariantWire, field_has_wire_skip, read_variant};

pub(crate) fn expand_wire_enum_tagged(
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
