//! `wacore/src/iq/mex_operations.rs`: typed inputs and outputs for every
//! persisted Relay operation.
//!
//! One `pub mod` per operation, so a caller that names one operation pulls in
//! that operation's types and nothing else.

use std::collections::{BTreeMap, HashSet};

use crate::ir::{MexIr, TypeNode};
use crate::naming::{pascal_case, rust_ident, rust_lit, snake_case, unique_ident};

// Catalog identifiers cannot start with two underscores.
const SHARED_SHAPES_MODULE: &str = "__mex_shared_shapes";
const SHARED_FIELD_PREFIX: &str = "__MexField";

const HEADER: &str = "\
//! One module per persisted GraphQL operation: typed `Variables` + `Response`
//! plus `DOC_ID`/`OPERATION_KIND`/`NAME`. Depends only on `serde`.
//!
//! Construct with `Default` and assign fields. New optional fields preserve this
//! construction path. `None` omits a key; it supplies no protocol default.
//! Shapes are inferred from a Web capture, not server-requiredness validation.

#![allow(clippy::all)]

use serde::{Deserialize, Serialize};

// Contracts absent from the pinned capture, kept at their public paths; see the sibling's provenance.
pub use super::mex_operations_unlisted::{
    biz_custom_url_get_user_graphql, create_labyrinth_backup, debug_labyrinth_inbox_snapshot, debug_labyrinth_range,
    eb_message_metadata_query, rotate_labyrinth_epoch, team_link_create_invitation,
    team_link_list_invitations, team_link_remove_invitation, upload_labyrinth_messages,
    fetch_about_status, fetch_newsletters_admin_capabilities, internal_directory_fetch_members,
};
";

pub fn preserve_compatibility(ir: &mut MexIr) -> anyhow::Result<()> {
    retain_historical_fields(ir)?;
    let retained = snapshot_retention()?;
    apply_retained_fields(ir, retained.fields)?;
    for name in [
        "BizCustomUrlGetUserGraphql",
        "CreateLabyrinthBackup",
        "DebugLabyrinthInboxSnapshot",
        "DebugLabyrinthRange",
        "EBMessageMetadataQuery",
        "RotateLabyrinthEpoch",
        "TeamLinkCreateInvitation",
        "TeamLinkListInvitations",
        "TeamLinkRemoveInvitation",
        "UploadLabyrinthMessages",
        "FetchAboutStatus",
        "FetchNewslettersAdminCapabilities",
        "InternalDirectoryFetchMembers",
    ] {
        anyhow::ensure!(
            !ir.operations.contains_key(name),
            "upstream reclaimed {name}; reconcile mex_operations_unlisted before regenerating"
        );
    }
    if let Some(op) = ir.operations.get_mut("ContactManagerCustomerProfiles") {
        // WAWebContactManagerCustomerProfilesQuery, bundle 0544c41fc2699b34,
        // bytes 353258..357878 in set d6ab7ae601ed: candidateLids is passed
        // through with [] as the nullish fallback, not converted to a string.
        // Keep the previous array API instead of propagating the IR's fallback
        // inference. A new document must be reviewed against its own source.
        anyhow::ensure!(
            op.doc_id == "29693690733569730",
            "review ContactManagerCustomerProfiles before changing its retained input shape"
        );
        // The same reviewed module passes includeCustomFields === true. It is a
        // newly captured variable, not a string-valued compatibility field.
        match op.variables_shape.get_mut("includeCustomFields") {
            Some(TypeNode::Leaf(kind)) if matches!(kind.as_str(), "string" | "boolean") => {
                *kind = "boolean".into()
            }
            _ => anyhow::bail!("review ContactManagerCustomerProfiles includeCustomFields type"),
        }
        let Some(TypeNode::Object(input)) = op.variables_shape.get_mut("input") else {
            anyhow::bail!("ContactManagerCustomerProfiles input is no longer an object");
        };
        let Some(candidate) = input.get_mut("candidate_lids") else {
            anyhow::bail!("ContactManagerCustomerProfiles lost candidate_lids");
        };
        match candidate {
            TypeNode::Leaf(kind) if kind == "string" => {
                *candidate = TypeNode::Array(vec![TypeNode::Leaf("string".into())]);
            }
            TypeNode::Array(elements) if matches!(elements.as_slice(), [TypeNode::Leaf(kind)] if kind == "string") =>
                {}
            _ => anyhow::bail!("review ContactManagerCustomerProfiles candidate_lids type"),
        }
    }
    Ok(())
}

