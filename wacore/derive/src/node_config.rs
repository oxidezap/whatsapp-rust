//! Attribute parsing for the `ProtocolNode` derive: the
//! `#[protocol(...)]` container config and the per-field
//! `#[attr(...)]` / `#[child(...)]` / `#[content(...)]` shapes.
//! Expansion lives in `node.rs` (structs) and `node_enum.rs` (enums).

use quote::quote;

/// One constant attribute or child the node always emits and never
/// parses (`protocol="1"` on `<props>`, `<type>[0x05]</type>` in a
/// pre-key bundle).
pub(crate) struct ConstAttr {
    pub(crate) name: String,
    /// A literal value, or a constant path with `value_const` so the
    /// emitted value cannot drift from the named constant.
    pub(crate) value: Option<String>,
    pub(crate) value_const: Option<syn::Path>,
    /// Emit before the field attributes instead of after them.
    pub(crate) first: bool,
}

pub(crate) struct ConstChild {
    pub(crate) name: String,
    pub(crate) bytes: Vec<u8>,
    /// Emit after this field's child instead of at the end.
    pub(crate) after: Option<syn::Ident>,
}

pub(crate) struct ProtocolConfig {
    pub(crate) tag: Option<String>,
    pub(crate) aliases: Vec<String>,
    pub(crate) error_ty: proc_macro2::TokenStream,
    pub(crate) custom_error: bool,
    pub(crate) empty_children: bool,
    pub(crate) validate_method: Option<syn::Ident>,
    pub(crate) no_default: bool,
    /// `#[protocol(attrs, ...)]`: derive `ProtocolAttrs` instead of
    /// `ProtocolNode` (a flattened attribute group, no tag of its own).
    pub(crate) attrs_only: bool,
    /// `#[protocol(transparent)]`: delegate to the single field.
    pub(crate) transparent: bool,
    /// `#[protocol(tag = "...", any_tag)]`: emit `tag`, parse any tag.
    pub(crate) any_tag: bool,
    pub(crate) const_attrs: Vec<ConstAttr>,
    pub(crate) const_children: Vec<ConstChild>,
}

impl ProtocolConfig {
    pub(crate) fn require_tag(&self, ident: &syn::Ident) -> Result<String, syn::Error> {
        self.tag.clone().ok_or_else(|| {
            syn::Error::new_spanned(ident, "ProtocolNode requires #[protocol(tag = \"...\")]")
        })
    }
}

fn parse_const_attr(meta: &syn::meta::ParseNestedMeta<'_>) -> Result<ConstAttr, syn::Error> {
    let mut name = None;
    let mut value = None;
    let mut value_const = None;
    let mut first = false;
    meta.parse_nested_meta(|inner| {
        if inner.path.is_ident("name") {
            name = Some(inner.value()?.parse::<syn::LitStr>()?.value());
        } else if inner.path.is_ident("value") {
            value = Some(inner.value()?.parse::<syn::LitStr>()?.value());
        } else if inner.path.is_ident("value_const") {
            let literal: syn::LitStr = inner.value()?.parse()?;
            value_const = Some(literal.parse()?);
        } else if inner.path.is_ident("first") {
            first = true;
        } else {
            return Err(inner.error("unknown const_attr option"));
        }
        Ok(())
    })?;
    match (name, value, value_const) {
        (Some(name), Some(value), None) => Ok(ConstAttr {
            name,
            value: Some(value),
            value_const: None,
            first,
        }),
        (Some(name), None, Some(value_const)) => Ok(ConstAttr {
            name,
            value: None,
            value_const: Some(value_const),
            first,
        }),
        _ => Err(meta.error("const_attr requires name and one of value or value_const")),
    }
}

