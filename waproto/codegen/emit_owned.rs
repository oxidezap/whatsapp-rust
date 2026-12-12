#![forbid(unsafe_code)]

use super::schema::*;
use heck::{ToSnakeCase, ToUpperCamelCase};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const RT: &str = "crate::protobuf";
const WIDE_MESSAGE_FIELDS: usize = 64;

#[derive(Default)]
pub(crate) struct Module {
    pub(crate) items: Vec<Declaration>,
    pub(crate) children: BTreeMap<String, Module>,
}

pub(crate) enum Declaration {
    Enum(EnumId),
    Message(MessageId),
    View(MessageId),
    Oneof(OneofId),
    ViewOneof(OneofId),
}

impl Declaration {
    pub(crate) fn source(self, emitter: &Emitter<'_>) -> String {
        match self {
            Self::Enum(id) => emitter.enum_source(emitter.schema.enumeration(id)),
            Self::Message(id) => emitter.message_source(emitter.schema.message(id)),
            Self::View(id) => emitter.view_source(emitter.schema.message(id), id),
            Self::Oneof(id) => emitter.oneof_source(emitter.schema.oneof(id)),
            Self::ViewOneof(id) => emitter.view_oneof_source(emitter.schema.oneof(id), id),
        }
    }
}

impl Module {
    fn at(&mut self, path: &[&str]) -> &mut Self {
        let mut current = self;
        for &component in path {
            current = current.children.entry(component.to_owned()).or_default();
        }
        current
    }
}

pub(crate) fn ident(name: &str) -> String {
    match name {
        "_" | "Self" | "self" | "super" | "crate" | "extern" => format!("{name}_"),
        "as" | "break" | "const" | "continue" | "else" | "enum" | "false" | "fn" | "for" | "if"
        | "impl" | "in" | "let" | "loop" | "match" | "mod" | "move" | "mut" | "pub" | "ref"
        | "return" | "static" | "struct" | "trait" | "true" | "type" | "unsafe" | "use"
        | "where" | "while" | "dyn" | "abstract" | "become" | "box" | "do" | "final" | "macro"
        | "override" | "priv" | "typeof" | "unsized" | "virtual" | "yield" | "async" | "await"
        | "try" | "gen" => format!("r#{name}"),
        _ => name.into(),
    }
}
fn ascii_camel_capitals(bytes: &[u8]) -> Option<usize> {
    let [b'a'..=b'z', ..] = bytes else {
        return None;
    };
    let mut capitals = 0;
    let mut after_uppercase = false;
    for &byte in bytes {
        match byte {
            b'a'..=b'z' => after_uppercase = false,
            b'A'..=b'Z' if !after_uppercase => {
                after_uppercase = true;
                capitals += 1;
            }
            _ => return None,
        }
    }
    Some(capitals)
}

pub(crate) fn member(name: &str) -> String {
    // Heck handles the word boundaries for acronyms, digits, and separators.
    let Some(capitals) = ascii_camel_capitals(name.as_bytes()) else {
        return ident(&name.to_snake_case());
    };
    if capitals == 0 {
        return ident(name);
    }
    let mut snake = String::with_capacity(name.len() + capitals);
    for byte in name.bytes() {
        if byte.is_ascii_uppercase() {
            snake.push('_');
        }
        snake.push(char::from(byte.to_ascii_lowercase()));
    }
    snake
}

fn upper_camel(name: &str) -> String {
    if ascii_camel_capitals(name.as_bytes()).is_none() {
        return name.to_upper_camel_case();
    }
    let mut name = name.to_owned();
    name[..1].make_ascii_uppercase();
    name
}

fn module_name(name: &str) -> String {
    let mut output = String::with_capacity(name.len());
    let mut chars = name.chars().peekable();
    let mut previous: Option<char> = None;
    while let Some(current) = chars.next() {
        if current.is_uppercase()
            && previous.is_some_and(|before| {
                before.is_lowercase()
                    || (before.is_uppercase()
                        && chars.peek().is_some_and(|after| after.is_lowercase()))
            })
        {
            output.push('_');
        }
        output.extend(current.to_lowercase());
        previous = Some(current);
    }
    ident(&output)
}

struct ModulePath {
    full: String,
    name_start: usize,
}

pub(crate) struct Emitter<'a> {
    pub(crate) schema: &'a Schema,
    base: &'a str,
    module_paths: Vec<ModulePath>,
    unoptimized: bool,
}

#[derive(Clone, Copy)]
enum DecodeErrorHandling {
    Try,
    Direct,
}

const VIEW_SCALAR_MERGERS: &[(Scalar, &str)] = &[
    (Scalar::Bool, "merge_bool"),
    (Scalar::Bytes, "merge_borrowed_bytes"),
    (Scalar::String, "merge_borrowed_str"),
    (Scalar::Double, "merge_double"),
    (Scalar::Fixed32, "merge_fixed32"),
    (Scalar::Fixed64, "merge_fixed64"),
    (Scalar::Float, "merge_float"),
    (Scalar::Int32, "merge_int32"),
    (Scalar::Int64, "merge_int64"),
    (Scalar::Sfixed32, "merge_sfixed32"),
    (Scalar::Sfixed64, "merge_sfixed64"),
    (Scalar::Sint32, "merge_sint32"),
    (Scalar::Sint64, "merge_sint64"),
    (Scalar::Uint32, "merge_uint32"),
    (Scalar::Uint64, "merge_uint64"),
];

impl DecodeErrorHandling {
    fn tokens(self) -> (&'static str, &'static str) {
        match self {
            Self::Try => ("", "?"),
            Self::Direct => ("read_or_return!(", ")"),
        }
    }
}

fn qualify(prefix: &str, name: &str) -> String {
    let mut path = String::with_capacity(prefix.len() + 2 + name.len());
    path.push_str(prefix);
    path.push_str("::");
    path.push_str(name);
    path
}

impl<'a> Emitter<'a> {
    pub(crate) fn new(schema: &'a Schema, base: &'a str, unoptimized: bool) -> Self {
        let mut module_paths: Vec<ModulePath> = Vec::with_capacity(schema.messages.len());
        for message in &schema.messages {
            // Projection assigns a message ID before visiting its nested declarations.
            let prefix = message
                .parent
                .map_or(base, |id| module_paths[id.0].full.as_str());
            module_paths.push(ModulePath {
                full: qualify(prefix, &module_name(&message.name)),
                name_start: prefix.len() + 2,
            });
        }
        Self {
            schema,
            base,
            module_paths,
            unoptimized,
        }
    }

    fn scope(&self, mut parent: Option<MessageId>) -> Vec<&str> {
        let mut out = Vec::new();
        while let Some(id) = parent {
            let path = &self.module_paths[id.0];
            out.push(&path.full[path.name_start..]);
            parent = self.schema.message(id).parent;
        }
        out.reverse();
        out
    }