// Retaining an optional SDK field does not assert its current server support.
// Bound each exception to the reviewed operation document and parent shape.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RetainedField {
    operation: String,
    doc_id: String,
    reviewed_doc_id: Option<String>,
    root: String,
    path: Vec<String>,
    retained: TypeNode,
    observed: Option<TypeNode>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SnapshotRetention {
    source_rev: String,
    fields: Vec<RetainedField>,
}

fn snapshot_retention() -> anyhow::Result<SnapshotRetention> {
    let retained: SnapshotRetention =
        serde_json::from_str(include_str!("../../fixtures/mex-snapshot-retention.json"))?;
    anyhow::ensure!(
        retained.source_rev == "ae3880925bacd23863cc30ec480c9f82bfd869f1",
        "historical MEX snapshot provenance changed"
    );
    Ok(retained)
}

fn retain_historical_fields(ir: &mut MexIr) -> anyhow::Result<()> {
    use anyhow::ensure;
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Fixture {
        source_rev: String,
        wa_version: String,
        fields: Vec<RetainedField>,
    }
    let fixture: Fixture =
        serde_json::from_str(include_str!("../../fixtures/mex-retained-shapes.json"))?;
    ensure!(
        fixture.source_rev == "c581c20a9d0605df49abf297f2e7cfc04ccf1ff7"
            && fixture.wa_version == "2.3000.1047483476",
        "historical MEX provenance changed"
    );
    apply_retained_fields(ir, fixture.fields)
}

fn apply_retained_fields(ir: &mut MexIr, fields: Vec<RetainedField>) -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    for entry in fields {
        let Some(op) = ir.operations.get_mut(&entry.operation) else {
            continue;
        };
        ensure!(
            op.doc_id
                == entry
                    .reviewed_doc_id
                    .as_ref()
                    .unwrap_or(&entry.doc_id)
                    .as_str(),
            "review retained MEX fields for {}",
            entry.operation
        );
        let root = match entry.root.as_str() {
            "variablesShape" => &mut op.variables_shape,
            "response" => &mut op.response,
            _ => anyhow::bail!("unsupported retained MEX root"),
        };
        let (last, parents) = entry.path.split_last().context("empty retained MEX path")?;
        let mut fields = root;
        let mut index = 0;
        while index < parents.len() {
            let node = fields
                .get_mut(&parents[index])
                .context("retained MEX parent missing")?;
            index += 1;
            let node = if parents.get(index).is_some_and(|p| p == "[]") {
                index += 1;
                let TypeNode::Array(items) = node else {
                    anyhow::bail!("retained MEX array changed");
                };
                ensure!(items.len() == 1, "retained MEX array shape changed");
                &mut items[0]
            } else {
                node
            };
            let TypeNode::Object(object) = node else {
                anyhow::bail!("retained MEX object changed");
            };
            fields = object;
        }
        let current = fields.get(last);
        ensure!(
            current == entry.observed.as_ref() || current == Some(&entry.retained),
            "retained MEX field requires review: {} {:?}",
            entry.operation,
            entry.path
        );
        fields.insert(last.clone(), entry.retained);
    }
    Ok(())
}