fn parse_const_child(meta: &syn::meta::ParseNestedMeta<'_>) -> Result<ConstChild, syn::Error> {
    let mut name = None;
    let mut bytes = None;
    let mut after = None;
    meta.parse_nested_meta(|inner| {
        if inner.path.is_ident("name") {
            name = Some(inner.value()?.parse::<syn::LitStr>()?.value());
        } else if inner.path.is_ident("bytes") {
            let array: syn::ExprArray = inner.value()?.parse()?;
            let mut parsed = Vec::with_capacity(array.elems.len());
            for elem in &array.elems {
                let syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Int(int),
                    ..
                }) = elem
                else {
                    return Err(syn::Error::new_spanned(
                        elem,
                        "const_child bytes must be integer literals",
                    ));
                };
                parsed.push(int.base10_parse::<u8>()?);
            }
            bytes = Some(parsed);
        } else if inner.path.is_ident("after") {
            let value: syn::LitStr = inner.value()?.parse()?;
            after = Some(value.parse()?);
        } else {
            return Err(inner.error("unknown const_child option"));
        }
        Ok(())
    })?;
    match (name, bytes) {
        (Some(name), Some(bytes)) => Ok(ConstChild { name, bytes, after }),
        _ => Err(meta.error("const_child requires name and bytes")),
    }
}

pub(crate) fn extract_protocol_config(
    attrs: &[syn::Attribute],
) -> Result<Option<ProtocolConfig>, syn::Error> {
    for attr in attrs {
        if !attr.path().is_ident("protocol") {
            continue;
        }
        let mut config = ProtocolConfig {
            tag: None,
            aliases: Vec::new(),
            error_ty: quote!(::wacore::protocol::ProtocolNodeError),
            custom_error: false,
            empty_children: false,
            validate_method: None,
            no_default: false,
            attrs_only: false,
            transparent: false,
            any_tag: false,
            const_attrs: Vec::new(),
            const_children: Vec::new(),
        };
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("tag") {
                config.tag = Some(meta.value()?.parse::<syn::LitStr>()?.value());
            } else if meta.path.is_ident("alias") {
                config
                    .aliases
                    .push(meta.value()?.parse::<syn::LitStr>()?.value());
            } else if meta.path.is_ident("error") {
                let value: syn::LitStr = meta.value()?.parse()?;
                let path: syn::Path = value.parse()?;
                config.error_ty = quote!(#path);
                config.custom_error = true;
            } else if meta.path.is_ident("empty_children") {
                config.empty_children = true;
            } else if meta.path.is_ident("no_default") {
                config.no_default = true;
            } else if meta.path.is_ident("attrs") {
                config.attrs_only = true;
            } else if meta.path.is_ident("transparent") {
                config.transparent = true;
            } else if meta.path.is_ident("any_tag") {
                config.any_tag = true;
            } else if meta.path.is_ident("validate") {
                let value: syn::LitStr = meta.value()?.parse()?;
                config.validate_method = Some(value.parse()?);
            } else if meta.path.is_ident("const_attr") {
                config.const_attrs.push(parse_const_attr(&meta)?);
            } else if meta.path.is_ident("const_child") {
                config.const_children.push(parse_const_child(&meta)?);
            } else {
                return Err(meta.error("unknown protocol option"));
            }
            Ok(())
        })?;
        return Ok(Some(config));
    }
    Ok(None)
}

/// How one attribute value converts between wire text and the field.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttrType {
    String,
    Jid,
    /// A `WireEnum` unit-string type (`as_str()` / `ParseStringEnum`).
    StringEnum,
    U64,
    U32,
    I32,
    /// Parsed as `u64` and narrowed, so an overflowing value carries
    /// the offending number instead of a parse error.
    I64,
    /// Protocol boolean (`"1"`/`"true"`/... coercion).
    Bool,
}