    fn path(&self, parent: Option<MessageId>, name: &str) -> String {
        let prefix = parent.map_or(self.base, |id| self.module_paths[id.0].full.as_str());
        qualify(prefix, &ident(name))
    }
    pub(crate) fn message_path(&self, id: MessageId) -> String {
        let message = self.schema.message(id);
        self.path(message.parent, &message.name)
    }
    fn enum_path(&self, id: EnumId) -> String {
        let enumeration = self.schema.enumeration(id);
        self.path(enumeration.parent, &enumeration.name)
    }
    pub(crate) fn oneof_path(&self, id: OneofId) -> String {
        let oneof = self.schema.oneof(id);
        self.path(Some(oneof.owner), &upper_camel(&oneof.name))
    }
    fn scalar_type(kind: Scalar, storage: BytesStorage) -> &'static str {
        match kind {
            Scalar::Bool => "bool",
            Scalar::Int32 | Scalar::Sint32 | Scalar::Sfixed32 => "i32",
            Scalar::Int64 | Scalar::Sint64 | Scalar::Sfixed64 => "i64",
            Scalar::Uint32 | Scalar::Fixed32 => "u32",
            Scalar::Uint64 | Scalar::Fixed64 => "u64",
            Scalar::Float => "f32",
            Scalar::Double => "f64",
            Scalar::String => "::std::string::String",
            Scalar::Bytes if storage == BytesStorage::Shared => "::bytes::Bytes",
            Scalar::Bytes => "::std::vec::Vec<u8>",
        }
    }
    fn value_type(&self, value: ValueType, storage: BytesStorage) -> String {
        match value {
            ValueType::Scalar(kind) => Self::scalar_type(kind, storage).into(),
            ValueType::Message(id, _) => self.message_path(id),
            ValueType::Enumeration(id) if self.schema.enumeration(id).open => {
                format!("{RT}::EnumValue<{}>", self.enum_path(id))
            }
            ValueType::Enumeration(id) => self.enum_path(id),
        }
    }
    fn field_type(&self, field: &Field) -> String {
        match field.shape {
            FieldShape::Singular {
                value: ValueType::Message(id, _),
                ..
            } => {
                let path = format!(
                    "{}.{}",
                    self.schema.message(field.owner).full_name,
                    field.name
                );
                let message = self.message_path(id);
                if crate::policy::INLINE_MESSAGE_FIELDS.contains(&path.as_str()) {
                    format!("{RT}::MessageField<{message},{RT}::Inline<{message}>>")
                } else {
                    format!("{RT}::MessageField<{message}>")
                }
            }
            FieldShape::Singular {
                value,
                presence: Presence::Explicit,
            } => format!(
                "::core::option::Option<{}>",
                self.value_type(value, field.bytes_storage)
            ),
            FieldShape::Singular { value, .. } => self.value_type(value, field.bytes_storage),
            FieldShape::Repeated { value, .. } => {
                format!(
                    "::std::vec::Vec<{}>",
                    self.value_type(value, field.bytes_storage)
                )
            }
            FieldShape::Map { key, value, .. } => format!(
                "{RT}::Map<{}, {}>",
                Self::scalar_type(key, BytesStorage::Vector),
                self.value_type(value, field.bytes_storage)
            ),
            FieldShape::Oneof { .. } => unreachable!("oneof member has no struct slot"),
        }
    }
    fn enum_default(&self, id: EnumId, literal: Option<&str>) -> String {
        let enumeration = self.schema.enumeration(id);
        let selected = literal
            .and_then(|name| enumeration.values.iter().find(|value| value.name == name))
            .unwrap_or_else(|| enumeration.values.first().expect("nonempty enum"));
        let canonical = enumeration
            .values
            .iter()
            .find(|value| value.number == selected.number)
            .expect("canonical variant");
        let expression = format!("{}::{}", self.enum_path(id), ident(&canonical.name));
        if enumeration.open {
            format!("{RT}::EnumValue::Known({expression})")
        } else {
            expression
        }
    }
    fn default_field(&self, field: &Field) -> String {
        match field.shape {
            FieldShape::Singular {
                value: ValueType::Message(..),
                ..
            } => format!("{RT}::MessageField::none()"),
            FieldShape::Singular {
                presence: Presence::Explicit,
                ..
            } => "None".into(),
            FieldShape::Repeated { .. } => "::std::vec::Vec::new()".into(),
            FieldShape::Map { .. } => format!("{RT}::Map::new()"),
            FieldShape::Oneof { .. } => "None".into(),
            FieldShape::Singular {
                value: ValueType::Enumeration(id),
                ..
            } => self.enum_default(id, field.default_literal.as_deref()),
            FieldShape::Singular {
                value: ValueType::Scalar(kind),
                ..
            } => {
                if let Some(literal) = &field.default_literal {
                    assert!(
                        !matches!(
                            kind,
                            Scalar::Bytes | Scalar::String | Scalar::Float | Scalar::Double
                        ),
                        "unqualified literal {literal}"
                    );
                    return literal.clone();
                }
                match kind {
                    Scalar::Bool => "false".into(),
                    Scalar::String => "::std::string::String::new()".into(),
                    Scalar::Bytes if field.bytes_storage == BytesStorage::Shared => {
                        "::bytes::Bytes::new()".into()
                    }
                    Scalar::Bytes => "::std::vec::Vec::new()".into(),
                    Scalar::Float | Scalar::Double => "0.0".into(),
                    _ => "0".into(),
                }
            }
        }
    }
    fn enum_source(&self, enumeration: &Enumeration) -> String {
        let name = ident(&enumeration.name);
        let inline_attr = if self.unoptimized { "#[inline] " } else { "" };
        let mut out = format!(
            "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)] #[repr(i32)] #[non_exhaustive]\n#[cfg_attr(not(feature=\"serde-enum-repr\"),derive(::serde::Serialize))]\n#[cfg_attr(feature=\"serde-enum-repr\",derive(::serde_repr::Serialize_repr))]\n#[cfg_attr(all(feature=\"serde-deserialize\",not(feature=\"serde-enum-repr\")),derive(::serde::Deserialize))]\n#[cfg_attr(all(feature=\"serde-deserialize\",feature=\"serde-enum-repr\"),derive(::serde_repr::Deserialize_repr))]\n#[cfg_attr(all(feature=\"serde-snake-case\",not(feature=\"serde-enum-repr\")),serde(rename_all(deserialize=\"lowercase\")))]\npub enum {name} {{\n"
        );
        let mut canonical = BTreeMap::<i32, String>::new();
        for value in &enumeration.values {
            if let std::collections::btree_map::Entry::Vacant(slot) = canonical.entry(value.number)
            {
                slot.insert(ident(&value.name));
                out.push_str(&format!("{} = {},\n", ident(&value.name), value.number));
            }
        }
        out.push_str("}\n");
        out.push_str(&format!(
            "impl ::core::default::Default for {name} {{ fn default()->Self {{ Self::{} }} }}\n",
            canonical[&enumeration.values.first().expect("enum default").number]
        ));
        out.push_str(&format!("impl {RT}::Enumeration for {name} {{ fn from_i32(value:i32)->::core::option::Option<Self>{{match value{{"));
        for (number, variant) in &canonical {
            out.push_str(&format!("{number}=>Some(Self::{variant}),\n"));
        }
        out.push_str("_=>None}}\nfn to_i32(&self)->i32{*self as i32}\n");
        out.push_str(inline_attr);
        out.push_str("fn proto_name(&self)->&'static str{");
        if canonical.len() == 1 {
            out.push_str(&format!(
                "{:?}",
                enumeration.values.first().expect("enum name").name
            ));
        } else {
            out.push_str("match self{");
            for (number, variant) in &canonical {
                let proto = &enumeration
                    .values
                    .iter()
                    .find(|value| value.number == *number)
                    .expect("enum name")
                    .name;
                out.push_str(&format!("Self::{variant}=>{proto:?},\n"));
            }
            out.push('}');
        }
        out.push_str("}\n");
        out.push_str(inline_attr);
        out.push_str("fn from_proto_name(value:&str)->::core::option::Option<Self>{match value{");
        for value in &enumeration.values {
            out.push_str(&format!(
                "{:?}=>Some(Self::{}),\n",
                value.name, canonical[&value.number]
            ));
        }
        out.push_str("_=>None}}\nfn values()->&'static[Self]{&[");
        let mut seen = BTreeSet::new();
        for value in &enumeration.values {
            if seen.insert(value.number) {
                out.push_str(&format!("Self::{},\n", canonical[&value.number]));
            }
        }
        out.push_str("]}}\n");
        out.push_str(&format!("impl {name} {{ {inline_attr}pub fn as_str_name(&self)->&'static str{{ <Self as {RT}::Enumeration>::proto_name(self) }} {inline_attr}pub fn from_str_name(name:&str)->::core::option::Option<Self>{{<Self as {RT}::Enumeration>::from_proto_name(name)}}\n"));
        let mut names: BTreeSet<_> = canonical.values().cloned().collect();
        for value in &enumeration.values {
            for alias in [value.name.clone(), upper_camel(&value.name)] {
                let alias = ident(&alias);
                if names.insert(alias.clone()) {
                    out.push_str(&format!(
                        "#[allow(non_upper_case_globals)] pub const {alias}:Self=Self::{};\n",
                        canonical[&value.number]
                    ));
                }
            }
        }
        out.push_str("}\n");
        out
    }
    fn oneof_source(&self, oneof: &Oneof) -> String {
        let name = ident(&upper_camel(&oneof.name));
        let mut out = format!(
            "#[derive(Clone,Debug,PartialEq,::serde::Serialize)] #[cfg_attr(feature=\"serde-deserialize\",derive(::serde::Deserialize))] #[non_exhaustive] pub enum {name} {{\n"
        );
        for id in &oneof.fields {
            let field = self.schema.field(*id);
            let FieldShape::Oneof { value, .. } = field.shape else {
                unreachable!()
            };
            let mut ty = self.value_type(value, field.bytes_storage);
            if matches!(value, ValueType::Message(..)) {
                ty = format!("::std::boxed::Box<{ty}>");
            }
            out.push_str(&format!("{}({ty}),\n", ident(&upper_camel(&field.name))));
        }
        out.push_str("}\n");
        out
    }
    fn slot(&self, field: &Field) -> String {
        match field.shape {
            FieldShape::Oneof { owner, .. } => member(&self.schema.oneof(owner).name),
            _ => member(&field.name),
        }
    }
    fn for_value(&self, field: &Field, body: &str) -> String {
        let slot = self.slot(field);
        match field.shape {
            FieldShape::Singular {
                value: ValueType::Message(..),
                ..
            } => format!("if let Some(v)=self.{slot}.as_option(){{{body}}}\n"),
            FieldShape::Singular {
                presence: Presence::Explicit,
                ..
            } => format!("if let Some(v)=&self.{slot}{{{body}}}\n"),
            FieldShape::Singular {
                presence: Presence::Implicit,
                value,
            } => {
                let check = match value {
                    ValueType::Scalar(Scalar::String | Scalar::Bytes) => {
                        format!("!self.{slot}.is_empty()")
                    }
                    ValueType::Scalar(Scalar::Bool) => format!("self.{slot}"),
                    ValueType::Enumeration(_) => {
                        format!("{RT}::Enumeration::to_i32(&self.{slot})!=0")
                    }
                    ValueType::Scalar(Scalar::Float | Scalar::Double) => {
                        format!("self.{slot}.to_bits()!=0")
                    }
                    _ => format!("self.{slot}!=0"),
                };
                format!("if {check}{{let v=&self.{slot};{body}}}\n")
            }
            FieldShape::Singular { .. } => format!("{{let v=&self.{slot};{body}}}\n"),
            FieldShape::Repeated { .. } => format!("for v in &self.{slot}{{{body}}}\n"),
            FieldShape::Oneof { owner, .. } => format!(
                "if let Some({}::{}(v))=&self.{slot}{{{body}}}\n",
                self.oneof_path(owner),
                ident(&upper_camel(&field.name))
            ),
            FieldShape::Map { .. } => unreachable!("map loop"),
        }
    }
    fn numeric(&self, kind: ValueType, value: &str) -> String {
        match kind {
            ValueType::Enumeration(id) if self.schema.enumeration(id).open => {
                format!("{value}.to_i32() as u64")
            }
            ValueType::Enumeration(_) => format!("{RT}::Enumeration::to_i32({value}) as u64"),
            ValueType::Scalar(Scalar::Bool) => format!("u64::from(*{value})"),
            ValueType::Scalar(Scalar::Uint64) => format!("*{value}"),
            ValueType::Scalar(Scalar::Sint32) => {
                format!("u64::from(((*{value} as u32)<<1)^((*{value}>>31)as u32))")
            }
            ValueType::Scalar(Scalar::Sint64) => {
                format!("((*{value} as u64)<<1)^((*{value}>>63)as u64)")
            }
            _ => format!("*{value} as u64"),
        }
    }
    pub(crate) fn wire(kind: ValueType) -> u8 {
        match kind {
            ValueType::Message(_, MessageEncoding::Group) => 3,
            ValueType::Message(..) | ValueType::Scalar(Scalar::String | Scalar::Bytes) => 2,
            ValueType::Scalar(Scalar::Fixed64 | Scalar::Sfixed64 | Scalar::Double) => 1,
            ValueType::Scalar(Scalar::Fixed32 | Scalar::Sfixed32 | Scalar::Float) => 5,
            _ => 0,
        }
    }
    fn wire_name(wire: u8) -> &'static str {
        match wire {
            0 => "Varint",
            1 => "Fixed64",
            2 => "LengthDelimited",
            3 => "StartGroup",
            5 => "Fixed32",
            _ => unreachable!(),
        }
    }
    fn expected_wire(&self, wire: u8) -> String {
        if self.unoptimized {
            format!("{RT}::encoding::WireType::{}", Self::wire_name(wire))
        } else {
            format!("{RT}::encoding::WireType::from_u32({wire})?")
        }
    }
    fn emit_wire_mismatches<'field>(
        &self,
        fields: impl IntoIterator<Item = &'field Field>,
        out: &mut String,
    ) {
        let mut known = BTreeSet::new();
        let mut by_wire: [Vec<u32>; 6] = Default::default();
        let emit = |out: &mut String, wire: u8, first: u32, rest: &[u32]| {
            let mut low = first;
            let mut high = first;
            for &number in rest {
                low = low.min(number);
                high = high.max(number);
            }
            out.push('(');
            if low != high && (high - low) as usize == rest.len() {
                out.push_str(&low.to_string());
                out.push_str("..=");
                out.push_str(&high.to_string());
            } else {
                out.push_str(&first.to_string());
                for number in rest {
                    out.push('|');
                    out.push_str(&number.to_string());
                }
            }
            out.push_str(",_)=>Err(");
            out.push_str(RT);
            out.push_str("::encoding::wire_type_mismatch(tag,");
            out.push_str(&self.expected_wire(wire));
            out.push_str(")),\n");
        };
        for field in fields {
            let number = field.number.get();
            if !known.insert(number) {
                continue;
            }
            let value = match field.shape {
                FieldShape::Singular { value, .. }
                | FieldShape::Repeated { value, .. }
                | FieldShape::Oneof { value, .. } => value,
                FieldShape::Map { .. } => ValueType::Scalar(Scalar::Bytes),
            };
            let wire = Self::wire(value);
            if self.unoptimized {
                by_wire[usize::from(wire)].push(number);
            } else {
                emit(out, wire, number, &[]);
            }
        }
        for (wire, numbers) in by_wire.iter().enumerate() {
            if let Some((&first, rest)) = numbers.split_first() {
                emit(out, wire as u8, first, rest);
            }
        }
    }
    fn payload_size(&self, kind: ValueType, value: &str) -> String {
        match Self::wire(kind) {
            1 => format!("{{let _={value};8u64}}"),
            5 => format!("{{let _={value};4u64}}"),
            2 => {
                format!("{RT}::encoding::varint_len({value}.len()as u64)as u64+{value}.len()as u64")
            }
            0 => format!(
                "{RT}::encoding::varint_len({})as u64",
                self.numeric(kind, value)
            ),
            _ => unreachable!(),
        }
    }
    fn tag_size(&self, tag: u64) -> String {
        if self.unoptimized {
            let bits = u64::BITS - tag.leading_zeros();
            format!("{}u64", bits.max(1).div_ceil(7))
        } else {
            format!("{RT}::encoding::varint_len({tag})as u64")
        }
    }
    fn size_value(&self, kind: ValueType, field: u32, value: &str) -> String {
        let tag = (u64::from(field) << 3) | u64::from(Self::wire(kind));
        let tag_size = self.tag_size(tag);
        if let ValueType::Message(_, encoding) = kind {
            if encoding == MessageEncoding::Group {
                format!(
                    "size=size.saturating_add({RT}::Message::compute_size({value},cache)as u64+2*{tag_size});"
                )
            } else {
                format!(
                    "let slot=cache.reserve();let n={RT}::Message::compute_size({value},cache);cache.set(slot,n);size=size.saturating_add({tag_size}+{RT}::encoding::varint_len(u64::from(n))as u64+u64::from(n));"
                )
            }
        } else {
            format!(
                "size=size.saturating_add({tag_size}+{});",
                self.payload_size(kind, value)
            )
        }
    }
    fn write_value(&self, kind: ValueType, field: u32, value: &str) -> String {
        let wire = Self::wire(kind);
        let tag = (u64::from(field) << 3) | u64::from(wire);
        match kind {
            ValueType::Message(_, encoding) => {
                let mut out = format!("{RT}::encoding::put_varint({tag},output);");
                if encoding == MessageEncoding::LengthPrefixed {
                    out.push_str(&format!(
                        "{RT}::encoding::put_varint(u64::from(cache.consume_next()),output);"
                    ));
                }
                out.push_str(&format!("{RT}::Message::write_to({value},cache,output);"));
                if encoding == MessageEncoding::Group {
                    out.push_str(&format!(
                        "{RT}::encoding::put_varint({},output);",
                        (u64::from(field) << 3) | 4
                    ));
                }
                out
            }
            ValueType::Scalar(Scalar::String) => {
                format!("{RT}::encoding::put_bytes_field({field},{value}.as_bytes(),output);")
            }
            ValueType::Scalar(Scalar::Bytes) => {
                format!("{RT}::encoding::put_bytes_field({field},{value},output);")
            }
            ValueType::Scalar(Scalar::Float) => {
                format!("{RT}::encoding::put_fixed32_field({field},{value}.to_bits(),output);")
            }
            ValueType::Scalar(Scalar::Double) => {
                format!("{RT}::encoding::put_fixed64_field({field},{value}.to_bits(),output);")
            }
            ValueType::Scalar(Scalar::Fixed32) => {
                format!("{RT}::encoding::put_fixed32_field({field},*{value},output);")
            }
            ValueType::Scalar(Scalar::Fixed64) => {
                format!("{RT}::encoding::put_fixed64_field({field},*{value},output);")
            }
            _ if wire == 5 => {
                format!("{RT}::encoding::put_fixed32_field({field},*{value} as u32,output);")
            }
            _ if wire == 1 => {
                format!("{RT}::encoding::put_fixed64_field({field},*{value} as u64,output);")
            }
            _ => format!(
                "{RT}::encoding::put_varint_field({field},{},output);",
                self.numeric(kind, value)
            ),
        }
    }
    fn write_packed_value(&self, kind: ValueType, value: &str) -> String {
        match kind {
            ValueType::Scalar(Scalar::Float) => {
                format!("{RT}::encoding::put_fixed32_value({value}.to_bits(),output);")
            }
            ValueType::Scalar(Scalar::Double) => {
                format!("{RT}::encoding::put_fixed64_value({value}.to_bits(),output);")
            }
            ValueType::Scalar(Scalar::Fixed32) => {
                format!("{RT}::encoding::put_fixed32_value(*{value},output);")
            }
            ValueType::Scalar(Scalar::Fixed64) => {
                format!("{RT}::encoding::put_fixed64_value(*{value},output);")
            }
            _ if Self::wire(kind) == 5 => {
                format!("{RT}::encoding::put_fixed32_value(*{value} as u32,output);")
            }
            _ if Self::wire(kind) == 1 => {
                format!("{RT}::encoding::put_fixed64_value(*{value} as u64,output);")
            }
            _ => format!(
                "{RT}::encoding::put_varint({},output);",
                self.numeric(kind, value)
            ),
        }
    }
    fn read_error_handling(&self) -> DecodeErrorHandling {
        if self.unoptimized {
            DecodeErrorHandling::Direct
        } else {
            DecodeErrorHandling::Try
        }
    }

    fn read_value(&self, kind: ValueType, storage: BytesStorage, input: &str) -> String {
        self.read_value_with(kind, storage, input, self.read_error_handling())
    }

    fn read_value_with(
        &self,
        kind: ValueType,
        storage: BytesStorage,
        input: &str,
        error_handling: DecodeErrorHandling,
    ) -> String {
        let (before, after) = error_handling.tokens();
        match kind {
            ValueType::Scalar(kind) => {
                let (reader, prefix, suffix) = match kind {
                    Scalar::String => ("types::decode_string", "", ""),
                    Scalar::Bytes if storage == BytesStorage::Shared => {
                        ("types::decode_shared_bytes", "", "")
                    }
                    Scalar::Bytes => ("types::decode_bytes", "", ""),
                    Scalar::Bool => ("encoding::decode_varint", "", "!=0"),
                    Scalar::Sint32 => (
                        "encoding::decode_varint",
                        "{let n=",
                        "as u32;(n>>1)as i32^-((n&1)as i32)}",
                    ),
                    Scalar::Sint64 => (
                        "encoding::decode_varint",
                        "{let n=",
                        ";(n>>1)as i64^-((n&1)as i64)}",
                    ),
                    Scalar::Float => ("types::decode_fixed32", "f32::from_bits(", ")"),
                    Scalar::Double => ("types::decode_fixed64", "f64::from_bits(", ")"),
                    Scalar::Fixed32 => ("types::decode_fixed32", "", ""),
                    Scalar::Fixed64 => ("types::decode_fixed64", "", ""),
                    Scalar::Sfixed32 => ("types::decode_fixed32", "", "as i32"),
                    Scalar::Sfixed64 => ("types::decode_fixed64", "", "as i64"),
                    Scalar::Int32 => ("encoding::decode_varint", "", "as i32"),
                    Scalar::Int64 => ("encoding::decode_varint", "", "as i64"),
                    Scalar::Uint32 => ("encoding::decode_varint", "", "as u32"),
                    Scalar::Uint64 => ("encoding::decode_varint", "", ""),
                };
                format!("{prefix}{before}{RT}::{reader}({input}){after}{suffix}")
            }
            ValueType::Enumeration(id) if self.schema.enumeration(id).open => format!(
                "{RT}::EnumValue::<{}>::from({before}{RT}::encoding::decode_varint({input}){after}as i32)",
                self.enum_path(id)
            ),
            ValueType::Enumeration(id) => format!(
                "<{} as {RT}::Enumeration>::from_i32({before}{RT}::encoding::decode_varint({input}){after}as i32)",
                self.enum_path(id)
            ),
            ValueType::Message(..) => unreachable!("message merge"),
        }
    }
    fn message_source(&self, message: &Message) -> String {
        let inline_attr = if self.unoptimized { "#[inline] " } else { "" };
        let name = ident(&message.name);
        let pinned_clone = matches!(
            message.full_name.as_str(),
            ".whatsapp.Message"
                | ".whatsapp.ContextInfo"
                | ".whatsapp.BotMetadata"
                | ".whatsapp.Message.VideoMessage"
                | ".whatsapp.Message.ImageMessage"
                | ".whatsapp.Message.InteractiveMessage"
                | ".whatsapp.Message.ExtendedTextMessage"
        );
        let clone = if pinned_clone { "" } else { "Clone," };
        let mut out = format!(
            "#[derive({clone}Debug,PartialEq,::serde::Serialize)] #[cfg_attr(feature=\"serde-deserialize\",derive(::serde::Deserialize),serde(default))] #[non_exhaustive] pub struct {name}{{\n"
        );
        for id in &message.fields {
            let field = self.schema.field(*id);
            if matches!(field.shape, FieldShape::Oneof { .. }) {
                continue;
            }
            if field.bytes_storage == BytesStorage::Shared {
                out.push_str("#[serde(skip)]\n");
            }
            let field_path = format!("{}.{}", message.full_name, field.name);
            let enum_adapter =
                if crate::policy::FEATURE_ENUM_SERDE_FIELDS.contains(&field_path.as_str()) {
                    match field.shape {
                        FieldShape::Singular {
                            value: ValueType::Enumeration(id),
                            presence: Presence::Explicit,
                        } if self.schema.enumeration(id).open => Some(("serialize", "deserialize")),
                        FieldShape::Repeated {
                            value: ValueType::Enumeration(id),
                            ..
                        } if self.schema.enumeration(id).open => {
                            Some(("serialize_repeated", "deserialize_repeated"))
                        }
                        _ => None,
                    }
                } else {
                    None
                };
            if let Some((serialize, deserialize)) = enum_adapter {
                out.push_str(&format!("#[serde(serialize_with=\"crate::protobuf::open_enum_serde::{serialize}\")] #[cfg_attr(feature=\"serde-deserialize\",serde(deserialize_with=\"crate::protobuf::open_enum_serde::{deserialize}\"))]\n"));
            }
            out.push_str(&format!(
                "pub {}: {},\n",
                member(&field.name),
                self.field_type(field)
            ));
        }
        for id in &message.oneofs {
            let oneof = self.schema.oneof(*id);
            out.push_str(&format!(
                "pub {}: ::core::option::Option<{}>,\n",
                member(&oneof.name),
                self.oneof_path(*id)
            ));
        }
        out.push_str("}\n");
        if pinned_clone {
            out.push_str(&format!("impl ::core::clone::Clone for {name}{{#[inline(never)]#[allow(clippy::clone_on_copy)]fn clone(&self)->Self{{Self{{"));
            for id in &message.fields {
                let field = self.schema.field(*id);
                if !matches!(field.shape, FieldShape::Oneof { .. }) {
                    let slot = member(&field.name);
                    out.push_str(&format!(
                        "{slot}: ::core::clone::Clone::clone(&self.{slot}),\n"
                    ));
                }
            }
            for id in &message.oneofs {
                let slot = member(&self.schema.oneof(*id).name);
                out.push_str(&format!(
                    "{slot}: ::core::clone::Clone::clone(&self.{slot}),\n"
                ));
            }
            out.push_str("}}}\n");
        }
        let mut initial = String::new();
        for id in &message.fields {
            let field = self.schema.field(*id);
            if !matches!(field.shape, FieldShape::Oneof { .. }) {
                initial.push_str(&format!(
                    "{}: {},\n",
                    member(&field.name),
                    self.default_field(field)
                ));
            }
        }
        for id in &message.oneofs {
            initial.push_str(&format!("{}:None,\n", member(&self.schema.oneof(*id).name)));
        }
        let has_map = message
            .fields
            .iter()
            .any(|id| matches!(self.schema.field(*id).shape, FieldShape::Map { .. }));
        let (start, end) = if self.unoptimized && !has_map {
            ("const {", "}")
        } else {
            ("", "")
        };
        out.push_str(&format!(
            "impl ::core::default::Default for {name}{{fn default()->Self{{{start}Self{{{initial}}}{end}}}}}\n"
        ));
        if has_map {
            out.push_str(&format!("impl {RT}::DefaultInstance for {name}{{{inline_attr}fn default_instance()->&'static Self{{static INSTANCE: ::std::sync::LazyLock<{name}>=::std::sync::LazyLock::new(::core::default::Default::default);&INSTANCE}}}}\n"));
        } else {
            out.push_str(&format!("impl {RT}::DefaultInstance for {name}{{{inline_attr}fn default_instance()->&'static Self{{static INSTANCE:{name}={name}{{{initial}}};&INSTANCE}}}}\n"));
        }
        let full = message.full_name.trim_start_matches('.');
        let mut top = message;
        while let Some(parent) = top.parent {
            top = self.schema.message(parent);
        }
        let package = top
            .full_name
            .rsplit_once('.')
            .map_or("", |(package, _)| package.trim_start_matches('.'));
        let relative = if package.is_empty() {
            full
        } else {
            full.strip_prefix(package)
                .expect("message package")
                .trim_start_matches('.')
        };
        let url = format!("type.googleapis.com/{full}");
        out.push_str(&format!("impl {name}{{pub const TYPE_URL:&'static str={url:?};}}impl {RT}::MessageName for {name}{{const NAME:&'static str={relative:?};const PACKAGE:&'static str={package:?};const FULL_NAME:&'static str={full:?};const TYPE_URL:&'static str={url:?};}}\n"));
        out.push_str(&format!("impl {name}{{"));
        for id in &message.fields {
            let field = self.schema.field(*id);
            let FieldShape::Singular {
                value,
                presence: Presence::Explicit,
            } = field.shape
            else {
                continue;
            };
            if matches!(value, ValueType::Message(..)) {
                continue;
            }
            let ty = self.value_type(value, field.bytes_storage);
            let convert = matches!(
                value,
                ValueType::Scalar(Scalar::String | Scalar::Bytes) | ValueType::Enumeration(_)
            );
            let arg = if convert {
                format!("impl ::core::convert::Into<{ty}>")
            } else {
                ty
            };
            let expression = if convert { "value.into()" } else { "value" };
            out.push_str(&format!("#[must_use] #[inline] pub fn with_{}(mut self,value:{arg})->Self{{self.{}=Some({expression});self}}\n",field.name.to_snake_case(),member(&field.name)));
        }
        out.push_str("}\n");
        let mut fields = message
            .fields
            .iter()
            .map(|id| self.schema.field(*id))
            .collect::<Vec<_>>();
        let group_positions: BTreeMap<_, _> = message
            .oneofs
            .iter()
            .map(|id| {
                let first = self
                    .schema
                    .oneof(*id)
                    .fields
                    .iter()
                    .map(|field| self.schema.field(*field).number.get())
                    .min()
                    .expect("nonempty oneof");
                (*id, first)
            })
            .collect();
        fields.sort_by_key(|field| match field.shape {
            FieldShape::Oneof { owner, .. } => (group_positions[&owner], field.number.get()),
            _ => (field.number.get(), field.number.get()),
        });
        let mutable = if fields.is_empty() { "" } else { "mut " };
        out.push_str(&format!("impl {RT}::Message for {name}{{{inline_attr}fn compute_size(&self,cache:&mut {RT}::SizeCache)->u32{{let {mutable}size=0u64;let _=&cache;"));
        self.encode_fields(&mut out, &fields, |field| self.encode_field(field, false));
        out.push_str(&format!("{RT}::saturate_size(size)}}\nfn write_to(&self,cache:&mut {RT}::SizeCache,output:&mut impl {RT}::EncodeSink){{let _=&cache;let _=&output;"));
        self.encode_fields(&mut out, &fields, |field| self.encode_field(field, true));
        // Keeping this wide dispatch separate avoids a large stack frame on each decode.
        let inline = if message.full_name == ".whatsapp.SyncActionValue" {
            "#[inline(never)]"
        } else {
            ""
        };
        out.push_str(&format!("}}\n{inline} fn merge_field(&mut self,tag:{RT}::encoding::Tag,input:&mut impl ::bytes::Buf,context:{RT}::DecodeContext<'_>)->Result<(),{RT}::DecodeError>{{let _=&context;use ::bytes::Buf as _;"));
        if !fields.is_empty() {
            out.push_str("match(tag.field_number(),tag.wire_type()){");
        }
        for field in &fields {
            out.push_str(&self.decode_field(field));
            out.push('\n');
        }
        self.emit_wire_mismatches(fields.iter().copied(), &mut out);
        if fields.is_empty() {
            out.push_str(&format!(
                "{RT}::encoding::skip_unknown_field(tag,input,context)}}\n{inline_attr}fn clear(&mut self){{"
            ));
        } else {
            out.push_str(&format!("_=>{RT}::encoding::skip_unknown_field(tag,input,context),}}}}\n{inline_attr}fn clear(&mut self){{"));
        }
        for id in &message.fields {
            let field = self.schema.field(*id);
            if matches!(field.shape, FieldShape::Oneof { .. }) {
                continue;
            }
            let slot = member(&field.name);
            if matches!(
                field.shape,
                FieldShape::Repeated { .. } | FieldShape::Map { .. }
            ) {
                out.push_str(&format!("self.{slot}.clear();"));
            } else {
                out.push_str(&format!("self.{slot}={};", self.default_field(field)));
            }
        }
        for id in &message.oneofs {
            out.push_str(&format!(
                "self.{}=None;",
                member(&self.schema.oneof(*id).name)
            ));
        }
        out.push_str("}}\n");
        out
    }
    fn encode_fields(
        &self,
        out: &mut String,
        fields: &[&Field],
        encode: impl Fn(&Field) -> String,
    ) {
        if fields.len() < WIDE_MESSAGE_FIELDS
            || !fields.iter().all(|field| {
                matches!(
                    field.shape,
                    FieldShape::Singular {
                        presence: Presence::Explicit,
                        value: ValueType::Message(..) | ValueType::Scalar(Scalar::String),
                        ..
                    }
                )
            })
        {
            for field in fields {
                out.push_str(&encode(field));
                out.push('\n');
            }
            return;
        }
        // Keep the sparse scan independent of the code for populated fields.
        out.push_str("#[inline(never)] fn encode_group(emit:impl FnOnce()){emit()}\n");
        for group in fields.chunks(8) {
            let conditions = group
                .iter()
                .map(|field| {
                    let slot = self.slot(field);
                    if matches!(
                        field.shape,
                        FieldShape::Singular {
                            value: ValueType::Message(..),
                            ..
                        }
                    ) {
                        format!("self.{slot}.is_set()")
                    } else {
                        format!("self.{slot}.is_some()")
                    }
                })
                .collect::<Vec<_>>()
                .join("|");
            out.push_str(&format!("if {conditions}{{encode_group(||{{"));
            for field in group {
                out.push_str(&encode(field));
                out.push('\n');
            }
            out.push_str("});}\n");
        }
    }

    fn encode_field(&self, field: &Field, write: bool) -> String {
        let number = field.number.get();
        if let FieldShape::Map { key, value, .. } = field.shape {
            let slot = member(&field.name);
            let key_ty = ValueType::Scalar(key);
            let key_size = self.payload_size(key_ty, "k");
            let value_size = if matches!(value, ValueType::Message(..)) {
                "u64::from(n)".into()
            } else {
                self.payload_size(value, "v")
            };
            let mut out = format!("for(k,v)in &self.{slot}{{");
            if let ValueType::Message(..) = value {
                if write {
                    out.push_str(&format!("let n=cache.consume_next();let entry=1u64+{key_size}+1u64+{RT}::encoding::varint_len(u64::from(n))as u64+u64::from(n);{RT}::encoding::put_varint({},output);{RT}::encoding::put_varint(u64::from({RT}::saturate_size(entry)),output);",(u64::from(number)<<3)|2));
                    out.push_str(&self.write_value(key_ty, 1, "k"));
                    out.push_str(&format!("{RT}::encoding::put_varint(18,output);{RT}::encoding::put_varint(u64::from(n),output);{RT}::Message::write_to(v,cache,output);"));
                } else {
                    out.push_str(&format!("let value_slot=cache.reserve();let n={RT}::Message::compute_size(v,cache);cache.set(value_slot,n);let entry=1u64+{key_size}+1u64+{RT}::encoding::varint_len(u64::from(n))as u64+u64::from(n);size=size.saturating_add({}+{RT}::encoding::varint_len(entry)as u64+entry);",self.tag_size((u64::from(number)<<3)|2)));
                }
            } else {
                out.push_str(&format!("let entry=1u64+{key_size}+1u64+{value_size};"));
                if write {
                    out.push_str(&format!("{RT}::encoding::put_varint({},output);{RT}::encoding::put_varint(entry,output);",(u64::from(number)<<3)|2));
                    out.push_str(&self.write_value(key_ty, 1, "k"));
                    out.push_str(&self.write_value(value, 2, "v"));
                } else {
                    out.push_str(&format!("size=size.saturating_add({}+{RT}::encoding::varint_len(entry)as u64+entry);",self.tag_size((u64::from(number)<<3)|2)));
                }
            }
            out.push('}');
            return out;
        }
        let value = match field.shape {
            FieldShape::Singular { value, .. }
            | FieldShape::Repeated { value, .. }
            | FieldShape::Oneof { value, .. } => value,
            _ => unreachable!(),
        };
        if let FieldShape::Repeated { packed: true, .. } = field.shape {
            let slot = member(&field.name);
            let payload = self.payload_size(value, "v");
            let mut out = format!(
                "if !self.{slot}.is_empty(){{let n=self.{slot}.iter().fold(0u64,|n,v|n.saturating_add({payload}));"
            );
            if write {
                out.push_str(&format!("{RT}::encoding::put_varint({},output);{RT}::encoding::put_varint(n,output);for v in &self.{slot}{{",(u64::from(number)<<3)|2));
                out.push_str(&self.write_packed_value(value, "v"));
                out.push('}');
            } else {
                out.push_str(&format!(
                    "size=size.saturating_add({}+{RT}::encoding::varint_len(n)as u64+n);",
                    self.tag_size((u64::from(number) << 3) | 2)
                ));
            }
            out.push('}');
            return out;
        }
        let v = if matches!(
            field.shape,
            FieldShape::Oneof {
                value: ValueType::Message(..),
                ..
            }
        ) {
            "v.as_ref()"
        } else {
            "v"
        };
        let body = if write
            && matches!(
                value,
                ValueType::Message(_, MessageEncoding::LengthPrefixed)
            )
            && self.schema.message(field.owner).fields.len() >= WIDE_MESSAGE_FIELDS
        {
            let tag = (u64::from(number) << 3) | 2;
            format!(
                "{RT}::encoding::put_message_header({tag},cache,output);{RT}::Message::write_to({v},cache,output);"
            )
        } else if write {
            self.write_value(value, number, v)
        } else {
            self.size_value(value, number, v)
        };
        self.for_value(field, &body)
    }

    fn optional_scalar_kind(field: &Field) -> Option<Scalar> {
        match field.shape {
            FieldShape::Singular {
                value: ValueType::Scalar(scalar),
                presence: Presence::Explicit,
                ..
            } => Some(scalar),
            _ => None,
        }
    }

    pub(crate) fn unoptimized_decode_support(&self) -> String {
        let mut out = String::from(
            "macro_rules! read_or_return { ($read:expr) => { match $read { Ok(value)=>value,Err(error)=>return Err(error) } }; }\n\
             mod __optional_scalar {\n",
        );
        for &(scalar, name) in VIEW_SCALAR_MERGERS {
            if !self
                .schema
                .fields
                .iter()
                .any(|field| Self::optional_scalar_kind(field) == Some(scalar))
            {
                continue;
            }
            let value = ValueType::Scalar(scalar);
            let ty = self.view_value_type(value);
            let read = self.view_read_with(value, "input", DecodeErrorHandling::Direct);
            out.push_str("#[inline(always)] pub(super) fn ");
            out.push_str(name);
            let (lifetime, input) = match scalar {
                Scalar::String | Scalar::Bytes => ("<'a>", "&'a [u8]"),
                _ => ("", "&[u8]"),
            };
            out.push_str(lifetime);
            out.push_str("(destination:&mut Option<");
            out.push_str(&ty);
            out.push_str(">,input:&mut ");
            out.push_str(input);
            out.push_str(")->Result<(),");
            out.push_str(RT);
            out.push_str("::DecodeError>{*destination=Some(");
            out.push_str(&read);
            out.push_str(");Ok(())}\n");
        }
        out.push_str("}\n");
        out
    }

    fn optional_view_scalar_merge_name(&self, field: &Field) -> Option<&'static str> {
        if !self.unoptimized {
            return None;
        }
        let scalar = Self::optional_scalar_kind(field)?;
        let (_, merger) = VIEW_SCALAR_MERGERS
            .iter()
            .find(|(kind, _)| *kind == scalar)?;
        Some(merger)
    }

    fn decode_field(&self, field: &Field) -> String {
        let slot = self.slot(field);
        let number = field.number.get();
        if let FieldShape::Map { key, value, .. } = field.shape {
            let key_ty = Self::scalar_type(key, BytesStorage::Vector);
            let val_ty = self.value_type(value, field.bytes_storage);
            let mut out = format!(
                "({number},{RT}::encoding::WireType::LengthDelimited)=>{{context.register_element_memory(::std::mem::size_of::<({key_ty},{val_ty})>())?;let context=context.descend()?;let n={RT}::encoding::decode_varint(input)?;if n>u64::from({RT}::MAX_MESSAGE_BYTES){{return Err({RT}::DecodeError::MessageTooLarge);}}\nif n as usize>input.remaining(){{return Err({RT}::DecodeError::UnexpectedEof);}}let limit=input.remaining()-n as usize;let mut key: {key_ty}=::core::default::Default::default();let mut value: {val_ty}=::core::default::Default::default();while input.remaining()>limit{{let item={RT}::encoding::Tag::decode(input)?;match item.field_number(){{1=>{{{RT}::encoding::check_wire_type(item,{RT}::encoding::WireType::from_u32({})?)?;key={};}},2=>{{",
                Self::wire(ValueType::Scalar(key)),
                self.read_value(ValueType::Scalar(key), BytesStorage::Vector, "input")
            );
            out.push_str(&format!(
                "{RT}::encoding::check_wire_type(item,{RT}::encoding::WireType::from_u32({})?)?;",
                Self::wire(value)
            ));
            if let ValueType::Message(_, encoding) = value {
                if encoding == MessageEncoding::Group {
                    out.push_str(&format!(
                        "{RT}::Message::merge_group(&mut value,input,context,2)?;"
                    ));
                } else {
                    out.push_str(&format!(
                        "{RT}::Message::merge_length_delimited(&mut value,input,context)?;"
                    ));
                }
            } else if let ValueType::Enumeration(id) = value
                && !self.schema.enumeration(id).open
            {
                out.push_str(&format!(
                    "if let Some(v)={}{{value=v;}}else{{context.register_unknown_field()?;}}",
                    self.read_value(value, field.bytes_storage, "input")
                ));
            } else {
                out.push_str(&format!(
                    "value={};",
                    self.read_value(value, field.bytes_storage, "input")
                ));
            }
            out.push_str(&format!("}},_=>{RT}::encoding::skip_unknown_field(item,input,context)?,}}}}\nif input.remaining()!=limit{{return Err({RT}::DecodeError::UnexpectedEof);}}self.{slot}.insert(key,value);Ok(())}},"));
            return out;
        }
        let value = match field.shape {
            FieldShape::Singular { value, .. }
            | FieldShape::Repeated { value, .. }
            | FieldShape::Oneof { value, .. } => value,
            _ => unreachable!(),
        };
        let wire = Self::wire(value);
        let wire_name = Self::wire_name(wire);
        let mut out = String::new();
        if matches!(field.shape, FieldShape::Repeated { .. }) && value.is_packable() {
            let expression = self.read_value(value, field.bytes_storage, "&mut packed");
            let charge = format!(
                "context.register_element_memory(::std::mem::size_of::<{}>())?;",
                self.value_type(value, field.bytes_storage)
            );
            let push = if let ValueType::Enumeration(id) = value
                && !self.schema.enumeration(id).open
            {
                format!(
                    "if let Some(v)={expression}{{{charge}self.{slot}.push(v);}}else{{context.register_unknown_field()?;}} "
                )
            } else {
                format!("let v={expression};{charge}self.{slot}.push(v);")
            };
            out.push_str(&format!("({number},{RT}::encoding::WireType::LengthDelimited)=>{{let n={RT}::encoding::decode_varint(input)?;let n=usize::try_from(n).map_err(|_|{RT}::DecodeError::MessageTooLarge)?;if n>input.remaining(){{return Err({RT}::DecodeError::UnexpectedEof);}}let mut packed=input.take(n);while packed.has_remaining(){{{push}}}Ok(())}},"));
        }
        out.push_str(&format!(
            "({number},{RT}::encoding::WireType::{wire_name})=>{{"
        ));
        let result_tail = if self.unoptimized { "" } else { "?;Ok(())" };
        if matches!(
            field.shape,
            FieldShape::Singular {
                presence: Presence::Explicit,
                ..
            }
        ) && matches!(value, ValueType::Scalar(Scalar::Bytes))
            && field.bytes_storage == BytesStorage::Vector
        {
            out.push_str(&format!(
                "{RT}::types::merge_optional_bytes(&mut self.{slot},input){result_tail}}},"
            ));
            return out;
        }
        if matches!(
            field.shape,
            FieldShape::Singular {
                presence: Presence::Explicit,
                ..
            }
        ) && matches!(value, ValueType::Scalar(Scalar::String))
        {
            out.push_str(&format!(
                "{RT}::types::merge_optional_string(&mut self.{slot},input){result_tail}}},"
            ));
            return out;
        }
        if matches!(
            field.shape,
            FieldShape::Singular {
                presence: Presence::Implicit | Presence::Required,
                ..
            }
        ) {
            let merge = match value {
                ValueType::Scalar(Scalar::String) => Some("merge_string"),
                ValueType::Scalar(Scalar::Bytes) if field.bytes_storage == BytesStorage::Vector => {
                    Some("merge_bytes")
                }
                _ => None,
            };
            if let Some(merge) = merge {
                out.push_str(&format!(
                    "{RT}::types::{merge}(&mut self.{slot},input){result_tail}}},"
                ));
                return out;
            }
        }
        if let ValueType::Message(id, encoding) = value {
            let merge = if encoding == MessageEncoding::Group {
                format!("merge_group(input,context,{number})")
            } else {
                "merge_length_delimited(input,context)".into()
            };
            match field.shape {
                FieldShape::Singular { .. } => {
                    out.push_str(&format!(
                        "self.{slot}.get_or_insert_default().{merge}{result_tail}}},"
                    ));
                    return out;
                }
                FieldShape::Repeated { .. } => {
                    out.push_str(&format!(
                        "context.register_element_memory(::std::mem::size_of::<{}>())?;let mut value={}::default();value.{merge}?;self.{slot}.push(value);",
                        self.message_path(id),
                        self.message_path(id)
                    ));
                }
                FieldShape::Oneof { owner, .. } => {
                    let path = self.oneof_path(owner);
                    let variant = ident(&upper_camel(&field.name));
                    let (existing_tail, inserted_tail, arm_tail) = if self.unoptimized {
                        ("", "Ok(())", "")
                    } else {
                        ("?;", "", "Ok(())")
                    };
                    out.push_str(&format!(
                        "if let Some({path}::{variant}(value))=&mut self.{slot}{{value.{merge}{existing_tail}}}else{{let mut value={}::default();value.{merge}?;self.{slot}=Some({path}::{variant}(::std::boxed::Box::new(value)));{inserted_tail}}}{arm_tail}}},",
                        self.message_path(id)
                    ));
                    return out;
                }
                _ => unreachable!(),
            }
        } else {
            if matches!(field.shape, FieldShape::Repeated { .. })
                && matches!(value, ValueType::Scalar(Scalar::String | Scalar::Bytes))
            {
                out.push_str(&format!(
                    "context.register_element_memory(::std::mem::size_of::<{}>())?;",
                    self.value_type(value, field.bytes_storage)
                ));
            }
            let expr = self.read_value(value, field.bytes_storage, "input");
            let closed =
                matches!(value,ValueType::Enumeration(id)if !self.schema.enumeration(id).open);
            if closed {
                out.push_str(&format!("if let Some(value)={expr}{{"));
            } else {
                out.push_str(&format!("let value={expr};"));
            }
            if matches!(field.shape, FieldShape::Repeated { .. }) && value.is_packable() {
                out.push_str(&format!(
                    "context.register_element_memory(::std::mem::size_of::<{}>())?;",
                    self.value_type(value, field.bytes_storage)
                ));
            }
            match field.shape {
                FieldShape::Singular {
                    presence: Presence::Explicit,
                    ..
                } => out.push_str(&format!("self.{slot}=Some(value);")),
                FieldShape::Singular { .. } => out.push_str(&format!("self.{slot}=value;")),
                FieldShape::Repeated { .. } => out.push_str(&format!("self.{slot}.push(value);")),
                FieldShape::Oneof { owner, .. } => out.push_str(&format!(
                    "self.{slot}=Some({}::{}(value));",
                    self.oneof_path(owner),
                    ident(&upper_camel(&field.name))
                )),
                _ => unreachable!(),
            }
            if closed {
                if self.unoptimized {
                    out.push_str("Ok(())}else{context.register_unknown_field()}},");
                    return out;
                }
                out.push_str("}else{context.register_unknown_field()?;}");
            }
        }
        out.push_str("Ok(())},");
        out
    }
}