pub fn generate(ir: &MexIr) -> (String, String) {
    let mut out = super::header("typed mex operations", &ir.wa_version);
    out.push_str(HEADER);

    let mut used_mods = HashSet::new();
    let mut operations = Vec::new();
    let mut shape_counts = BTreeMap::new();
    for (short, op) in &ir.operations {
        // An operation named e.g. `match` would otherwise emit `pub mod match`.
        let module = unique_ident(&snake_case(short), &mut used_mods, "op");
        let mut b = Builder::default();
        // Both before either walk: a nested object inside `variables_shape` can
        // just as easily want the name `Response`.
        b.reserve("Variables");
        b.reserve("Response");
        b.register("Variables", &op.variables_shape);
        b.register("Response", &op.response);

        // Moving definitions out of this module must not change prelude name bindings.
        let can_share = !["Option", "String", "Vec"]
            .into_iter()
            .any(|name| b.by_name.contains_key(name));
        let structs = b
            .structs
            .into_iter()
            .map(|definition| {
                let shared = can_share.then(|| {
                    let (shape, arguments) = definition.shared_shape();
                    *shape_counts.entry(shape.clone()).or_insert(0) += 1;
                    (shape, arguments)
                });
                (definition, shared)
            })
            .collect::<Vec<_>>();
        operations.push((module, op, structs));
    }

    let shared_shapes: BTreeMap<_, _> = shape_counts
        .into_iter()
        .filter(|(_, count)| *count > 1)
        .enumerate()
        .map(|(index, (shape, _))| (shape, index))
        .collect();
    if !shared_shapes.is_empty() {
        out.push_str(&format!(
            "\n#[cfg(all(debug_assertions, not(doc)))]\nmod {SHARED_SHAPES_MODULE} {{\n    include!(\"mex_debug_shapes.rs\");\n}}\n",
        ));
    }

    for (operation, (module, op, structs)) in operations.into_iter().enumerate() {
        let kind = op.operation_kind.as_str();
        out.push_str(&format!("\n/// `{}` ({kind}).\n", op.original_name));
        out.push_str(&format!("pub mod {module} {{\n"));
        if structs.iter().all(|(_, shared)| {
            shared
                .as_ref()
                .is_some_and(|(shape, _)| shared_shapes.contains_key(shape))
        }) {
            out.push_str("    #[cfg(any(not(debug_assertions), doc))]\n");
        }
        out.push_str("    use super::{Deserialize, Serialize};\n\n");
        out.push_str(&format!(
            "    pub const NAME: &str = {};\n",
            rust_lit(&op.original_name)
        ));
        out.push_str(&format!(
            "    pub const DOC_ID: &str = {};\n",
            rust_lit(&op.doc_id)
        ));
        out.push_str(&format!(
            "    pub const OPERATION_KIND: &str = {};\n",
            rust_lit(kind)
        ));
        // The declared variable names, so a test can check a payload against
        // them instead of a literal transcribed from the bundle by hand.
        let keys: Vec<String> = op.variables_shape.keys().map(|k| rust_lit(k)).collect();
        out.push_str(&format!(
            "    pub const VARIABLE_KEYS: &[&str] = &[{}];\n\n",
            keys.join(", ")
        ));
        for (definition, shared) in structs {
            if let Some((shape, arguments)) = shared
                && let Some(index) = shared_shapes.get(&shape)
            {
                let name = &definition.name;
                // Keep equal shapes from different operations nominally distinct.
                let mut parameters = operation.to_string();
                for argument in arguments {
                    parameters.push_str(&format!(", {argument}"));
                }
                out.push_str(&format!(
                    "    #[cfg(all(debug_assertions, not(doc)))]\n    pub type {name} = super::{SHARED_SHAPES_MODULE}::shape_{index}::{name}<{parameters}>;\n"
                ));
                out.push_str("    #[cfg(any(not(debug_assertions), doc))]\n");
            }
            out.push_str(&definition.render("    ", ""));
            out.push('\n');
        }
        out.push_str("}\n");
    }

    let mut debug_shapes = super::header("shared debug MEX shapes", &ir.wa_version)
        .trim_end_matches("//!\n")
        .replacen("//!", "//", 1);
    for (shape, index) in &shared_shapes {
        let mut parameters = String::from("const __MEX_OPERATION: usize");
        for parameter in 0..shape.parameter_count() {
            parameters.push_str(&format!(", {SHARED_FIELD_PREFIX}{parameter}"));
        }
        debug_shapes.push_str(&format!(
            "\npub mod shape_{index} {{\n    use super::super::{{Deserialize, Serialize}};\n\n"
        ));
        debug_shapes.push_str(&shape.render("    ", &format!("<{parameters}>")));
        debug_shapes.push_str("}\n");
    }
    (out, debug_shapes)
}