pub(crate) struct AttrFieldInfo {
    pub(crate) field_ident: syn::Ident,
    pub(crate) attr_name: String,
    pub(crate) attr_type: AttrType,
    pub(crate) optional: bool,
    pub(crate) default: Option<String>,
    pub(crate) strict: bool,
    pub(crate) lenient: bool,
    /// Read this attribute when the primary name is absent; emit only
    /// the primary name.
    pub(crate) alias: Option<String>,
    /// Omit the attribute when the value equals the default.
    pub(crate) skip_default: bool,
    /// Upper bound for a `u32` field, as a constant expression.
    pub(crate) bounded: Option<syn::Expr>,
    /// `parse = "path"`: infallible `fn(&str) -> Field`.
    pub(crate) parse_fn: Option<syn::Path>,
    /// `try_parse = "path"`: `fn(&str) -> Result<Field, E>`, `E: Into<Error>`.
    pub(crate) try_parse_fn: Option<syn::Path>,
    /// `emit = "method"`: emit `field.method()` instead of the field.
    pub(crate) emit_method: Option<syn::Ident>,
    /// Bool field that is true only for the literal `"true"`.
    pub(crate) literal_true: bool,
    /// `#[attr(flatten)]`: an `Option<Box<Group>>` attribute group.
    pub(crate) flatten: bool,
    /// Child-attribute bool gated on one exact value (`equals`).
    pub(crate) equals: Option<String>,
}

pub(crate) fn extract_attr_info(field: &syn::Field) -> Result<Option<AttrFieldInfo>, syn::Error> {
    let Some(field_ident) = field.ident.clone() else {
        return Ok(None);
    };
    let is_optional = is_option_type(&field.ty);
    for attr in &field.attrs {
        if !attr.path().is_ident("attr") {
            continue;
        }
        let mut info = AttrFieldInfo {
            field_ident,
            attr_name: String::new(),
            attr_type: AttrType::String,
            optional: is_optional,
            default: None,
            strict: false,
            lenient: false,
            alias: None,
            skip_default: false,
            bounded: None,
            parse_fn: None,
            try_parse_fn: None,
            emit_method: None,
            literal_true: false,
            flatten: false,
            equals: None,
        };
        let mut name = None;
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("name") {
                name = Some(meta.value()?.parse::<syn::LitStr>()?.value());
            } else if meta.path.is_ident("default") {
                info.default = Some(meta.value()?.parse::<syn::LitStr>()?.value());
            } else if meta.path.is_ident("alias") {
                info.alias = Some(meta.value()?.parse::<syn::LitStr>()?.value());
            } else if meta.path.is_ident("jid") {
                info.attr_type = AttrType::Jid;
            } else if meta.path.is_ident("string_enum") {
                info.attr_type = AttrType::StringEnum;
            } else if meta.path.is_ident("u64") {
                info.attr_type = AttrType::U64;
            } else if meta.path.is_ident("u32") {
                info.attr_type = AttrType::U32;
            } else if meta.path.is_ident("i32") {
                info.attr_type = AttrType::I32;
            } else if meta.path.is_ident("i64") {
                info.attr_type = AttrType::I64;
            } else if meta.path.is_ident("bool") {
                info.attr_type = AttrType::Bool;
            } else if meta.path.is_ident("optional") {
                info.optional = true;
            } else if meta.path.is_ident("strict") {
                info.strict = true;
            } else if meta.path.is_ident("lenient") {
                info.lenient = true;
            } else if meta.path.is_ident("skip_default") {
                info.skip_default = true;
            } else if meta.path.is_ident("literal_true") {
                info.literal_true = true;
            } else if meta.path.is_ident("flatten") {
                info.flatten = true;
            } else if meta.path.is_ident("bounded") {
                let value: syn::LitStr = meta.value()?.parse()?;
                info.bounded = Some(value.parse()?);
            } else if meta.path.is_ident("parse") {
                let value: syn::LitStr = meta.value()?.parse()?;
                info.parse_fn = Some(value.parse()?);
            } else if meta.path.is_ident("try_parse") {
                let value: syn::LitStr = meta.value()?.parse()?;
                info.try_parse_fn = Some(value.parse()?);
            } else if meta.path.is_ident("emit") {
                let value: syn::LitStr = meta.value()?.parse()?;
                info.emit_method = Some(value.parse()?);
            } else {
                return Err(meta.error("unknown attr option"));
            }
            Ok(())
        })?;
        if info.flatten {
            return Ok(Some(info));
        }
        let Some(attr_name) = name else {
            return Err(syn::Error::new_spanned(
                attr,
                "missing required `name` in #[attr(...)]",
            ));
        };
        info.attr_name = attr_name;
        // The expansion carries a numeric default as a literal, so
        // reject one that cannot parse here, at the attribute.
        if let Some(literal) = &info.default {
            let (valid, type_name) = match info.attr_type {
                AttrType::U64 => (literal.parse::<u64>().is_ok(), "u64"),
                AttrType::U32 => (literal.parse::<u32>().is_ok(), "u32"),
                AttrType::I32 => (literal.parse::<i32>().is_ok(), "i32"),
                AttrType::I64 => (literal.parse::<i64>().is_ok(), "i64"),
                AttrType::Bool => (matches!(literal.as_str(), "true" | "false"), "bool"),
                _ => (true, ""),
            };
            if !valid {
                return Err(syn::Error::new_spanned(
                    attr,
                    format!("default `{literal}` is not a valid {type_name}"),
                ));
            }
        }
        return Ok(Some(info));
    }
    Ok(None)
}

