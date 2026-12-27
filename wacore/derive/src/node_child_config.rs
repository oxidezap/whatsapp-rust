//! `#[child(...)]` shape parsing for the `ProtocolNode` derive.

use crate::node_config::{
    AttrFieldInfo, AttrType, inner_generic_type, is_bool_type, is_option_type, is_vec_type,
};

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
    /// Byte content of the child: a `ProtocolBytes` field (`Vec<u8>`
    /// or a role-typed wrapper, optionally in `Option`), or a
    /// big-endian `u32` when `be_width` is set.
    Bytes {
        be_width: Option<usize>,
        optional: bool,
        len: Option<usize>,
        field_ty: syn::Type,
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
        // One shape per field: the priority chain below must never
        // silently drop a second declared shape or an unpaired codec.
        let shapes = [
            child_attr.is_some(),
            text,
            text_enum,
            presence,
            presence_pair.is_some(),
            dynamic_tags,
            bytes,
            text_child.is_some(),
            with_parse.is_some() || with_emit.is_some(),
        ]
        .iter()
        .filter(|declared| **declared)
        .count();
        if shapes > 1 {
            return Err(syn::Error::new_spanned(
                attr,
                "#[child(...)] declares more than one child shape",
            ));
        }
        if with_parse.is_some() != with_emit.is_some() {
            return Err(syn::Error::new_spanned(
                attr,
                "with_parse and with_emit must be declared together",
            ));
        }
        if nested.is_some() && child_attr.is_none() {
            return Err(syn::Error::new_spanned(
                attr,
                "nested requires attr = \"...\" and equals",
            ));
        }
        if equals.is_some() && child_attr.is_none() {
            return Err(syn::Error::new_spanned(
                attr,
                "equals requires attr = \"...\"",
            ));
        }
        if let Some(width) = be_width
            && !(1..=4).contains(&width)
        {
            return Err(syn::Error::new_spanned(
                attr,
                "be_u32 width must be between 1 and 4",
            ));
        }
        if presence_pair.as_deref() == Some(child_name.as_str()) {
            return Err(syn::Error::new_spanned(
                attr,
                "presence_pair tag must differ from the child name",
            ));
        }
        if equals.is_some()
            && let Some(info) = &child_attr
            && (info.attr_type != AttrType::String
                || info.optional
                || info.default.is_some()
                || info.strict
                || info.lenient
                || info.skip_default
                || info.bounded.is_some())
        {
            return Err(syn::Error::new_spanned(
                attr,
                "equals takes no type, optional, default, strict, lenient, skip_default or bounded option",
            ));
        }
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
                field_ty: if is_option_type(&field.ty) {
                    inner_generic_type(&field.ty).unwrap_or_else(|| field.ty.clone())
                } else {
                    field.ty.clone()
                },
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
        if let ChildKind::Attr(info) = &kind {
            crate::node_validate::validate_attr_info(info, true)?;
        }
        // Options the chosen shape cannot honor are rejected, never
        // dropped: lenient/max_len/container/alias each belong to
        // exactly the shapes whose parser reads them.
        let many = matches!(kind, ChildKind::Many(_));
        let optional_single = matches!(kind, ChildKind::OptionalSingle(_));
        let reject = |message: &str| Err(syn::Error::new_spanned(attr, message.to_string()));
        if lenient && !many && !optional_single {
            return reject("lenient requires a Vec<T> or Option<T> child field");
        }
        if max_len.is_some() && (!many || parent_alias.is_some()) {
            return reject("max_len requires a Vec<T> child field without parent_alias");
        }
        if container.is_some() && !(many && lenient) {
            return reject("container requires a lenient Vec<T> child field");
        }
        if warn_target.is_some() && !(many && lenient) {
            return reject("warn requires a lenient Vec<T> child field");
        }
        if parent_alias.is_some() && (!many || lenient || alias.is_none()) {
            return reject("parent_alias requires a non-lenient Vec<T> child field with alias");
        }
        if alias.is_some() && !(parent_alias.is_some() || (optional_single && lenient)) {
            return reject(
                "alias requires parent_alias on a Vec<T> field or lenient on an Option<T> field",
            );
        }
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