/// A generated struct: name plus ordered `(rust_field, json_key, type)`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct StructDef {
    name: String,
    fields: Vec<(String, String, FieldType)>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum FieldType {
    Scalar(&'static str),
    Sequence(Box<Self>),
    Local(String),
    Parameter(usize),
}

impl FieldType {
    fn render(&self) -> String {
        match self {
            Self::Scalar(name) => (*name).into(),
            Self::Sequence(item) => format!("Vec<{}>", item.render()),
            Self::Local(name) => name.clone(),
            Self::Parameter(index) => format!("{SHARED_FIELD_PREFIX}{index}"),
        }
    }

    fn shared(&self, arguments: &mut Vec<String>) -> Self {
        match self {
            Self::Local(name) => {
                let index = arguments
                    .iter()
                    .position(|argument| argument == name)
                    .unwrap_or_else(|| {
                        arguments.push(name.clone());
                        arguments.len() - 1
                    });
                Self::Parameter(index)
            }
            Self::Sequence(item) => Self::Sequence(Box::new(item.shared(arguments))),
            _ => self.clone(),
        }
    }

    fn parameter_end(&self) -> usize {
        match self {
            Self::Parameter(index) => index + 1,
            Self::Sequence(item) => item.parameter_end(),
            _ => 0,
        }
    }
}

impl StructDef {
    /// Shape signature used to merge identical structs. The JSON key is part of
    /// it: two structs with the same Rust fields but different `serde(rename)`
    /// keys are different types on the wire.
    fn signature(&self) -> String {
        self.fields
            .iter()
            .map(|(r, json, ty)| format!("{json}={r}:Option<{}>", ty.render()))
            .collect::<Vec<_>>()
            .join(",")
    }

    fn shared_shape(&self) -> (Self, Vec<String>) {
        let mut arguments = Vec::new();
        let fields = self
            .fields
            .iter()
            .map(|(name, key, ty)| (name.clone(), key.clone(), ty.shared(&mut arguments)))
            .collect();
        (
            Self {
                name: self.name.clone(),
                fields,
            },
            arguments,
        )
    }

    fn parameter_count(&self) -> usize {
        self.fields
            .iter()
            .map(|(_, _, ty)| ty.parameter_end())
            .max()
            .unwrap_or(0)
    }

    fn render(&self, indent: &str, parameters: &str) -> String {
        let mut s = String::new();
        s.push_str(&format!(
            "{indent}#[derive(Debug, Clone, Default, Serialize, Deserialize)]\n"
        ));
        s.push_str(&format!("{indent}#[non_exhaustive]\n"));
        s.push_str(&format!(
            "{indent}pub struct {}{parameters} {{\n",
            self.name
        ));
        for (rust_field, json_key, ty) in &self.fields {
            if rust_field.trim_start_matches("r#") != json_key {
                s.push_str(&format!(
                    "{indent}    #[serde(rename = {})]\n",
                    rust_lit(json_key)
                ));
            }
            s.push_str(&format!(
                "{indent}    #[serde(default, skip_serializing_if = \"Option::is_none\")]\n"
            ));
            s.push_str(&format!(
                "{indent}    pub {rust_field}: Option<{}>,\n",
                ty.render()
            ));
        }
        s.push_str(&format!("{indent}}}\n"));
        s
    }
}

#[derive(Default)]
struct Builder {
    structs: Vec<StructDef>,
    /// Struct name to its signature, to merge identical shapes and disambiguate
    /// distinct shapes that want the same name.
    by_name: BTreeMap<String, String>,
    /// Names the operation module has to expose verbatim.
    reserved: HashSet<String>,
}

impl Builder {
    /// Claim a name for a top-level struct before any nested object can take it.
    ///
    /// Children are interned before their parent, so without this a response
    /// field literally named `response` renames the operation's own `Response`
    /// to `Response2` — a generated-API break that depends on field naming luck.
    fn reserve(&mut self, name: &str) {
        self.reserved.insert(name.to_string());
    }

    fn register(&mut self, name: &str, fields: &BTreeMap<String, TypeNode>) -> String {
        let def = self.struct_def(name, fields);
        self.intern(def, true)
    }

    /// Build one struct, interning any object-typed field as its own struct.
    fn struct_def(&mut self, name: &str, fields: &BTreeMap<String, TypeNode>) -> StructDef {
        let mut def = StructDef {
            name: name.to_string(),
            fields: Vec::new(),
        };
        // `rust_ident` is not injective: `fooBar` and `foo_bar` are one Rust
        // field. Two of them in the same object would emit the field twice.
        let mut used_fields = HashSet::new();
        for (key, node) in fields {
            let ty = self.field_type(node, &pascal_case(key));
            let field = unique_ident(&rust_ident(key), &mut used_fields, "f");
            def.fields.push((field, key.clone(), ty));
        }
        def
    }

    fn field_type(&mut self, node: &TypeNode, name_hint: &str) -> FieldType {
        match node {
            TypeNode::Leaf(tag) => FieldType::Scalar(scalar_rust(tag)),
            TypeNode::Array(items) => {
                // The IR carries a single element shape; an empty array would
                // still have to name a type.
                let inner = items
                    .first()
                    .map(|n| self.field_type(n, name_hint))
                    .unwrap_or(FieldType::Scalar("String"));
                FieldType::Sequence(Box::new(inner))
            }
            TypeNode::Object(map) => {
                let def = self.struct_def(name_hint, map);
                FieldType::Local(self.intern(def, false))
            }
        }
    }

    fn intern(&mut self, mut def: StructDef, top_level: bool) -> String {
        if def.name.is_empty() {
            def.name = "Item".to_string();
        }
        let sig = def.signature();
        let base = def.name.clone();
        let mut name = base.clone();
        let mut n = 2;
        loop {
            if !top_level && self.reserved.contains(&name) {
                name = format!("{base}{n}");
                n += 1;
                continue;
            }
            match self.by_name.get(&name) {
                Some(existing) if *existing == sig => return name,
                Some(_) => {
                    name = format!("{base}{n}");
                    n += 1;
                }
                None => break,
            }
        }
        def.name = name.clone();
        self.by_name.insert(name.clone(), sig);
        self.structs.push(def);
        name
    }
}

/// The IR's scalar tags. Anything else, including `enum:A|B` and `unknown`,
/// deserializes as a string: the extractor cannot prove a closed variant set,
/// and a wrong enum would fail the whole response.
fn scalar_rust(tag: &str) -> &'static str {
    match tag {
        "number" => "i64",
        "boolean" => "bool",
        _ => "String",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generate(ir: &MexIr) -> String {
        super::generate(ir).0
    }

    #[test]
    fn historical_operation_reappearance_requires_reconciliation() {
        let mut ir = ir("CreateLabyrinthBackup", op(&[], &[]));
        assert!(
            preserve_compatibility(&mut ir)
                .unwrap_err()
                .to_string()
                .contains("reconcile")
        );
    }

    #[test]
    fn retained_fields_are_idempotent_and_reject_new_document_or_shape() {
        let mut operation = op(&[("request", obj(&[("order", obj(&[]))]))], &[]);
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../fixtures/mex-retained-shapes.json")).unwrap();
        operation.doc_id = fixture["fields"][0]["docId"].as_str().unwrap().into();
        let mut value = ir("BizQueryOrder", operation);
        retain_historical_fields(&mut value).unwrap();
        retain_historical_fields(&mut value).unwrap();
        value.operations.get_mut("BizQueryOrder").unwrap().doc_id = "changed".into();
        assert!(retain_historical_fields(&mut value).is_err());
        value.operations.get_mut("BizQueryOrder").unwrap().doc_id =
            fixture["fields"][0]["docId"].as_str().unwrap().into();
        value
            .operations
            .get_mut("BizQueryOrder")
            .unwrap()
            .variables_shape
            .insert("request".into(), leaf("string"));
        assert!(retain_historical_fields(&mut value).is_err());
    }

    #[test]
    fn candidate_array_override_is_bound_to_the_reviewed_document() {
        let mut operation = op(
            &[
                ("input", obj(&[("candidate_lids", leaf("string"))])),
                ("includeCustomFields", leaf("string")),
            ],
            &[(
                "xfb_wa_customer_profiles",
                obj(&[("profiles", TypeNode::Array(vec![obj(&[])]))]),
            )],
        );
        operation.doc_id = "29693690733569730".into();
        let mut ir = ir("ContactManagerCustomerProfiles", operation);
        preserve_compatibility(&mut ir).unwrap();
        assert!(generate(&ir).contains("pub candidate_lids: Option<Vec<String>>"));
        assert!(generate(&ir).contains("pub include_custom_fields: Option<bool>"));
        preserve_compatibility(&mut ir).unwrap();
        ir.operations
            .get_mut("ContactManagerCustomerProfiles")
            .unwrap()
            .doc_id = "new".into();
        assert!(preserve_compatibility(&mut ir).is_err());
    }
    use crate::ir::{MexOperation, MexOperationKind};

    fn leaf(t: &str) -> TypeNode {
        TypeNode::Leaf(t.to_string())
    }

    fn obj(fields: &[(&str, TypeNode)]) -> TypeNode {
        TypeNode::Object(
            fields
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
        )
    }

    fn ir(key: &str, op: MexOperation) -> MexIr {
        MexIr {
            wa_version: "2.3000.1".into(),
            operations: BTreeMap::from([(key.to_string(), op)]),
        }
    }

    fn op(variables: &[(&str, TypeNode)], response: &[(&str, TypeNode)]) -> MexOperation {
        MexOperation {
            original_name: "WAWebFetchThingQuery".into(),
            doc_id: "123".into(),
            operation_kind: MexOperationKind::Query,
            variables_shape: variables
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            response: response
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
        }
    }

    #[test]
    fn emits_a_module_with_the_persisted_ids_and_typed_shapes() {
        let code = generate(&ir(
            "FetchThing",
            op(
                &[("thing_id", leaf("string"))],
                &[(
                    "xwa2_thing",
                    obj(&[("count", leaf("number")), ("ok", leaf("boolean"))]),
                )],
            ),
        ));
        assert!(code.contains("pub mod fetch_thing {"));
        assert!(code.contains("pub const NAME: &str = \"WAWebFetchThingQuery\";"));
        assert!(code.contains("pub const DOC_ID: &str = \"123\";"));
        assert!(code.contains("pub const OPERATION_KIND: &str = \"query\";"));
        assert!(code.contains("pub const VARIABLE_KEYS: &[&str] = &[\"thing_id\"];"));
        assert!(code.contains("pub thing_id: Option<String>,"));
        assert!(code.contains("pub count: Option<i64>,"));
        assert!(code.contains("pub ok: Option<bool>,"));
        assert!(code.contains("pub struct Xwa2Thing {"));
        assert!(code.contains("pub xwa2_thing: Option<Xwa2Thing>,"));
        // Nested structs are declared before the struct that names them.
        let nested = code.find("pub struct Xwa2Thing").expect("nested struct");
        let response = code.find("pub struct Response").expect("response struct");
        assert!(nested < response);
    }

    #[test]
    fn shared_debug_shapes_keep_each_operation_distinct() {
        let mut catalog = ir(
            "First",
            op(&[("input", obj(&[("id", leaf("string"))]))], &[]),
        );
        catalog.operations.insert(
            "Second".into(),
            op(&[("input", obj(&[("count", leaf("number"))]))], &[]),
        );
        let (operations, debug_shapes) = super::generate(&catalog);
        let aliases = operations
            .lines()
            .filter_map(|line| line.strip_prefix("    pub type Variables = "))
            .filter_map(|line| line.split_once('<'))
            .collect::<Vec<_>>();

        assert_eq!(aliases.len(), 2);
        assert_eq!(aliases[0].0, aliases[1].0);
        assert_eq!(aliases[0].1, "0, Input>;");
        assert_eq!(aliases[1].1, "1, Input>;");
        assert_eq!(
            operations
                .matches("#[cfg(any(not(debug_assertions), doc))]\n    #[derive(Debug, Clone, Default, Serialize, Deserialize)]\n    #[non_exhaustive]\n    pub struct Variables")
                .count(),
            2
        );
        assert!(
            debug_shapes
                .contains("pub struct Variables<const __MEX_OPERATION: usize, __MexField0>")
        );
        assert!(debug_shapes.contains("pub input: Option<__MexField0>"));
    }

    #[test]
    fn shared_shape_module_does_not_rename_an_operation() {
        let code = generate(&ir("SharedShapes", op(&[], &[])));
        assert!(code.contains("pub mod shared_shapes {"), "{code}");
    }

    #[test]
    fn shared_shapes_with_colliding_names_compile() {
        use std::{fs, path::Path, process::Command};

        let response = || [("id", leaf("string"))];
        let shape = || {
            op(
                &[
                    ("field0", obj(&[("child", obj(&[]))])),
                    ("OPERATION", obj(&[("enabled", leaf("boolean"))])),
                ],
                &response(),
            )
        };
        let mut catalog = ir("SharedShapes", shape());
        catalog.operations.insert("Other".into(), shape());
        catalog.operations.insert(
            "LocalString".into(),
            op(&[("string", obj(&[]))], &response()),
        );
        let (operations, debug_shapes) = super::generate(&catalog);
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let fixture = root
            .join("target/whatspec-codegen")
            .join(format!("mex-collisions-{}", std::process::id()));
        let source = fixture.join("src");
        fs::create_dir_all(&source).unwrap();
        fs::write(
            fixture.join("Cargo.toml"),
            r#"
[package]
name = "mex-collision-probe"
version = "0.0.0"
edition = "2024"
publish = false

[workspace]

[dependencies]
serde = { version = "1", features = ["derive"] }
"#,
        )
        .unwrap();
        fs::copy(root.join("Cargo.lock"), fixture.join("Cargo.lock")).unwrap();
        fs::copy(
            root.join("wacore/src/iq/mex_operations_unlisted.rs"),
            source.join("mex_operations_unlisted.rs"),
        )
        .unwrap();
        fs::write(source.join("mex_operations.rs"), operations).unwrap();
        fs::write(source.join("mex_debug_shapes.rs"), debug_shapes).unwrap();
        fs::write(
            source.join("lib.rs"),
            r#"
mod mex_operations_unlisted;
pub mod mex_operations;

#[cfg(not(debug_assertions))]
compile_error!("this fixture must compile the shared debug definitions");

pub fn child(value: mex_operations::shared_shapes::Field0)
    -> Option<mex_operations::shared_shapes::Child>
{
    value.child
}

pub fn local_id(value: mex_operations::local_string::Response)
    -> Option<mex_operations::local_string::String>
{
    value.id
}

pub fn plain_id(value: mex_operations::shared_shapes::Response) -> Option<String> {
    value.id
}
"#,
        )
        .unwrap();
        let check = Command::new("cargo")
            .current_dir(&fixture)
            .args(["check", "--offline"])
            .env("CARGO_PROFILE_DEV_DEBUG_ASSERTIONS", "true")
            .output();
        fs::remove_dir_all(&fixture).unwrap();
        let check = check.unwrap();
        assert!(
            check.status.success(),
            "{}",
            String::from_utf8_lossy(&check.stderr)
        );
    }

    #[test]
    fn all_shapes_are_non_exhaustive_and_default_constructible() {
        let code = generate(&ir(
            "FetchThing",
            op(
                &[("a", leaf("boolean")), ("b", leaf("boolean"))],
                &[("node", obj(&[("id", leaf("string"))]))],
            ),
        ));
        assert!(
            code.contains(
                "#[derive(Debug, Clone, Default, Serialize, Deserialize)]\n    #[non_exhaustive]\n    pub struct Variables {"
            ),
            "{code}"
        );
        assert!(
            code.contains(
                "#[derive(Debug, Clone, Default, Serialize, Deserialize)]\n    #[non_exhaustive]\n    pub struct Node {"
            ),
            "{code}"
        );
        assert!(
            code.contains("pub const VARIABLE_KEYS: &[&str] = &[\"a\", \"b\"];"),
            "{code}"
        );
    }

    /// An operation with no variables still gets the pair, so a caller and a
    /// test can name them without knowing which kind of operation it is.
    #[test]
    fn an_operation_without_variables_still_declares_an_empty_key_list() {
        let code = generate(&ir("FetchThing", op(&[], &[("ok", leaf("boolean"))])));
        assert!(
            code.contains("pub const VARIABLE_KEYS: &[&str] = &[];"),
            "{code}"
        );
        assert!(
            code.contains(
                "#[derive(Debug, Clone, Default, Serialize, Deserialize)]\n    #[non_exhaustive]\n    pub struct Variables {"
            ),
            "{code}"
        );
    }

    #[test]
    fn nested_shapes_share_the_evolution_policy() {
        let code = generate(&ir(
            "FetchThing",
            op(
                &[("a", leaf("boolean"))],
                &[("variables", obj(&[("b", leaf("string"))]))],
            ),
        ));
        assert!(
            code.contains(
                "#[derive(Debug, Clone, Default, Serialize, Deserialize)]\n    #[non_exhaustive]\n    pub struct Variables2 {"
            ),
            "{code}"
        );
    }

    #[test]
    fn added_fields_preserve_default_construction_and_existing_wire_types() {
        let mut input = ir("FetchThing", op(&[("id", leaf("string"))], &[]));
        let before = generate(&input);
        input
            .operations
            .get_mut("FetchThing")
            .unwrap()
            .variables_shape
            .insert("future_option".into(), leaf("boolean"));
        let after = generate(&input);
        for code in [&before, &after] {
            assert!(code.contains("#[derive(Debug, Clone, Default, Serialize, Deserialize)]\n    #[non_exhaustive]\n    pub struct Variables"));
            assert!(code.contains("pub id: Option<String>"));
            assert_eq!(
                code.matches("pub struct ").count(),
                code.matches("#[non_exhaustive]").count()
            );
        }
        assert!(after.contains("pub future_option: Option<bool>"));
    }

    #[test]
    fn a_plural_field_becomes_a_vec_of_its_element_struct() {
        let code = generate(&ir(
            "FetchThing",
            op(
                &[],
                &[(
                    "items",
                    TypeNode::Array(vec![obj(&[("id", leaf("string"))])]),
                )],
            ),
        ));
        assert!(code.contains("pub struct Items {"));
        assert!(code.contains("pub items: Option<Vec<Items>>,"));
    }

    #[test]
    fn json_keys_that_are_not_rust_idents_get_a_rename() {
        let code = generate(&ir(
            "FetchThing",
            op(
                &[],
                &[("__typename", leaf("string")), ("type", leaf("string"))],
            ),
        ));
        assert!(code.contains("#[serde(rename = \"__typename\")]"));
        assert!(code.contains("pub typename: Option<String>,"));
        // A raw identifier already spells its JSON key, so it needs no rename.
        assert!(code.contains("pub r#type: Option<String>,"));
        assert!(!code.contains("#[serde(rename = \"type\")]"));
    }

    #[test]
    fn same_named_structs_with_different_shapes_are_kept_apart() {
        let code = generate(&ir(
            "FetchThing",
            op(
                &[("node", obj(&[("a", leaf("string"))]))],
                &[("node", obj(&[("b", leaf("number"))]))],
            ),
        ));
        assert!(code.contains("pub struct Node {"));
        assert!(code.contains("pub struct Node2 {"));
    }

    #[test]
    fn an_identical_shape_reused_under_the_same_name_is_emitted_once() {
        let code = generate(&ir(
            "FetchThing",
            op(
                &[("node", obj(&[("a", leaf("string"))]))],
                &[("node", obj(&[("a", leaf("string"))]))],
            ),
        ));
        assert_eq!(code.matches("pub struct Node {").count(), 1);
        assert!(!code.contains("pub struct Node2"));
    }

    #[test]
    fn a_nested_object_cannot_take_the_top_level_struct_names() {
        // `op::Variables` and `op::Response` are the generated API. A field
        // named after either one must not push the real struct to `Response2`.
        let code = generate(&ir(
            "FetchThing",
            op(
                &[("response", obj(&[("a", leaf("string"))]))],
                &[("variables", obj(&[("b", leaf("string"))]))],
            ),
        ));
        assert!(code.contains("pub struct Variables {"), "{code}");
        assert!(code.contains("pub struct Response {"), "{code}");
        assert!(code.contains("pub struct Response2 {"), "{code}");
        assert!(code.contains("pub struct Variables2 {"), "{code}");
    }

    #[test]
    fn two_keys_that_snake_case_alike_stay_two_fields() {
        // `rust_ident` is not injective, and a struct cannot declare the same
        // field twice.
        let code = generate(&ir(
            "FetchThing",
            op(
                &[],
                &[("fooBar", leaf("string")), ("foo_bar", leaf("string"))],
            ),
        ));
        assert_eq!(code.matches("pub foo_bar:").count(), 1, "{code}");
        assert_eq!(code.matches("pub foo_bar_2:").count(), 1, "{code}");
        // Both keys still deserialize from their own wire name.
        assert!(code.contains("#[serde(rename = \"fooBar\")]"), "{code}");
        assert!(code.contains("#[serde(rename = \"foo_bar\")]"), "{code}");
    }

    #[test]
    fn an_unmodelled_leaf_tag_falls_back_to_string() {
        let code = generate(&ir(
            "FetchThing",
            op(
                &[],
                &[("state", leaf("enum:ON|OFF")), ("x", leaf("unknown"))],
            ),
        ));
        assert!(code.contains("pub state: Option<String>,"));
        assert!(code.contains("pub x: Option<String>,"));
    }
}