/// The shape of one child field. Several fields may share a child tag
/// (a presence flag plus its attributes, a grouped `<description>`):
/// the derive merges them into one emitted child, gated by the
/// presence field when the group has one.
pub(crate) enum ChildKind {
    /// `Vec<T>`: every child with the tag.
    Many(syn::Type),
    /// `Option<T>`: at most one child with the tag.
    OptionalSingle(syn::Type),
    /// `T`: exactly one child with the tag.
    RequiredSingle(syn::Type),
    /// `Option<String>`: the child's text content.
    Text,
    /// `Option<T>`: the child's text content as a string enum.
    TextEnum(syn::Type),
    /// `bool`: whether the child is present.
    Presence,
    /// An enum over two presence children: `pair` is the first
    /// child tag, the field's own `name` the second. The field type
    /// implements `derive_support::PresencePair`.
    PresencePair { pair: String },
    /// One attribute of the child, converted like an `#[attr]` field.
    /// The field is `Option<_>` (child absent reads as `None`) or
    /// `bool` with `equals`.
    Attr(Box<AttrFieldInfo>),
    /// `bool`: a grandchild attribute equals a fixed value.
    NestedEquals {
        nested: String,
        attr: String,
        value: String,
    },
    /// `Option<String>`: text of a grandchild (`<description><body>`).
    TextChild { nested: String },
    /// Byte content of the child: `Vec<u8>`, `Option<Vec<u8>>`, or a
    /// big-endian `u32` when `be_width` is set.
    Bytes {
        be_width: Option<usize>,
        optional: bool,
        len: Option<usize>,
    },
    /// `Vec<String>`: tags of the child's children.
    DynamicTags,
    /// A named codec for shapes with no generic form: `parse` reads
    /// the field from the parent node, `emit` turns it into children.
    With { parse: syn::Path, emit: syn::Path },
}

pub(crate) struct ChildFieldInfo {
    pub(crate) field_ident: syn::Ident,
    pub(crate) child_name: String,
    pub(crate) kind: ChildKind,
    /// Also accept this child tag when parsing; emit `child_name`.
    pub(crate) alias: Option<String>,
    /// The child tag follows the parent's alias (`<communities>`
    /// carries `<community>` children where `<groups>` carries
    /// `<group>`).
    pub(crate) parent_alias: Option<String>,
    /// Read children from this container child when present.
    pub(crate) container: Option<String>,
    /// Skip children that fail to parse instead of erroring.
    pub(crate) lenient: bool,
    pub(crate) warn_target: Option<String>,
    /// Reject more than this many children, as a constant expression.
    pub(crate) max_len: Option<syn::Expr>,
    /// Emit this child group only when the named sibling field is true.
    pub(crate) requires: Option<syn::Ident>,
    /// The field itself is `Option<_>`.
    pub(crate) field_optional: bool,
}