impl Emitter<'_> {
    pub(crate) fn modules(&self, views: bool) -> Module {
        let mut root = Module::default();
        for (index, enumeration) in self.schema.enumerations.iter().enumerate() {
            root.at(&self.scope(enumeration.parent))
                .items
                .push(Declaration::Enum(EnumId(index)));
        }
        for (index, message) in self.schema.messages.iter().enumerate() {
            if message.map_entry {
                continue;
            }
            let id = MessageId(index);
            let items = &mut root.at(&self.scope(message.parent)).items;
            items.push(Declaration::Message(id));
            if views {
                items.push(Declaration::View(id));
            }
            if !message.oneofs.is_empty() {
                let items = &mut root.at(&self.scope(Some(id))).items;
                for &oneof in &message.oneofs {
                    items.push(Declaration::Oneof(oneof));
                    if views {
                        items.push(Declaration::ViewOneof(oneof));
                    }
                }
            }
        }
        root
    }

    pub(crate) fn view_path(&self, id: MessageId) -> String {
        let message = self.schema.message(id);
        self.path(message.parent, &format!("{}View", message.name))
    }
    pub(crate) fn view_oneof_path(&self, id: OneofId) -> String {
        let group = self.schema.oneof(id);
        self.path(
            Some(group.owner),
            &format!("{}View", upper_camel(&group.name)),
        )
    }
    fn view_oneof_lifetime(&self, id: OneofId) -> bool {
        self.schema.oneof(id).fields.iter().any(|field| {
            matches!(
                self.schema.field(*field).shape,
                FieldShape::Oneof {
                    value: ValueType::Message(..)
                        | ValueType::Scalar(Scalar::String | Scalar::Bytes),
                    ..
                }
            )
        })
    }
    fn view_value_type(&self, value: ValueType) -> String {
        match value {
            ValueType::Scalar(Scalar::String) => "&'a str".into(),
            ValueType::Scalar(Scalar::Bytes) => "&'a [u8]".into(),
            ValueType::Message(id, _) => format!("{}<'a>", self.view_path(id)),
            _ => self.value_type(value, BytesStorage::Vector),
        }
    }
    fn view_field_type(&self, field: &Field) -> String {
        match field.shape {
            FieldShape::Singular {
                value: ValueType::Message(id, _),
                ..
            } => format!("{RT}::MessageFieldView<{}<'a>>", self.view_path(id)),
            FieldShape::Singular {
                value,
                presence: Presence::Explicit,
            } => format!("::core::option::Option<{}>", self.view_value_type(value)),
            FieldShape::Singular { value, .. } => self.view_value_type(value),
            FieldShape::Repeated { value, .. } => {
                format!("{RT}::RepeatedView<'a,{}>", self.view_value_type(value))
            }
            FieldShape::Map { key, value, .. } => format!(
                "{RT}::MapView<'a,{},{}>",
                self.view_value_type(ValueType::Scalar(key)),
                self.view_value_type(value)
            ),
            FieldShape::Oneof { .. } => unreachable!(),
        }
    }
    fn view_default(&self, field: &Field) -> String {
        match field.shape {
            FieldShape::Singular {
                value: ValueType::Message(..),
                ..
            } => format!("{RT}::MessageFieldView::unset()"),
            FieldShape::Repeated { .. } => {
                format!("{RT}::RepeatedView::new(::std::vec::Vec::new())")
            }
            FieldShape::Map { .. } => format!("{RT}::MapView::new(::std::vec::Vec::new())"),
            FieldShape::Singular {
                presence: Presence::Explicit,
                ..
            }
            | FieldShape::Oneof { .. } => "None".into(),
            FieldShape::Singular {
                value: ValueType::Scalar(Scalar::String),
                ..
            } => "\"\"".into(),
            FieldShape::Singular {
                value: ValueType::Scalar(Scalar::Bytes),
                ..
            } => "&[]".into(),
            _ => self.default_field(field),
        }
    }
    fn view_read(&self, value: ValueType, input: &str) -> String {
        self.view_read_with(value, input, self.read_error_handling())
    }

    fn view_read_with(
        &self,
        value: ValueType,
        input: &str,
        error_handling: DecodeErrorHandling,
    ) -> String {
        let (before, after) = error_handling.tokens();
        let reader = match value {
            ValueType::Scalar(Scalar::String) => "borrow_str",
            ValueType::Scalar(Scalar::Bytes) => "borrow_bytes",
            _ => return self.read_value_with(value, BytesStorage::Vector, input, error_handling),
        };
        format!("{before}{RT}::types::{reader}({input}){after}")
    }
    fn promotion_is_copy(value: ValueType) -> bool {
        !matches!(
            value,
            ValueType::Scalar(Scalar::String | Scalar::Bytes) | ValueType::Message(..)
        )
    }

    fn promoted(&self, value: ValueType, storage: BytesStorage, input: &str) -> String {
        let dereferenced = input
            .strip_prefix('&')
            .map_or_else(|| format!("*{input}"), str::to_owned);
        match value {
            ValueType::Scalar(Scalar::String) => format!("({dereferenced}).to_owned()"),
            ValueType::Scalar(Scalar::Bytes) if storage == BytesStorage::Shared => {
                format!("{RT}::view::bytes_from_source(source,{input})")
            }
            ValueType::Scalar(Scalar::Bytes) => format!("({dereferenced}).to_vec()"),
            ValueType::Message(..) => {
                format!("{RT}::MessageView::to_owned_from_source({input},source)?")
            }
            _ => dereferenced,
        }
    }
    fn view_oneof_source(&self, group: &Oneof, id: OneofId) -> String {
        let name = format!("{}View", upper_camel(&group.name));
        let lifetime = if self.view_oneof_lifetime(id) {
            "<'a>"
        } else {
            ""
        };
        let mut out =
            format!("#[derive(Clone,Debug,PartialEq)]#[non_exhaustive]pub enum {name}{lifetime}{{");
        for field in &group.fields {
            let field = self.schema.field(*field);
            let FieldShape::Oneof { value, .. } = field.shape else {
                unreachable!()
            };
            let mut ty = self.view_value_type(value);
            if matches!(value, ValueType::Message(..)) {
                ty = format!("::std::boxed::Box<{ty}>");
            }
            out.push_str(&format!("{}({ty}),", ident(&upper_camel(&field.name))));
        }
        out.push_str("}\n");
        out
    }
    fn view_encode_field(&self, field: &Field, write: bool) -> String {
        let mut out = self
            .encode_field(field, write)
            .replace(&format!("{RT}::Message::"), &format!("{RT}::ViewEncode::"));
        if let FieldShape::Oneof { owner, .. } = field.shape {
            out = out.replace(&self.oneof_path(owner), &self.view_oneof_path(owner));
        }
        out
    }
    fn view_decode_field(&self, field: &Field, required_bit: Option<usize>) -> String {
        let number = field.number.get();
        let slot = self.slot(field);
        if let FieldShape::Map { key, value, .. } = field.shape {
            let kt = self.view_value_type(ValueType::Scalar(key));
            let vt = self.view_value_type(value);
            let key_default = if key == Scalar::String {
                "\"\""
            } else {
                "::core::default::Default::default()"
            };
            let value_default = match value {
                ValueType::Scalar(Scalar::String) => "\"\"",
                ValueType::Scalar(Scalar::Bytes) => "&[]",
                _ => "::core::default::Default::default()",
            };
            let mut out = format!(
                "({number},{RT}::encoding::WireType::LengthDelimited)=>{{context.register_element_memory(::std::mem::size_of::<({kt},{vt})>())?;let context=context.descend()?;let mut entry={RT}::types::borrow_bytes(input)?;let mut key: {kt}={key_default};let mut value: {vt}={value_default};while !entry.is_empty(){{let item={RT}::encoding::Tag::decode(&mut entry)?;match item.field_number(){{1=>{{{RT}::encoding::check_wire_type(item,{RT}::encoding::WireType::from_u32({})?)?;key={};}},2=>{{{RT}::encoding::check_wire_type(item,{RT}::encoding::WireType::from_u32({})?)?;",
                Self::wire(ValueType::Scalar(key)),
                self.view_read(ValueType::Scalar(key), "&mut entry"),
                Self::wire(value)
            );
            if let ValueType::Message(_, encoding) = value {
                let payload = if encoding == MessageEncoding::Group {
                    format!("{RT}::types::borrow_group(&mut entry,2,child_context.depth())?")
                } else {
                    format!("{RT}::types::borrow_bytes(&mut entry)?")
                };
                out.push_str(&format!("let child_context=context.descend()?;let payload={payload};{RT}::view::merge_generated_view(&mut value,payload,child_context)?;"));
            } else if matches!(value,ValueType::Enumeration(id)if !self.schema.enumeration(id).open)
            {
                out.push_str(&format!(
                    "if let Some(v)={}{{value=v;}}else{{context.register_unknown_field()?;}}",
                    self.view_read(value, "&mut entry")
                ));
            } else {
                out.push_str(&format!("value={};", self.view_read(value, "&mut entry")));
            }
            out.push_str(&format!("}},_=>{RT}::encoding::skip_unknown_field(item,&mut entry,context)?,}}}}self.{slot}.push(key,value);Ok(())}},"));
            return out;
        }
        let value = match field.shape {
            FieldShape::Singular { value, .. }
            | FieldShape::Repeated { value, .. }
            | FieldShape::Oneof { value, .. } => value,
            _ => unreachable!(),
        };
        let wire = Self::wire(value);
        let wn = Self::wire_name(wire);
        let mut out = String::new();
        if matches!(field.shape, FieldShape::Repeated { .. }) && value.is_packable() {
            let expr = self.view_read(value, "&mut packed");
            let charge = format!(
                "context.register_element_memory(::std::mem::size_of::<{}>())?;",
                self.view_value_type(value)
            );
            let push = if matches!(value,ValueType::Enumeration(id)if !self.schema.enumeration(id).open)
            {
                format!(
                    "if let Some(v)={expr}{{{charge}self.{slot}.push(v);}}else{{context.register_unknown_field()?;}} "
                )
            } else {
                format!("let v={expr};{charge}self.{slot}.push(v);")
            };
            out.push_str(&format!("({number},{RT}::encoding::WireType::LengthDelimited)=>{{let mut packed={RT}::types::borrow_bytes(input)?;while !packed.is_empty(){{{push}}}Ok(())}},"));
        }
        out.push_str(&format!("({number},{RT}::encoding::WireType::{wn})=>{{"));
        if let Some(merge) = self.optional_view_scalar_merge_name(field) {
            out.push_str(self.base);
            out.push_str("::__optional_scalar::");
            out.push_str(merge);
            out.push_str("(&mut self.");
            out.push_str(&slot);
            out.push_str(",input)},");
            return out;
        }
        if let ValueType::Message(id, encoding) = value {
            let (before, after) = self.read_error_handling().tokens();
            if matches!(field.shape, FieldShape::Repeated { .. }) {
                out.push_str(&format!(
                    "{before}context.register_element_memory(::std::mem::size_of::<{}<'a>>()){after};",
                    self.view_path(id)
                ));
            }
            let payload = if encoding == MessageEncoding::Group {
                format!(
                    "{before}{RT}::types::borrow_group(input,{number},child_context.depth()){after}"
                )
            } else {
                format!("{before}{RT}::types::borrow_bytes(input){after}")
            };
            out.push_str(&format!(
                "let child_context={before}context.descend(){after};let payload={payload};"
            ));
            match field.shape{
                FieldShape::Singular{..}=>out.push_str(&format!("if let Some(value)=self.{slot}.as_mut(){{{before}{RT}::view::merge_generated_view(value,payload,child_context){after};}}else{{self.{slot}={RT}::MessageFieldView::set({before}<{}<'a>as {RT}::MessageView<'a>>::decode_view_with_ctx(payload,child_context){after});}}",self.view_path(id))),
                FieldShape::Repeated{..}=>out.push_str(&format!("self.{slot}.push({before}<{}<'a>as {RT}::MessageView<'a>>::decode_view_with_ctx(payload,child_context){after});",self.view_path(id))),
                FieldShape::Oneof{owner,..}=>{let path=self.view_oneof_path(owner);let variant=ident(&upper_camel(&field.name));out.push_str(&format!("if let Some({path}::{variant}(value))=&mut self.{slot}{{{before}{RT}::view::merge_generated_view(value.as_mut(),payload,child_context){after};}}else{{self.{slot}=Some({path}::{variant}(::std::boxed::Box::new({before}<{}<'a>as {RT}::MessageView<'a>>::decode_view_with_ctx(payload,child_context){after})));}}",self.view_path(id)));},_=>unreachable!(),
            }
        } else {
            if matches!(field.shape, FieldShape::Repeated { .. })
                && matches!(value, ValueType::Scalar(Scalar::String | Scalar::Bytes))
            {
                out.push_str(&format!(
                    "context.register_element_memory(::std::mem::size_of::<{}>())?;",
                    self.view_value_type(value)
                ));
            }
            let expr = self.view_read(value, "input");
            let closed =
                matches!(value,ValueType::Enumeration(id)if !self.schema.enumeration(id).open);
            if closed {
                out.push_str(&format!("if let Some(value)={expr}{{"));
            } else {
                out.push_str(&format!("let value={expr};"));
            }
            if matches!(field.shape, FieldShape::Repeated { .. }) && value.is_packable() {
                out.push_str(&format!(
                    "context.register_element_memory(::std::mem::size_of::<{}>())?;",
                    self.view_value_type(value)
                ));
            }
            match field.shape {
                FieldShape::Singular {
                    presence: Presence::Explicit,
                    ..
                } => out.push_str(&format!("self.{slot}=Some(value);")),
                FieldShape::Singular { .. } => out.push_str(&format!("self.{slot}=value;")),
                FieldShape::Repeated { .. } => out.push_str(&format!("self.{slot}.push(value);")),
                FieldShape::Oneof { owner, .. } => out.push_str(&format!(
                    "self.{slot}=Some({}::{}(value));",
                    self.view_oneof_path(owner),
                    ident(&upper_camel(&field.name))
                )),
                _ => unreachable!(),
            }
            if let Some(bit) = required_bit {
                out.push_str(&format!(
                    "self.__required_seen_{}|={}u64;",
                    bit / 64,
                    1u64 << (bit % 64)
                ));
            }
            if closed {
                out.push_str("}else{context.register_unknown_field()?;}");
            }
        }
        out.push_str("Ok(())},");
        out
    }
    fn view_source(&self, message: &Message, id: MessageId) -> String {
        let inline_attr = if self.unoptimized { "#[inline] " } else { "" };
        let (before, after) = self.read_error_handling().tokens();
        let name = ident(&format!("{}View", message.name));
        let owned = self.message_path(id);
        let mut required_bits = BTreeMap::new();
        for field_id in &message.fields {
            if matches!(
                self.schema.field(*field_id).shape,
                FieldShape::Singular {
                    value: ValueType::Scalar(_) | ValueType::Enumeration(_),
                    presence: Presence::Required,
                }
            ) {
                required_bits.insert(*field_id, required_bits.len());
            }
        }
        let seen_words = required_bits.len().div_ceil(64);
        let mut out = format!("#[derive(Clone,PartialEq)]#[non_exhaustive]pub struct {name}<'a>{{");
        for field in &message.fields {
            let field = self.schema.field(*field);
            if !matches!(field.shape, FieldShape::Oneof { .. }) {
                out.push_str(&format!(
                    "pub {}: {},\n",
                    member(&field.name),
                    self.view_field_type(field)
                ));
            }
        }
        for group in &message.oneofs {
            let oneof = self.schema.oneof(*group);
            out.push_str(&format!(
                "pub {}: ::core::option::Option<{}{}>,",
                member(&oneof.name),
                self.view_oneof_path(*group),
                if self.view_oneof_lifetime(*group) {
                    "<'a>"
                } else {
                    ""
                }
            ));
        }
        for word in 0..seen_words {
            out.push_str(&format!("__required_seen_{word}:u64,"));
        }
        out.push_str("_lifetime: ::core::marker::PhantomData<&'a()>,}\n");
        let mut initial = String::new();
        for field in &message.fields {
            let field = self.schema.field(*field);
            if !matches!(field.shape, FieldShape::Oneof { .. }) {
                initial.push_str(&format!(
                    "{}: {},\n",
                    member(&field.name),
                    self.view_default(field)
                ));
            }
        }
        for group in &message.oneofs {
            initial.push_str(&format!(
                "{}:None,\n",
                member(&self.schema.oneof(*group).name)
            ));
        }
        for word in 0..seen_words {
            initial.push_str(&format!("__required_seen_{word}:0,"));
        }
        initial.push_str("_lifetime: ::core::marker::PhantomData,");
        let (start, end) = if self.unoptimized {
            ("const {", "}")
        } else {
            ("", "")
        };
        out.push_str(&format!("impl<'a>::core::default::Default for {name}<'a>{{fn default()->Self{{{start}Self{{{initial}}}{end}}}}}impl<'v>{RT}::DefaultViewInstance for {name}<'v>{{{inline_attr}fn default_view_instance<'b>()->&'b Self where Self:'b{{static INSTANCE:{name}<'static>={name}{{{initial}}};&INSTANCE}}}}\n"));
        let mut presence_methods = String::new();
        for field_id in &message.fields {
            let field = self.schema.field(*field_id);
            if let FieldShape::Singular {
                value,
                presence: Presence::Required,
            } = field.shape
            {
                let accessor = ident(&format!("has_{}", field.name.to_snake_case()));
                let present = if matches!(value, ValueType::Message(..)) {
                    format!("self.{}.is_set()", member(&field.name))
                } else {
                    let bit = required_bits[field_id];
                    format!(
                        "self.__required_seen_{}&{}u64!=0",
                        bit / 64,
                        1u64 << (bit % 64)
                    )
                };
                presence_methods.push_str(&format!(
                    "#[must_use]#[inline]pub const fn {accessor}(&self)->bool{{{present}}}"
                ));
            }
        }
        if !presence_methods.is_empty() {
            out.push_str(&format!("impl<'a>{name}<'a>{{{presence_methods}}}\n"));
        }
        out.push_str(&format!("impl<'a>::core::fmt::Debug for {name}<'a>{{{inline_attr}fn fmt(&self,f:&mut ::core::fmt::Formatter<'_>)->::core::fmt::Result{{let mut d=f.debug_struct({name:?});"));
        for field in &message.fields {
            let field = self.schema.field(*field);
            if !matches!(field.shape, FieldShape::Oneof { .. }) {
                let n = member(&field.name);
                out.push_str(&format!("d.field({n:?},&self.{n});\n"));
            }
        }
        for group in &message.oneofs {
            let n = member(&self.schema.oneof(*group).name);
            out.push_str(&format!("d.field({n:?},&self.{n});\n"));
        }
        out.push_str("d.finish()}}\n");
        out.push_str(&format!("impl<'a>{RT}::owned_view::sealed::View for {name}<'a>{{}}impl {RT}::ViewReborrow for {name}<'static>{{type Reborrowed<'b>={name}<'b>;{inline_attr}fn reborrow<'b>(this:&'b Self)->&'b Self::Reborrowed<'b>{{this}}}}impl<'a>{RT}::MessageName for {name}<'a>{{const NAME:&'static str=<{owned} as {RT}::MessageName>::NAME;const PACKAGE:&'static str=<{owned} as {RT}::MessageName>::PACKAGE;const FULL_NAME:&'static str=<{owned} as {RT}::MessageName>::FULL_NAME;const TYPE_URL:&'static str=<{owned} as {RT}::MessageName>::TYPE_URL;}}\n"));
        let dispatch = if message.fields.is_empty() {
            ""
        } else {
            "match(tag.field_number(),tag.wire_type()){ "
        };
        out.push_str(&format!("impl<'a>{RT}::MessageView<'a> for {name}<'a>{{type Owned={owned};{inline_attr}fn decode_view_with_ctx(input:&'a[u8],context:{RT}::DecodeContext<'_>)->Result<Self,{RT}::DecodeError>{{let mut value=Self::default();{before}{RT}::view::merge_generated_view(&mut value,input,context){after};Ok(value)}}{inline_attr}fn merge_view_field(&mut self,tag:{RT}::encoding::Tag,cur:&'a[u8],_before_tag:&'a[u8],context:{RT}::DecodeContext<'_>)->Result<&'a[u8],{RT}::DecodeError>{{let _=&context;let mut cur=cur;let input=&mut cur;let result={dispatch}"));
        for field in &message.fields {
            out.push_str(
                &self.view_decode_field(
                    self.schema.field(*field),
                    required_bits.get(field).copied(),
                ),
            );
            out.push('\n');
        }
        self.emit_wire_mismatches(
            message.fields.iter().map(|field| self.schema.field(*field)),
            &mut out,
        );
        let (fallback, end) = if message.fields.is_empty() {
            ("", "")
        } else {
            ("_=>", ",}")
        };
        out.push_str(&format!("{fallback}{RT}::encoding::skip_unknown_field(tag,input,context){end};{before}result{after};Ok(cur)}}{inline_attr}fn to_owned_message(&self)->Result<Self::Owned,{RT}::DecodeError>{{self.to_owned_from_source(None)}}{inline_attr}fn to_owned_from_source(&self,source: ::core::option::Option<&::bytes::Bytes>)->Result<Self::Owned,{RT}::DecodeError>{{let _=&source;Ok({owned}{{"));
        for field in &message.fields {
            let field = self.schema.field(*field);
            let slot = member(&field.name);
            let expr = match field.shape {
                FieldShape::Oneof { .. } => continue,
                FieldShape::Singular {
                    value: ValueType::Message(..),
                    ..
                } => format!(
                    "match self.{slot}.as_option(){{Some(v)=>{RT}::MessageField::some({RT}::MessageView::to_owned_from_source(v,source)?),None=>{RT}::MessageField::none()}}"
                ),
                FieldShape::Singular {
                    value,
                    presence: Presence::Explicit,
                } if self.unoptimized && Self::promotion_is_copy(value) => format!("self.{slot}"),
                FieldShape::Singular {
                    value,
                    presence: Presence::Explicit,
                } => format!(
                    "self.{slot}.as_ref().map(|v|{})",
                    self.promoted(value, field.bytes_storage, "v")
                ),
                FieldShape::Singular { value, .. } => {
                    self.promoted(value, field.bytes_storage, &format!("&self.{slot}"))
                }
                FieldShape::Repeated {
                    value: ValueType::Message(..),
                    ..
                } => format!(
                    "self.{slot}.iter().map(|v|{RT}::MessageView::to_owned_from_source(v,source)).collect::<Result<_,{RT}::DecodeError>>()?"
                ),
                FieldShape::Repeated { value, .. }
                    if self.unoptimized && Self::promotion_is_copy(value) =>
                {
                    format!("self.{slot}.to_vec()")
                }
                FieldShape::Repeated { value, .. } if self.unoptimized => format!(
                    "self.{slot}.iter().map(|v|{}).collect()",
                    self.promoted(value, field.bytes_storage, "v")
                ),
                FieldShape::Repeated { value, .. } => format!(
                    "self.{slot}.iter().map(|v|Ok({})).collect::<Result<_,{RT}::DecodeError>>()?",
                    self.promoted(value, field.bytes_storage, "v")
                ),
                FieldShape::Map { key, value, .. } => format!(
                    "self.{slot}.iter().map(|(k,v)|Ok(({},{}))).collect::<Result<_,{RT}::DecodeError>>()?",
                    self.promoted(ValueType::Scalar(key), BytesStorage::Vector, "k"),
                    self.promoted(value, field.bytes_storage, "v")
                ),
            };
            out.push_str(&format!("{slot}: {expr},\n"));
        }
        for group in &message.oneofs {
            let oneof = self.schema.oneof(*group);
            let slot = member(&oneof.name);
            if oneof.fields.len() == 1 {
                let field = self.schema.field(oneof.fields[0]);
                let FieldShape::Oneof { value, .. } = field.shape else {
                    unreachable!()
                };
                if !matches!(value, ValueType::Message(..)) {
                    let variant = ident(&upper_camel(&field.name));
                    let promoted = self.promoted(value, field.bytes_storage, "v");
                    out.push_str(&format!("{slot}:self.{slot}.as_ref().map(|{}::{variant}(v)|{}::{variant}({promoted})),",self.view_oneof_path(*group),self.oneof_path(*group)));
                    continue;
                }
            }
            out.push_str(&format!("{slot}:match &self.{slot}{{None=>None,"));
            for fid in &oneof.fields {
                let field = self.schema.field(*fid);
                let FieldShape::Oneof { value, .. } = field.shape else {
                    unreachable!()
                };
                let variant = ident(&upper_camel(&field.name));
                let v = if matches!(value, ValueType::Message(..)) {
                    "v.as_ref()"
                } else {
                    "v"
                };
                let mut promoted = self.promoted(value, field.bytes_storage, v);
                if matches!(value, ValueType::Message(..)) {
                    promoted = format!("::std::boxed::Box::new({promoted})");
                }
                out.push_str(&format!(
                    "Some({}::{variant}(v))=>Some({}::{variant}({promoted})),\n",
                    self.view_oneof_path(*group),
                    self.oneof_path(*group)
                ));
            }
            out.push_str("},");
        }
        out.push_str("})}}\n");
        let mut fields = message
            .fields
            .iter()
            .map(|field| self.schema.field(*field))
            .collect::<Vec<_>>();
        let positions: BTreeMap<_, _> = message
            .oneofs
            .iter()
            .map(|id| {
                (
                    *id,
                    self.schema
                        .oneof(*id)
                        .fields
                        .iter()
                        .map(|field| self.schema.field(*field).number.get())
                        .min()
                        .expect("oneof member"),
                )
            })
            .collect();
        fields.sort_by_key(|field| match field.shape {
            FieldShape::Oneof { owner, .. } => (positions[&owner], field.number.get()),
            _ => (field.number.get(), field.number.get()),
        });
        let mutable = if fields.is_empty() { "" } else { "mut " };
        out.push_str(&format!("impl<'a>{RT}::ViewEncode<'a> for {name}<'a>{{{inline_attr}fn compute_size(&self,cache:&mut {RT}::SizeCache)->u32{{let _=&cache;let {mutable}size=0u64;"));
        self.encode_fields(&mut out, &fields, |field| {
            self.view_encode_field(field, false)
        });
        out.push_str(&format!("{RT}::saturate_size(size)}}fn write_to(&self,cache:&mut {RT}::SizeCache,output:&mut impl {RT}::EncodeSink){{let _=&cache;let _=&output;"));
        self.encode_fields(&mut out, &fields, |field| {
            self.view_encode_field(field, true)
        });
        out.push_str("}}\n");
        out.push_str(&self.owned_view_source(message, id, inline_attr));
        out
    }
    fn owned_view_source(&self, message: &Message, id: MessageId, inline_attr: &str) -> String {
        let name = ident(&format!("{}OwnedView", message.name));
        let view = ident(&format!("{}View", message.name));
        let owned = self.message_path(id);
        let inner = format!("{RT}::OwnedView<{view}<'static>>");
        let share = self.unoptimized && message.full_name != ".whatsapp.Message";
        let doc = if share { "#[cfg(doc)]\n" } else { "" };
        let mut out = String::new();
        if share {
            let shared = format!("{}::__shared_owned_view_handle", self.base);
            out.push_str(&format!(
                "#[cfg(not(doc))]impl<'a>{shared}::HandleName for {view}<'a>{{const HANDLE_NAME:&'static str={name:?};}}\n\
                 #[cfg(not(doc))]pub type {name}={shared}::OwnedViewHandle<{view}<'static>>;\n"
            ));
        }
        out.push_str(&format!(
            "{doc}#[derive(Clone,Debug)]pub struct {name}({inner});{doc}impl {name}{{\
             {inline_attr}pub fn decode(bytes: ::bytes::Bytes)->Result<Self,{RT}::DecodeError>{{Ok(Self({RT}::OwnedView::decode(bytes)?))}}\
             {inline_attr}pub fn decode_with_options(bytes: ::bytes::Bytes,options:&{RT}::DecodeOptions)->Result<Self,{RT}::DecodeError>{{Ok(Self({RT}::OwnedView::decode_with_options(bytes,options)?))}}\
             {inline_attr}pub fn from_owned(value:&{owned})->Result<Self,{RT}::DecodeError>{{Ok(Self({RT}::OwnedView::from_owned(value)?))}}\
             {inline_attr}pub fn view(&self)->&{view}<'_>{{self.0.reborrow()}}\
             {inline_attr}pub fn to_owned_message(&self)->{owned}{{self.0.to_owned_message()}}\
             {inline_attr}pub fn bytes(&self)->&::bytes::Bytes{{self.0.bytes()}}\
             {inline_attr}pub fn into_bytes(self)->::bytes::Bytes{{self.0.into_bytes()}}"
        ));
        if share {
            out.push_str(&format!(
                "}}\n#[allow(clippy::wrong_self_convention)]\nimpl {name}{{"
            ));
        }
        let reserved = [
            "decode",
            "decode_with_options",
            "from_owned",
            "view",
            "to_owned_message",
            "bytes",
            "into_bytes",
            "clone",
            "into",
        ];
        for fid in &message.fields {
            let field = self.schema.field(*fid);
            if matches!(field.shape, FieldShape::Oneof { .. }) {
                continue;
            }
            let slot = member(&field.name);
            if reserved.contains(&slot.as_str()) {
                continue;
            }
            let ty = self.view_field_type(field).replace("'a", "'_");
            let reference = matches!(
                field.shape,
                FieldShape::Map { .. }
                    | FieldShape::Repeated { .. }
                    | FieldShape::Singular {
                        value: ValueType::Message(..),
                        ..
                    }
            );
            let borrow = if reference { "&" } else { "" };
            out.push_str(&format!(
                "#[inline] pub fn {slot}(&self)->{borrow}{ty}{{{borrow}self.view().{slot}}}\n"
            ));
        }
        for gid in &message.oneofs {
            let group = self.schema.oneof(*gid);
            let slot = member(&group.name);
            if reserved.contains(&slot.as_str()) {
                continue;
            }
            let ty = self.view_oneof_path(*gid);
            let lifetime = if self.view_oneof_lifetime(*gid) {
                "<'_>"
            } else {
                ""
            };
            out.push_str(&format!("#[inline] pub fn {slot}(&self)->::core::option::Option<&{ty}{lifetime}>{{self.view().{slot}.as_ref()}}"));
        }
        out.push_str(&format!("}}{doc}impl From<{inner}> for {name}{{{inline_attr}fn from(value:{inner})->Self{{Self(value)}}}}{doc}impl From<{name}> for {inner}{{{inline_attr}fn from(value:{name})->Self{{value.0}}}}{doc}impl AsRef<{inner}> for {name}{{{inline_attr}fn as_ref(&self)->&{inner}{{&self.0}}}}impl {RT}::HasMessageView for {owned}{{type View<'a>={view}<'a>;type ViewHandle={name};}}\n"));
        out
    }
}

#[cfg(test)]
mod member_tests {
    use super::{ident, member, upper_camel};
    use heck::{ToSnakeCase, ToUpperCamelCase};

    #[test]
    fn case_transforms_preserve_heck_word_boundaries_and_identifier_escaping() {
        for name in [
            "",
            "_",
            "self",
            "type",
            "gen",
            "value",
            "aB",
            "sendMessage",
            "aBcD",
            "getURL",
            "URLDecoder",
            "_foo_bar_",
            "with-hyphens",
            "item2Value",
            "élanVital",
            "NÚMERO",
            "東京Data",
        ] {
            assert_eq!(member(name), ident(&name.to_snake_case()), "{name:?}");
            assert_eq!(upper_camel(name), name.to_upper_camel_case(), "{name:?}");
        }
    }
}
