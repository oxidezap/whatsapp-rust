//! Declaration validation for the `ProtocolNode` derive: option
//! combinations the expansion cannot honor are compile errors.

use crate::node_config::{AttrFieldInfo, AttrType};

/// The derive never silently drops an accepted option: a combination
/// the expansion cannot honor is rejected here, at the declaration,
/// instead of encoding the wrong wire decision. `child_attr` is the
/// `#[child(attr = "...")]` form, where `jid, strict` is honored by
/// the child parser and `optional` describes the attribute, not the
/// field.
pub(crate) fn validate_attr_info(info: &AttrFieldInfo, child_attr: bool) -> Result<(), syn::Error> {
    let reject = |message: &str| {
        Err(syn::Error::new_spanned(
            &info.field_ident,
            message.to_string(),
        ))
    };
    if info.flatten {
        if info.default.is_some()
            || info.alias.is_some()
            || info.strict
            || info.lenient
            || info.skip_default
            || info.bounded.is_some()
            || info.parse_fn.is_some()
            || info.try_parse_fn.is_some()
            || info.emit_method.is_some()
            || info.literal_true
            || info.attr_type != AttrType::String
        {
            return reject("#[attr(flatten)] takes no other options");
        }
        return Ok(());
    }
    if info.parse_fn.is_some() && info.try_parse_fn.is_some() {
        return reject("parse and try_parse are mutually exclusive");
    }
    if info.parse_fn.is_some() || info.try_parse_fn.is_some() {
        if info.attr_type != AttrType::String
            || info.default.is_some()
            || info.strict
            || info.lenient
            || info.bounded.is_some()
            || info.literal_true
            || info.skip_default
        {
            return reject(
                "parse/try_parse fields take no type, default, strict, lenient, bounded, literal_true or skip_default option",
            );
        }
        return Ok(());
    }
    if info.strict && info.lenient {
        return reject("strict and lenient are mutually exclusive");
    }
    if info.bounded.is_some() && (info.attr_type != AttrType::U32 || info.lenient) {
        return reject("bounded requires a u32 field without lenient");
    }
    if info.literal_true && (info.attr_type != AttrType::Bool || info.strict) {
        return reject("literal_true requires a non-strict bool field");
    }
    if info.skip_default {
        if !matches!(info.attr_type, AttrType::Bool | AttrType::StringEnum)
            || info.optional
            || info.default.is_none()
            || info.emit_method.is_some()
        {
            return reject(
                "skip_default requires a non-optional bool or string_enum field with a default and no emit method",
            );
        }
    }
    if info.strict
        && !matches!(
            info.attr_type,
            AttrType::Bool | AttrType::U64 | AttrType::U32 | AttrType::I32 | AttrType::I64
        )
        && !(child_attr && info.attr_type == AttrType::Jid)
    {
        return reject("strict requires a bool or numeric field");
    }
    if info.lenient
        && info.attr_type != AttrType::StringEnum
        && !(info.attr_type == AttrType::U32 && info.optional)
    {
        return reject("lenient requires a string_enum or optional u32 field");
    }
    if info.default.is_some() && info.attr_type == AttrType::Jid {
        return reject("a jid field takes no default");
    }
    if info.alias.as_deref() == Some(info.attr_name.as_str()) {
        return reject("alias must differ from the attribute name");
    }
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
                &info.field_ident,
                format!("default `{literal}` is not a valid {type_name}"),
            ));
        }
    }
    Ok(())
}