pub(crate) fn extract_child_info(field: &syn::Field) -> Result<Option<ChildFieldInfo>, syn::Error> {
    let Some(field_ident) = field.ident.clone() else {
        return Ok(None);
    };
    for attr in &field.attrs {
        if !attr.path().is_ident("child") {
            continue;
        }
        let mut name = None;
        let mut alias = None;
        let mut parent_alias = None;
        let mut container = None;
        let mut lenient = false;
        let mut warn_target = None;
        let mut max_len = None;
        let mut requires = None;
        let mut text = false;
        let mut text_enum = false;
        let mut presence = false;
        let mut presence_pair = None;
        let mut dynamic_tags = false;
        let mut bytes = false;
        let mut be_width = None;
        let mut bytes_len = None;
        let mut nested = None;
        let mut text_child = None;
        let mut with_parse = None;
        let mut with_emit = None;
        // Child-attribute conversion, shared with #[attr(...)].
        let mut child_attr: Option<AttrFieldInfo> = None;
        let mut equals = None;
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("name") {
                name = Some(meta.value()?.parse::<syn::LitStr>()?.value());
            } else if meta.path.is_ident("alias") {
                alias = Some(meta.value()?.parse::<syn::LitStr>()?.value());
            } else if meta.path.is_ident("parent_alias") {
                parent_alias = Some(meta.value()?.parse::<syn::LitStr>()?.value());
            } else if meta.path.is_ident("container") {
                container = Some(meta.value()?.parse::<syn::LitStr>()?.value());
            } else if meta.path.is_ident("lenient") {
                lenient = true;
            } else if meta.path.is_ident("warn") {
                warn_target = Some(meta.value()?.parse::<syn::LitStr>()?.value());
            } else if meta.path.is_ident("max_len") {
                let value: syn::LitStr = meta.value()?.parse()?;
                max_len = Some(value.parse()?);
            } else if meta.path.is_ident("requires") {
                let value: syn::LitStr = meta.value()?.parse()?;
                requires = Some(value.parse()?);
            } else if meta.path.is_ident("text") {
                text = true;
            } else if meta.path.is_ident("text_enum") {
                text_enum = true;
            } else if meta.path.is_ident("presence") {
                presence = true;
            } else if meta.path.is_ident("presence_pair") {
                presence_pair = Some(meta.value()?.parse::<syn::LitStr>()?.value());
            } else if meta.path.is_ident("dynamic_tags") {
                dynamic_tags = true;
            } else if meta.path.is_ident("bytes") {
                bytes = true;
            } else if meta.path.is_ident("be_u32") {
                let value: syn::LitInt = meta.value()?.parse()?;
                be_width = Some(value.base10_parse::<usize>()?);
                bytes = true;
            } else if meta.path.is_ident("len") {
                let value: syn::LitInt = meta.value()?.parse()?;
                bytes_len = Some(value.base10_parse::<usize>()?);
                bytes = true;
            } else if meta.path.is_ident("nested") {
                nested = Some(meta.value()?.parse::<syn::LitStr>()?.value());
            } else if meta.path.is_ident("text_child") {
                text_child = Some(meta.value()?.parse::<syn::LitStr>()?.value());
            } else if meta.path.is_ident("with_parse") {
                let value: syn::LitStr = meta.value()?.parse()?;
                with_parse = Some(value.parse()?);
            } else if meta.path.is_ident("with_emit") {
                let value: syn::LitStr = meta.value()?.parse()?;
                with_emit = Some(value.parse()?);
            } else if meta.path.is_ident("attr") {
                let attr_name = meta.value()?.parse::<syn::LitStr>()?.value();
                child_attr = Some(AttrFieldInfo {
                    field_ident: field_ident.clone(),
                    attr_name,
                    attr_type: AttrType::String,
                    optional: false,
                    default: None,
                    strict: false,
                    lenient: false,
                    alias: None,
                    skip_default: false,
                    bounded: None,
                    parse_fn: None,
                    try_parse_fn: None,
                    emit_method: None,
                    literal_true: false,
                    flatten: false,
                    equals: None,
                });
            } else if meta.path.is_ident("equals") {
                equals = Some(meta.value()?.parse::<syn::LitStr>()?.value());
            } else if let Some(info) = &mut child_attr {
                // Conversion options after `attr = "..."` describe the
                // child attribute, exactly as in #[attr(...)].
                if meta.path.is_ident("jid") {
                    info.attr_type = AttrType::Jid;
                } else if meta.path.is_ident("string_enum") {
                    info.attr_type = AttrType::StringEnum;
                } else if meta.path.is_ident("u64") {
                    info.attr_type = AttrType::U64;
                } else if meta.path.is_ident("u32") {
                    info.attr_type = AttrType::U32;
                } else if meta.path.is_ident("i32") {
                    info.attr_type = AttrType::I32;
                } else if meta.path.is_ident("i64") {
                    info.attr_type = AttrType::I64;
                } else if meta.path.is_ident("bool") {
                    info.attr_type = AttrType::Bool;
                } else if meta.path.is_ident("optional") {
                    info.optional = true;
                } else if meta.path.is_ident("strict") {
                    info.strict = true;
                } else if meta.path.is_ident("lenient") {
                    info.lenient = true;
                } else if meta.path.is_ident("skip_default") {
                    info.skip_default = true;
                } else if meta.path.is_ident("bounded") {
                    let value: syn::LitStr = meta.value()?.parse()?;
                    info.bounded = Some(value.parse()?);
                } else if meta.path.is_ident("default") {
                    info.default = Some(meta.value()?.parse::<syn::LitStr>()?.value());
                } else {
                    return Err(meta.error("unknown child attr option"));
                }
            } else {
                return Err(meta.error("unknown child option"));
            }
            Ok(())
        })?;
        let Some(child_name) = name else {
            return Err(syn::Error::new_spanned(
                attr,
                "missing required `name` in #[child(...)]",
            ));
        };
        if let Some(value) = &equals
            && let Some(info) = &mut child_attr
        {
            // A bool field gated on one exact attribute value.
            info.equals = Some(value.clone());
            info.attr_type = AttrType::Bool;
        }
        let kind = if let (Some(parse), Some(emit)) = (with_parse, with_emit) {
            ChildKind::With { parse, emit }
        } else if let Some(nested_tag) = text_child {
            ChildKind::TextChild { nested: nested_tag }
        } else if let Some(nested_tag) = nested {
            let (Some(info), Some(value)) = (child_attr, equals) else {
                return Err(syn::Error::new_spanned(
                    attr,
                    "#[child(..., nested = \"...\")] requires attr and equals",
                ));
            };
            ChildKind::NestedEquals {
                nested: nested_tag,
                attr: info.attr_name,
                value,
            }
        } else if let Some(info) = child_attr {
            ChildKind::Attr(Box::new(info))
        } else if text {
            if !is_option_type(&field.ty) {
                return Err(syn::Error::new_spanned(
                    field,
                    "#[child(..., text)] requires an Option<String> field",
                ));
            }
            ChildKind::Text
        } else if text_enum {
            let Some(elem) = inner_generic_type(&field.ty).filter(|_| is_option_type(&field.ty))
            else {
                return Err(syn::Error::new_spanned(
                    field,
                    "#[child(..., text_enum)] requires an Option<T> field",
                ));
            };
            ChildKind::TextEnum(elem)
        } else if presence {
            if !is_bool_type(&field.ty) {
                return Err(syn::Error::new_spanned(
                    field,
                    "#[child(..., presence)] requires a bool field",
                ));
            }
            ChildKind::Presence
        } else if let Some(pair) = presence_pair {
            ChildKind::PresencePair { pair }
        } else if dynamic_tags {
            ChildKind::DynamicTags
        } else if bytes {
            if be_width.is_some() && (bytes_len.is_some() || is_option_type(&field.ty)) {
                return Err(syn::Error::new_spanned(
                    attr,
                    "#[child(..., be_u32 = N)] requires a plain u32 field without len",
                ));
            }
            ChildKind::Bytes {
                be_width,
                optional: is_option_type(&field.ty),
                len: bytes_len,
            }
        } else if is_vec_type(&field.ty) {
            let Some(elem) = inner_generic_type(&field.ty) else {
                return Err(syn::Error::new_spanned(
                    field,
                    "#[child(...)] on Vec<T> requires a type argument",
                ));
            };
            ChildKind::Many(elem)
        } else if is_option_type(&field.ty) {
            let Some(elem) = inner_generic_type(&field.ty) else {
                return Err(syn::Error::new_spanned(
                    field,
                    "#[child(...)] on Option<T> requires a type argument",
                ));
            };
            ChildKind::OptionalSingle(elem)
        } else {
            ChildKind::RequiredSingle(field.ty.clone())
        };
        return Ok(Some(ChildFieldInfo {
            field_ident,
            child_name,
            kind,
            alias,
            parent_alias,
            container,
            lenient,
            warn_target,
            max_len,
            requires,
            field_optional: is_option_type(&field.ty),
        }));
    }
    Ok(None)
}

