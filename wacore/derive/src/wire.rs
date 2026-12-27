use syn::{Data, DeriveInput, Fields};

pub(crate) fn expand(input: DeriveInput) -> proc_macro2::TokenStream {
    let variants = match &input.data {
        Data::Enum(e) => e.variants.clone(),
        _ => {
            return syn::Error::new_spanned(&input.ident, "WireEnum can only be derived for enums")
                .to_compile_error();
        }
    };

    let cfg = match parse_enum_level_wire(&input.attrs) {
        Ok(c) => c,
        Err(e) => return e.to_compile_error(),
    };

    match cfg.kind {
        WireKind::IntTagged => crate::wire_int::expand_wire_enum_int(&input.ident, &variants),
        WireKind::StringTagged {
            discriminator,
            content,
        } => crate::wire_tagged::expand_wire_enum_tagged(
            &input,
            &variants,
            &discriminator,
            content.as_deref(),
        ),
        WireKind::UnitString => crate::wire_unit::expand_wire_enum_unit(&input.ident, &variants),
    }
}

pub(crate) enum WireKind {
    UnitString,
    StringTagged {
        discriminator: String,
        content: Option<String>,
    },
    IntTagged,
}

pub(crate) struct WireEnumCfg {
    pub(crate) kind: WireKind,
}

pub(crate) fn parse_enum_level_wire(attrs: &[syn::Attribute]) -> syn::Result<WireEnumCfg> {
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

pub(crate) enum VariantWire {
    Str(String),
    Int(i32),
}

pub(crate) struct VariantInfo {
    pub(crate) ident: syn::Ident,
    pub(crate) fields: Fields,
    pub(crate) wire: Option<VariantWire>,
    pub(crate) aliases: Vec<String>,
    pub(crate) is_default: bool,
    pub(crate) is_fallback: bool,
}

pub(crate) fn read_variant(v: &syn::Variant) -> syn::Result<VariantInfo> {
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

pub(crate) fn field_has_wire_skip(attrs: &[syn::Attribute]) -> bool {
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
