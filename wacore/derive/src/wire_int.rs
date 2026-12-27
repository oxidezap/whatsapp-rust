use quote::quote;
use syn::Fields;

use crate::wire::{VariantInfo, VariantWire, read_variant};

pub(crate) fn expand_wire_enum_int(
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