/// `#[content(bytes)]`: the node's own byte content.
pub(crate) struct ContentFieldInfo {
    pub(crate) field_ident: syn::Ident,
}

pub(crate) fn extract_content_info(
    field: &syn::Field,
) -> Result<Option<ContentFieldInfo>, syn::Error> {
    let Some(field_ident) = field.ident.clone() else {
        return Ok(None);
    };
    for attr in &field.attrs {
        if !attr.path().is_ident("content") {
            continue;
        }
        let mut bytes = false;
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("bytes") {
                bytes = true;
                Ok(())
            } else {
                Err(meta.error("unknown content option"))
            }
        })?;
        if !bytes {
            return Err(syn::Error::new_spanned(
                attr,
                "#[content(...)] requires `bytes`",
            ));
        }
        return Ok(Some(ContentFieldInfo { field_ident }));
    }
    Ok(None)
}

pub(crate) fn is_bool_type(ty: &syn::Type) -> bool {
    last_segment(ty).is_some_and(|segment| segment.ident == "bool")
}

pub(crate) fn is_vec_type(ty: &syn::Type) -> bool {
    last_segment(ty).is_some_and(|segment| segment.ident == "Vec")
}

pub(crate) fn is_option_type(ty: &syn::Type) -> bool {
    last_segment(ty).is_some_and(|segment| segment.ident == "Option")
}

fn last_segment(ty: &syn::Type) -> Option<&syn::PathSegment> {
    if let syn::Type::Path(type_path) = ty {
        type_path.path.segments.last()
    } else {
        None
    }
}

pub(crate) fn inner_generic_type(ty: &syn::Type) -> Option<syn::Type> {
    let segment = last_segment(ty)?;
    if let syn::PathArguments::AngleBracketed(args) = &segment.arguments
        && let Some(syn::GenericArgument::Type(inner)) = args.args.first()
    {
        return Some(inner.clone());
    }
    None
}

/// The element type of an `Option<Box<T>>` flatten field.
pub(crate) fn boxed_inner_type(ty: &syn::Type) -> Option<syn::Type> {
    let option_inner = inner_generic_type(ty)?;
    if last_segment(&option_inner).is_some_and(|segment| segment.ident == "Box") {
        inner_generic_type(&option_inner)
    } else {
        None
    }
}
