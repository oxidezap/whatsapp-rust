//! Sealed parcel contracts: a parcel is a named slice of the tree whose
//! inventory, oracle fixtures, test floor and ignored-test budget are pinned
//! in `tools/xtask/contracts.json`. Refactoring inside a parcel stays free;
//! moving the goalposts (deleting tests, editing a fixture, skipping a test,
//! adding an unclassified file) fails verification until the contract is
//! resealed in the same diff, where a reviewer can see it.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

const CONTRACT_PATH: &str = "tools/xtask/contracts.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Contracts {
    parcels: Vec<Parcel>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Parcel {
    name: String,
    roots: Vec<String>,
    /// Ratchet floor for `#[test]`/`#[tokio::test]` attributes in the parcel.
    /// Macro-generated tests are not counted; the floor only has to catch a
    /// test silently disappearing, not enumerate the suite.
    min_tests: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    allowed_ignores: Vec<AllowedIgnore>,
    files: Vec<ContractFile>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AllowedIgnore {
    path: String,
    /// The exact attribute, whitespace-insensitive: broadening
    /// `#[cfg_attr(miri, ignore)]` to `#[ignore]` must not reuse the
    /// allowance, because the test would stop running natively.
    attribute: String,
    /// The one test the allowance belongs to, module-qualified
    /// (`tests::name`); moving the ignore to a different test is a
    /// new allowance, not the same one.
    test: String,
    reason: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContractFile {
    path: String,
    class: Class,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
}

/// Why a file is in the parcel. `core` is pure logic, `shell` touches the
/// live world (sockets, clock, randomness, storage); the split is the
/// inventory a pure-core refactor works from.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Class {
    Core,
    Shell,
    Test,
    Fixture,
    Bench,
    Meta,
    /// Written by `--seal` for a new file; verification rejects it until a
    /// human classifies the file.
    Unclassified,
}

/// Verification failures, typed by whether a reseal may persist past
/// them: only files awaiting classification may, so the distinction
/// cannot rest on message text a path could spoof.
#[derive(Default)]
struct Violations(Vec<Violation>);

enum Violation {
    Classification(String),
    Other(String),
}

impl Violations {
    fn error(&mut self, message: String) {
        self.0.push(Violation::Other(message));
    }

    fn classification(&mut self, message: String) {
        self.0.push(Violation::Classification(message));
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    fn only_classification(&self) -> bool {
        !self.0.is_empty()
            && self
                .0
                .iter()
                .all(|v| matches!(v, Violation::Classification(_)))
    }

    fn messages(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|v| match v {
            Violation::Classification(message) | Violation::Other(message) => message.as_str(),
        })
    }
}

pub fn run(root: &Path, seal: bool) -> Result<()> {
    let path = root.join(CONTRACT_PATH);
    let mut contracts: Contracts =
        serde_json::from_slice(&std::fs::read(&path).with_context(|| format!("read {path:?}"))?)
            .with_context(|| format!("parse {path:?}"))?;
    ensure!(!contracts.parcels.is_empty(), "no parcels sealed");
    if seal {
        for parcel in &mut contracts.parcels {
            reseal(root, parcel)?;
        }
    }
    let mut errors = Violations::default();
    let mut claimed = BTreeSet::new();
    let mut names = BTreeSet::new();
    for parcel in &contracts.parcels {
        if !names.insert(parcel.name.as_str()) {
            errors.error(format!("duplicate parcel name {:?}", parcel.name));
        }
        verify(root, parcel, &mut claimed, &mut errors);
    }
    // A reseal is written only when it verifies, or when the sole
    // violations are files awaiting classification; a failed seal must
    // not persist a raised floor for a tree that does not pass.
    let pending_classification = errors.only_classification();
    if seal && (errors.is_empty() || pending_classification) {
        let mut text = serde_json::to_string_pretty(&contracts)?;
        text.push('\n');
        xtask_support::write(&path, text.as_bytes())?;
        println!("Resealed {CONTRACT_PATH}; review the diff before committing.");
    }
    if errors.is_empty() {
        for parcel in &contracts.parcels {
            println!(
                "sealed parcel {:?}: {} files, test floor {}, {} allowed ignores",
                parcel.name,
                parcel.files.len(),
                parcel.min_tests,
                parcel.allowed_ignores.len()
            );
        }
        Ok(())
    } else {
        for error in errors.messages() {
            eprintln!("sealed-contract: {error}");
        }
        bail!(
            "{} sealed-contract violation(s); fix the tree or reseal with \
             `cargo xt ci sealed-contracts --seal` and review the contract diff",
            errors.len()
        )
    }
}

/// Mechanical reseal only: inventory, fixture hashes and a raised test floor.
/// Lowering the floor, changing the ignore budget and classifying new files
/// stay manual edits, so `--seal` cannot rubber-stamp a regression.
fn reseal(root: &Path, parcel: &mut Parcel) -> Result<()> {
    let on_disk = walk(root, parcel)?;
    let previous: BTreeMap<&str, &ContractFile> =
        parcel.files.iter().map(|f| (f.path.as_str(), f)).collect();
    let mut files = Vec::new();
    for path in &on_disk {
        let class = previous
            .get(path.as_str())
            .map_or(Class::Unclassified, |f| f.class);
        let sha256 = (class == Class::Fixture)
            .then(|| {
                Ok::<_, anyhow::Error>(xtask_support::sha256(&std::fs::read(root.join(path))?))
            })
            .transpose()?;
        files.push(ContractFile {
            path: path.clone(),
            class,
            sha256,
        });
    }
    parcel.files = files;
    parcel.min_tests = parcel.min_tests.max(count_tests(root, parcel)?);
    Ok(())
}

fn verify(root: &Path, parcel: &Parcel, claimed: &mut BTreeSet<String>, errors: &mut Violations) {
    let name = &parcel.name;
    if parcel.min_tests == 0 {
        errors.error(format!("{name}: min_tests must be positive"));
    }
    let on_disk = match walk(root, parcel) {
        Ok(files) => files,
        Err(error) => {
            errors.error(format!("{name}: {error:#}"));
            return;
        }
    };
    let listed: BTreeMap<&str, &ContractFile> =
        parcel.files.iter().map(|f| (f.path.as_str(), f)).collect();
    if listed.len() != parcel.files.len() {
        errors.error(format!("{name}: duplicate file entries"));
    }
    for path in &on_disk {
        if !claimed.insert(path.clone()) {
            errors.error(format!("{name}: {path} is claimed by another parcel"));
        }
        match listed.get(path.as_str()) {
            None => errors.error(format!("{name}: {path} is not in the contract inventory")),
            Some(file) => verify_file(root, name, file, errors),
        }
    }
    for file in &parcel.files {
        if !on_disk.contains(&file.path) {
            errors.error(format!(
                "{name}: {} is listed but missing on disk",
                file.path
            ));
        }
    }
    match count_tests(root, parcel) {
        Ok(tests) if tests < parcel.min_tests => errors.error(format!(
            "{name}: {tests} tests below the sealed floor of {}; \
             restore the tests or lower the floor in a reviewed contract edit",
            parcel.min_tests
        )),
        Ok(_) => {}
        Err(error) => errors.error(format!("{name}: {error:#}")),
    }
    verify_ignores(root, parcel, errors);
}

fn verify_file(root: &Path, parcel: &str, file: &ContractFile, errors: &mut Violations) {
    if file.class == Class::Unclassified {
        errors.classification(format!(
            "{parcel}: {} is unclassified; set its class in {CONTRACT_PATH}",
            file.path
        ));
    }
    match (file.class, &file.sha256) {
        (Class::Fixture, Some(expected)) => match std::fs::read(root.join(&file.path)) {
            Ok(bytes) if &xtask_support::sha256(&bytes) == expected => {}
            Ok(_) => errors.error(format!(
                "{parcel}: fixture {} changed without a reseal; \
                 expected behavior must not move silently with the code",
                file.path
            )),
            Err(error) => errors.error(format!("{parcel}: read {}: {error}", file.path)),
        },
        (Class::Fixture, None) => {
            errors.error(format!("{parcel}: fixture {} has no sha256", file.path))
        }
        (_, Some(_)) => errors.error(format!(
            "{parcel}: {} is not a fixture but carries a sha256",
            file.path
        )),
        (_, None) => {}
    }
}

/// PASS without skip: every ignore attribute in the parcel must be
/// declared for that exact test, with its exact condition and a reason.
fn verify_ignores(root: &Path, parcel: &Parcel, errors: &mut Violations) {
    let mut actual: BTreeSet<(String, String, String)> = BTreeSet::new();
    for file in parcel.files.iter().filter(|f| f.path.ends_with(".rs")) {
        match std::fs::read_to_string(root.join(&file.path)) {
            Ok(text) => {
                for attribute in attributes(&text).into_iter().filter(|a| is_ignore(&a.code)) {
                    let key = (
                        file.path.clone(),
                        attribute.key,
                        attribute.test.unwrap_or_default(),
                    );
                    if !actual.insert(key.clone()) {
                        errors.error(format!(
                            "{}: {} has duplicate {} on {:?}",
                            parcel.name, key.0, key.1, key.2
                        ));
                    }
                }
            }
            Err(error) => errors.error(format!("{}: read {}: {error}", parcel.name, file.path)),
        }
    }
    let mut declared: BTreeSet<(String, String, String)> = BTreeSet::new();
    for allowed in &parcel.allowed_ignores {
        if allowed.reason.trim().is_empty() || allowed.test.trim().is_empty() {
            errors.error(format!(
                "{}: allowed ignore for {} needs a test name and a reason",
                parcel.name, allowed.path
            ));
        }
        let key = (
            allowed.path.clone(),
            normalize_key(&allowed.attribute),
            allowed.test.clone(),
        );
        if !declared.insert(key) {
            errors.error(format!(
                "{}: duplicate allowed ignore for {} {} on {:?}",
                parcel.name, allowed.path, allowed.attribute, allowed.test
            ));
        }
    }
    for (path, attribute, test) in actual.difference(&declared) {
        errors.error(format!(
            "{}: {path} has undeclared {attribute} on {test:?}; \
             declare it with a reason or remove the ignore",
            parcel.name
        ));
    }
    for (path, attribute, test) in declared.difference(&actual) {
        errors.error(format!(
            "{}: allowed ignore {attribute} on {test:?} in {path} matches nothing; \
             remove the stale allowance",
            parcel.name
        ));
    }
}

fn is_ignore(attribute: &str) -> bool {
    // Outer `#[ignore]` and inner `#![ignore]` both skip the test.
    let body = attribute
        .strip_prefix("#![")
        .or_else(|| attribute.strip_prefix("#["))
        .unwrap_or(attribute);
    if body.starts_with("ignore]") || body.starts_with("ignore=") {
        return true;
    }
    // `cfg_attr(predicate, attr)`: only the applied attribute counts,
    // never a cfg flag that happens to be named `ignore`.
    let Some(inner) = body
        .strip_prefix("cfg_attr(")
        .and_then(|rest| rest.strip_suffix(")]"))
    else {
        return false;
    };
    // Every top-level argument after the predicate is an applied
    // attribute; any of them can be the ignore.
    let mut depth = 0usize;
    let mut start = None;
    let mut applied = Vec::new();
    for (index, byte) in inner.bytes().enumerate() {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                if let Some(from) = start {
                    applied.push(&inner[from..index]);
                }
                start = Some(index + 1);
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        applied.push(&inner[from..]);
    }
    applied.iter().any(|attr| {
        *attr == "ignore"
            || attr.starts_with("ignore=")
            || attr.starts_with("ignore(")
            // cfg_attr can apply another cfg_attr.
            || (attr.starts_with("cfg_attr(") && is_ignore(&format!("#[{attr}]")))
    })
}

fn count_tests(root: &Path, parcel: &Parcel) -> Result<usize> {
    let mut tests = 0;
    for file in parcel.files.iter().filter(|f| f.path.ends_with(".rs")) {
        let text = std::fs::read_to_string(root.join(&file.path))
            .with_context(|| format!("read {}", file.path))?;
        tests += attributes(&text)
            .iter()
            .filter(|a| a.code == "#[test]" || a.code.starts_with("#[tokio::test"))
            .count();
    }
    Ok(tests)
}

fn normalize_code(attribute: &str) -> String {
    normalize(&blank_non_code(attribute)).replace("r#", "")
}

fn normalize(attribute: &str) -> String {
    attribute.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Allowance key: literal values are part of the condition
/// (`target_os = "windows"` is not `"linux"`), so literals stay
/// verbatim while whitespace, comments and raw-identifier prefixes
/// outside them normalize away.
fn normalize_key(attribute: &str) -> String {
    let bytes = attribute.as_bytes();
    let mut key = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let rest = &bytes[i..];
        if rest.starts_with(b"//") {
            i += rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
        } else if rest.starts_with(b"/*") {
            i = block_comment_end(bytes, i);
        } else if let Some(end) = literal_end(bytes, i) {
            key.extend_from_slice(&bytes[i..end]);
            i = end;
        } else if rest.starts_with(b"r#")
            && rest
                .get(2)
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_' || *b > 0x7F)
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            i += 2;
        } else {
            // Unicode whitespace outside literals normalizes away too.
            let c = attribute[i..].chars().next().unwrap_or('\0');
            if !c.is_whitespace() {
                key.extend_from_slice(&bytes[i..i + c.len_utf8()]);
            }
            i += c.len_utf8();
        }
    }
    String::from_utf8(key).unwrap_or_else(|_| normalize(attribute))
}

/// Complete `#[...]` attributes in source order, whitespace removed.
/// Detection runs on source with comments and literals blanked, so a
/// commented-out or quoted `#[test]` is not counted, a rustfmt-wrapped
/// multi-line `cfg_attr` is still one attribute, and a doc literal
/// containing `,ignore)` is not an ignore.
struct Attribute {
    /// Literal-blanked, raw-identifier-normalized text: predicates use
    /// this, so a doc literal containing `,ignore)` is not an ignore
    /// and `r#ignore` is.
    code: String,
    /// Literal-preserving key: allowance matching uses this, so the
    /// condition values that decide where a test runs cannot drift.
    key: String,
    /// Name of the next `fn` after the attribute, when there is one.
    test: Option<String>,
}

/// Byte ranges inside macro invocation delimiters (`name!(...)`,
/// `name![...]`, `name!{...}`) in blanked code.
fn macro_ranges(code: &str) -> Vec<(usize, usize)> {
    let bytes = code.as_bytes();
    let mut ranges = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        // The macro name may sit across whitespace or a blanked
        // comment: `stringify /* gap */ ! (#[ignore])`.
        let named = bytes[i] == b'!' && {
            let mut p = i;
            while p > 0 {
                let prev = code[..p].chars().next_back().unwrap_or('\0');
                if !prev.is_whitespace() {
                    break;
                }
                p -= prev.len_utf8();
            }
            p > 0
                && bytes[p - 1] != b'#'
                && (bytes[p - 1].is_ascii_alphanumeric()
                    || bytes[p - 1] == b'_'
                    || bytes[p - 1] > 0x7F)
        };
        if named {
            let mut j = i + 1;
            while j < bytes.len() {
                let c = code[j..].chars().next().unwrap_or('\0');
                if !c.is_whitespace() {
                    break;
                }
                j += c.len_utf8();
            }
            // `macro_rules! name { ... }`: the body is token trees too.
            if code[..i].trim_end().ends_with("macro_rules") {
                // The definition name may be a raw identifier.
                while j < bytes.len()
                    && (bytes[j].is_ascii_alphanumeric()
                        || bytes[j] == b'_'
                        || bytes[j] > 0x7F
                        || (bytes[j] == b'#'
                            && bytes.get(j + 1).is_some_and(|b| {
                                b.is_ascii_alphabetic() || *b == b'_' || *b > 0x7F
                            })))
                {
                    j += 1;
                }
                while j < bytes.len() {
                    let c = code[j..].chars().next().unwrap_or('\0');
                    if !c.is_whitespace() {
                        break;
                    }
                    j += c.len_utf8();
                }
            }
            if j < bytes.len() && matches!(bytes[j], b'(' | b'[' | b'{') {
                let mut stack = vec![bytes[j]];
                let mut k = j + 1;
                while k < bytes.len() && !stack.is_empty() {
                    match bytes[k] {
                        b'(' | b'[' | b'{' => stack.push(bytes[k]),
                        b')' | b']' | b'}' => {
                            stack.pop();
                        }
                        _ => {}
                    }
                    k += 1;
                }
                ranges.push((j, k));
                i = k;
                continue;
            }
        }
        i += 1;
    }
    ranges
}

fn attributes(source: &str) -> Vec<Attribute> {
    let code_only = blank_non_code(source);
    let bytes = code_only.as_bytes();
    // Unexpanded macro tokens are not attributes on items:
    // `stringify!(#[ignore])` ignores nothing.
    let macro_tokens = macro_ranges(&code_only);
    let mut found = Vec::new();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if macro_tokens.iter().any(|&(from, to)| i >= from && i < to) {
            i += 1;
            continue;
        }
        // Rust accepts `# [ignore]` and inner `#![ignore]`; comments
        // are blanked to spaces.
        let bracket = (bytes[i] == b'#').then(|| {
            let mut k = i + 1;
            let skip_ws = |k: &mut usize| {
                while *k < bytes.len() {
                    let c = code_only[*k..].chars().next().unwrap_or('\0');
                    if !c.is_whitespace() {
                        break;
                    }
                    *k += c.len_utf8();
                }
            };
            skip_ws(&mut k);
            let inner = bytes.get(k) == Some(&b'!');
            if inner {
                k += 1;
                skip_ws(&mut k);
            }
            (k, inner)
        });
        if let Some((k, inner)) = bracket.filter(|&(k, _)| bytes.get(k) == Some(&b'[')) {
            let mut depth = 0usize;
            let mut j = k;
            while j < bytes.len() {
                match bytes[j] {
                    b'[' => depth += 1,
                    b']' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            if j < bytes.len() {
                // Module-qualified identity: `a::same` and `b::same`
                // are different tests and cannot share an allowance.
                let mut path = scope_path(&code_only[..i]);
                let test = if inner {
                    // An inner attribute belongs to the enclosing fn,
                    // already the last segment of the scope path.
                    (!path.is_empty()).then(|| path.join("::"))
                } else {
                    next_fn_name(&code_only[j + 1..]).map(|name| {
                        path.push(name);
                        path.join("::")
                    })
                };
                found.push(Attribute {
                    code: normalize_code(&code_only[i..=j]),
                    key: normalize_key(&source[i..=j]),
                    test,
                });
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    found
}

/// The attributed item's fn name, when the attribute belongs to a fn:
/// scanning stops at the item boundary, so an ignore on a struct
/// cannot borrow the next test's name and reuse its allowance.
fn next_fn_name(rest: &str) -> Option<String> {
    let mut chars = rest.char_indices().peekable();
    let mut depth = 0usize;
    while let Some((start, c)) = chars.next() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = depth.saturating_sub(1),
            ';' | '{' | '}' if depth == 0 => return None,
            _ if c.is_alphanumeric() || c == '_' => {
                let mut end = start + c.len_utf8();
                while let Some(&(idx, c)) = chars.peek() {
                    if c.is_alphanumeric() || c == '_' {
                        end = idx + c.len_utf8();
                        chars.next();
                    } else {
                        break;
                    }
                }
                if depth > 0 {
                    continue;
                }
                match &rest[start..end] {
                    "fn" => return ident_after(rest, end),
                    // Qualifiers that can precede `fn` on the same item.
                    "pub" | "async" | "unsafe" | "extern" | "const" | "default" => {}
                    _ => return None,
                }
            }
            _ => {}
        }
    }
    None
}

/// Module/fn scope path at the end of `before`: brace stack over
/// blanked code, so same-named tests in different modules (or nested
/// fns) keep distinct identities.
fn scope_path(before: &str) -> Vec<String> {
    let mut stack: Vec<Option<String>> = Vec::new();
    let mut pending: Option<String> = None;
    let mut chars = before.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        match c {
            '{' => stack.push(pending.take()),
            '}' => {
                stack.pop();
            }
            ';' => pending = None,
            _ if c.is_alphanumeric() || c == '_' => {
                let mut end = start + c.len_utf8();
                while let Some(&(idx, c)) = chars.peek() {
                    if c.is_alphanumeric() || c == '_' {
                        end = idx + c.len_utf8();
                        chars.next();
                    } else {
                        break;
                    }
                }
                if &before[start..end] == "r" && before[end..].starts_with('#') {
                    // A raw identifier is one token: `r#mod` and
                    // `r#fn` are names, never scope keywords.
                    let target = end
                        + 1
                        + before[end + 1..]
                            .chars()
                            .take_while(|c| c.is_alphanumeric() || *c == '_')
                            .map(char::len_utf8)
                            .sum::<usize>();
                    while chars.peek().is_some_and(|&(idx, _)| idx < target) {
                        chars.next();
                    }
                } else if matches!(&before[start..end], "mod" | "fn") {
                    pending = ident_after(before, end);
                }
            }
            _ => {}
        }
    }
    stack.into_iter().flatten().collect()
}

/// Identifier following position `end`, raw prefix stripped:
/// `fn r#b` is test `b`, the name the harness reports.
fn ident_after(source: &str, end: usize) -> Option<String> {
    let tail = source[end..].trim_start();
    let tail = tail.strip_prefix("r#").unwrap_or(tail);
    let name: String = tail
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    (!name.is_empty()).then_some(name)
}

/// Blank comments and string/char literals. Byte positions are preserved
/// and scanning is byte-based, so non-ASCII comments and identifiers
/// cannot split a UTF-8 boundary. Block comments nest in Rust; raw
/// strings carry their hash count.
fn blank_non_code(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut code_only = bytes.to_vec();
    fn blank(out: &mut [u8], from: usize, to: usize) {
        for byte in &mut out[from..to] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    }
    let mut i = 0;
    while i < bytes.len() {
        let rest = &bytes[i..];
        if rest.starts_with(b"//") {
            let end = rest
                .iter()
                .position(|b| *b == b'\n')
                .map_or(bytes.len(), |n| i + n);
            blank(&mut code_only, i, end);
            i = end;
        } else if rest.starts_with(b"/*") {
            let end = block_comment_end(bytes, i);
            blank(&mut code_only, i, end);
            i = end;
        } else if let Some(end) = literal_end(bytes, i) {
            blank(&mut code_only, i, end);
            i = end;
        } else {
            i += 1;
        }
    }
    String::from_utf8(code_only).unwrap_or_else(|_| source.to_owned())
}

/// End index (exclusive) of the block comment starting at `i`; block
/// comments nest in Rust.
fn block_comment_end(bytes: &[u8], i: usize) -> usize {
    let mut depth = 0usize;
    let mut j = i;
    while j + 1 < bytes.len() {
        if &bytes[j..j + 2] == b"/*" {
            depth += 1;
            j += 2;
        } else if &bytes[j..j + 2] == b"*/" {
            depth -= 1;
            j += 2;
            if depth == 0 {
                break;
            }
        } else {
            j += 1;
        }
    }
    j.min(bytes.len())
}

/// End index (exclusive) of the string, raw-string, byte-string or char
/// literal starting at `i`, if one starts there.
fn literal_end(bytes: &[u8], i: usize) -> Option<usize> {
    let rest = &bytes[i..];
    let boundary = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
    if boundary {
        let after_b = rest
            .strip_prefix(b"b")
            .or_else(|| rest.strip_prefix(b"c"))
            .unwrap_or(rest);
        if let Some(after_r) = after_b.strip_prefix(b"r") {
            let hashes = after_r.iter().take_while(|b| **b == b'#').count();
            if after_r.get(hashes) == Some(&b'"') {
                let opener = bytes.len() - after_r.len() + hashes + 1;
                let mut j = opener;
                while j < bytes.len() {
                    if bytes[j] == b'"'
                        && bytes[j + 1..].iter().take(hashes).all(|b| *b == b'#')
                        && j + 1 + hashes <= bytes.len()
                    {
                        return Some(j + 1 + hashes);
                    }
                    j += 1;
                }
                return Some(bytes.len());
            }
        }
        if after_b.starts_with(b"\"")
            && (rest.starts_with(b"b\"") || rest.starts_with(b"c\"") || rest.starts_with(b"\""))
        {
            let mut j = bytes.len() - after_b.len() + 1;
            while j < bytes.len() {
                match bytes[j] {
                    b'\\' => j += 2,
                    b'"' => return Some(j + 1),
                    _ => j += 1,
                }
            }
            return Some(bytes.len());
        }
    }
    if bytes[i] == b'\'' {
        // `'a'`, `'\\n'`, `'\\u{1}'` are literals; `'a` alone is a lifetime.
        let mut j = i + 1;
        if bytes.get(j) == Some(&b'\\') {
            // Skip the escaped char so `'\''` does not end at its
            // escaped quote; the closing quote follows the escape.
            j += 2;
            while j < bytes.len() && bytes[j] != b'\'' {
                j += 1;
            }
            return (j < bytes.len()).then_some(j + 1);
        }
        // One char (possibly multi-byte) then the closing quote.
        let width = utf8_width(bytes.get(j).copied()?);
        if bytes.get(j + width) == Some(&b'\'') {
            return Some(j + width + 1);
        }
    }
    None
}

fn utf8_width(first: u8) -> usize {
    match first {
        0..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        _ => 4,
    }
}

/// Every regular file under the parcel roots, as sorted repo-relative paths.
/// `target/` build output is not inventory; symlinks are rejected because a
/// link target can move without the contract changing.
fn walk(root: &Path, parcel: &Parcel) -> Result<BTreeSet<String>> {
    ensure!(
        !parcel.roots.is_empty(),
        "parcel {:?} has no roots",
        parcel.name
    );
    let mut files = BTreeSet::new();
    for declared in &parcel.roots {
        let relative = Path::new(declared);
        ensure!(
            !relative.is_absolute()
                && relative
                    .components()
                    .all(|c| matches!(c, Component::Normal(_))),
            "parcel {:?}: root {declared:?} must be a plain relative path",
            parcel.name
        );
        // read_dir follows a symlinked root, so reject links on the
        // declared path itself, not only on entries inside it.
        let mut current = root.to_path_buf();
        for component in relative.components() {
            current.push(component);
            let metadata =
                std::fs::symlink_metadata(&current).with_context(|| format!("stat {current:?}"))?;
            ensure!(
                !metadata.file_type().is_symlink(),
                "symlink in parcel root: {current:?}"
            );
        }
        let mut stack = vec![root.join(relative)];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).with_context(|| format!("read {dir:?}"))? {
                let entry = entry?;
                let kind = entry.file_type()?;
                ensure!(!kind.is_symlink(), "symlink in parcel: {:?}", entry.path());
                if kind.is_dir() {
                    if entry.file_name() != "target" {
                        stack.push(entry.path());
                    }
                } else if kind.is_file() {
                    let path = entry.path();
                    let relative = path
                        .strip_prefix(root)
                        .context("parcel path outside root")?;
                    files.insert(
                        relative
                            .components()
                            .map(|c| c.as_os_str().to_str().context("non-UTF-8 path"))
                            .collect::<Result<Vec<_>>>()?
                            .join("/"),
                    );
                }
            }
        }
    }
    ensure!(
        !files.is_empty(),
        "parcel {:?} roots contain no files",
        parcel.name
    );
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let parcel = dir.path().join("parcel");
        std::fs::create_dir_all(parcel.join("tests/fixtures")).unwrap();
        std::fs::write(
            parcel.join("lib.rs"),
            "#[test]\nfn a() {}\n#[test]\n#[cfg_attr(miri, ignore)]\nfn b() {}\n",
        )
        .unwrap();
        std::fs::write(parcel.join("tests/fixtures/oracle.bin"), [1, 2, 3]).unwrap();
        let contract = serde_json::json!({"parcels": [{
            "name": "pilot",
            "roots": ["parcel"],
            "min_tests": 2,
            "allowed_ignores": [{
                "path": "parcel/lib.rs", "attribute": "#[cfg_attr(miri, ignore)]",
                "test": "b", "reason": "miri is too slow"
            }],
            "files": [
                {"path": "parcel/lib.rs", "class": "core"},
                {"path": "parcel/tests/fixtures/oracle.bin", "class": "fixture",
                 "sha256": xtask_support::sha256(&[1, 2, 3])}
            ]
        }]});
        let contract_path = dir.path().join(CONTRACT_PATH);
        std::fs::create_dir_all(contract_path.parent().unwrap()).unwrap();
        std::fs::write(contract_path, contract.to_string()).unwrap();
        dir
    }

    #[test]
    fn sealed_parcel_passes() {
        let dir = fixture_tree();
        run(dir.path(), false).unwrap();
    }

    #[test]
    fn tampered_fixture_and_unlisted_file_fail() {
        let dir = fixture_tree();
        std::fs::write(dir.path().join("parcel/tests/fixtures/oracle.bin"), [9]).unwrap();
        assert!(run(dir.path(), false).is_err());
        let dir = fixture_tree();
        std::fs::write(dir.path().join("parcel/new.rs"), "").unwrap();
        assert!(run(dir.path(), false).is_err());
        // Reseal inventories the new file as unclassified, which still fails
        // until a human classifies it.
        assert!(run(dir.path(), true).is_err());
    }

    #[test]
    fn deleted_test_and_undeclared_ignore_fail() {
        // Delete the unignored test, keep the ignored one: only the
        // floor can catch this, and reseal must not lower it.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\n#[cfg_attr(miri, ignore)]\nfn b() {}\n",
        )
        .unwrap();
        assert!(run(dir.path(), false).is_err());
        assert!(run(dir.path(), true).is_err());
        let contract = std::fs::read_to_string(dir.path().join(CONTRACT_PATH)).unwrap();
        assert!(contract.contains("\"min_tests\":2"), "{contract}");
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\n#[test]\n#[ignore]\nfn b() {}\n#[test]\n#[ignore]\nfn c() {}\n",
        )
        .unwrap();
        assert!(run(dir.path(), false).is_err());
    }

    #[test]
    fn ignore_condition_and_commented_tests_are_sealed() {
        // Broadening cfg_attr(miri, ignore) to #[ignore] keeps the count
        // but must not reuse the allowance.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\n#[test]\n#[ignore]\nfn b() {}\n",
        )
        .unwrap();
        assert!(run(dir.path(), false).is_err());
        // A rustfmt-wrapped multi-line cfg_attr is one attribute and
        // matches the declared condition.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\n#[test]\n#[cfg_attr(\n    miri,\n    ignore\n)]\nfn b() {}\n",
        )
        .unwrap();
        run(dir.path(), false).unwrap();
        // Commented-out and quoted #[test] do not hold the floor up.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "/* #[test] fn a() {} */\nconst S: &str = \"#[test] \";\n#[test]\n#[cfg_attr(miri, ignore)]\nfn b() {}\n",
        )
        .unwrap();
        assert!(run(dir.path(), false).is_err());
        // A failed seal writes nothing: the extra ignored test must not
        // leave a raised floor behind in the contract.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\n#[test]\n#[cfg_attr(miri, ignore)]\nfn b() {}\n#[test]\n#[ignore]\nfn c() {}\n",
        )
        .unwrap();
        assert!(run(dir.path(), true).is_err());
        let contract = std::fs::read_to_string(dir.path().join(CONTRACT_PATH)).unwrap();
        assert!(contract.contains("\"min_tests\":2"), "{contract}");
    }

    #[test]
    fn scanner_survives_raw_strings_unicode_and_trailing_commas() {
        // Raw string, unicode block comment and identifier before the
        // tests must not blank or crash the scan.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "const R: &str = r#\"#[ignore] fn fake() {} \"#;\nconst C: &std::ffi::CStr = c\"hello!\";\n/* explicação — ç */\n#[test]\nfn a() {}\n#[test]\n#[cfg_attr(miri, ignore)]\nfn b() {}\n",
        )
        .unwrap();
        run(dir.path(), false).unwrap();
        // Trailing comma still enables the ignore.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\n#[test]\n#[cfg_attr(miri, ignore)]\nfn b() {}\n#[test]\n#[cfg_attr(all(), ignore,)]\nfn c() {}\n",
        )
        .unwrap();
        assert!(run(dir.path(), false).is_err());
        // A string-valued ignore can be declared exactly as written.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\n#[test]\n#[ignore = \"requires network\"]\nfn b() {}\n",
        )
        .unwrap();
        let contract_path = dir.path().join(CONTRACT_PATH);
        let contract = std::fs::read_to_string(&contract_path).unwrap().replace(
            "#[cfg_attr(miri, ignore)]",
            "#[ignore = \\\"requires network\\\"]",
        );
        std::fs::write(&contract_path, contract).unwrap();
        run(dir.path(), false).unwrap();
        // Raw-identifier ignore is still an ignore; a doc literal that
        // merely contains the ignore spelling is not.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\n#[test]\n#[cfg_attr(miri, ignore)]\nfn b() {}\n#[test]\n#[r#ignore]\nfn c() {}\n",
        )
        .unwrap();
        assert!(run(dir.path(), false).is_err());
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\n#[cfg_attr(all(), doc = \"call(foo, ignore)\")]\nfn a() {}\n#[test]\n#[cfg_attr(miri, ignore)]\nfn b() {}\n",
        )
        .unwrap();
        run(dir.path(), false).unwrap();
        // A cfg flag named `ignore` in the predicate is not an ignore.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\n#[cfg_attr(any(unix, ignore), doc = \"explanation\")]\nfn a() {}\n#[test]\n#[cfg_attr(miri, ignore)]\nfn b() {}\n",
        )
        .unwrap();
        run(dir.path(), false).unwrap();
        // An ignore after another applied attribute still counts.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\n#[test]\n#[cfg_attr(miri, ignore)]\nfn b() {}\n#[test]\n#[cfg_attr(all(), allow(dead_code), ignore)]\nfn c() {}\n",
        )
        .unwrap();
        assert!(run(dir.path(), false).is_err());
        // A nested cfg_attr can apply the ignore too.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\n#[test]\n#[cfg_attr(miri, ignore)]\nfn b() {}\n#[test]\n#[cfg_attr(all(), cfg_attr(all(), ignore))]\nfn c() {}\n",
        )
        .unwrap();
        assert!(run(dir.path(), false).is_err());
        // The literal in the condition is part of the allowance:
        // retargeting windows to linux is a new allowance.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\n#[test]\n#[cfg_attr(target_os = \"linux\", ignore)]\nfn b() {}\n",
        )
        .unwrap();
        let contract_path = dir.path().join(CONTRACT_PATH);
        let contract = std::fs::read_to_string(&contract_path).unwrap().replace(
            "#[cfg_attr(miri, ignore)]",
            "#[cfg_attr(target_os = \\\"windows\\\", ignore)]",
        );
        std::fs::write(&contract_path, contract).unwrap();
        assert!(run(dir.path(), false).is_err());
        // A raw-identifier fn name is the plain test name.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\n#[test]\n#[cfg_attr(miri, ignore)]\nfn r#b() {}\n",
        )
        .unwrap();
        run(dir.path(), false).unwrap();
        // An escaped-quote char literal must not unblank the string
        // after it, and `'\\n'` must not blank the comment opener.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "const Q: char = '\\'';\nconst S: &str = \"#[test]\";\n#[test]\n#[cfg_attr(miri, ignore)]\nfn b() {}\n",
        )
        .unwrap();
        assert!(run(dir.path(), false).is_err());
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "const N: char = '\\n'; /* #[test] */\n#[test]\n#[cfg_attr(miri, ignore)]\nfn b() {}\n",
        )
        .unwrap();
        assert!(run(dir.path(), false).is_err());
        // Reverting the escape skip makes `'"'` a literal and counts #[test].
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "'\\''\"'#[test]\";\n#[test]\n#[cfg_attr(miri, ignore)]\nfn b() {}\n",
        )
        .unwrap();
        assert!(run(dir.path(), false).is_err());
        // Unicode whitespace and `# [` spellings normalize like ASCII.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\n#[test]\n#[cfg_attr(\u{2028}miri, ignore)]\nfn b() {}\n",
        )
        .unwrap();
        run(dir.path(), false).unwrap();
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\n#[test]\n# [ignore]\nfn b() {}\n",
        )
        .unwrap();
        assert!(run(dir.path(), false).is_err());
        // An inner ignore inside the fn body skips the test too.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\n#[test]\nfn b() { #![ignore] }\n",
        )
        .unwrap();
        assert!(run(dir.path(), false).is_err());
        // Unexpanded macro tokens are not attributes on items, even
        // across whitespace and comments.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() { let _ = stringify /* gap */ ! (#[ignore]); }\n#[test]\n#[cfg_attr(miri, ignore)]\nfn b() {}\n",
        )
        .unwrap();
        run(dir.path(), false).unwrap();
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "macro_rules! r#type { () => { #[ignore] fn fake() {} } }\n#[test]\nfn a() {}\n#[test]\n#[cfg_attr(miri, ignore)]\nfn b() {}\n",
        )
        .unwrap();
        run(dir.path(), false).unwrap();
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "macro_rules! r#caf\u{e9} { () => { #[ignore] fn fake() {} } }\n#[test]\nfn a() { let _ = stringify\u{2028}!(#[ignore]); }\n#[test]\n#[cfg_attr(miri, ignore)]\nfn b() {}\n",
        )
        .unwrap();
        run(dir.path(), false).unwrap();
        // Spaced and inner spellings reach the scanner directly.
        assert!(
            attributes("#[test]\n# [ignore]\nfn b() {}")
                .iter()
                .any(|a| is_ignore(&a.code))
        );
        assert!(
            attributes("#[test]\nfn b() { # /* gap */ ! [ignore] }")
                .iter()
                .any(|a| is_ignore(&a.code))
        );
        // A raw-keyword module still scopes the test identity.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\nmod r#mod { #[test] #[cfg_attr(miri, ignore)] fn b() {} }\n",
        )
        .unwrap();
        assert!(run(dir.path(), false).is_err());
        // Same fn name in another module is a different test.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\nmod x { #[test] fn b() {} }\nmod y { #[test] #[cfg_attr(miri, ignore)] fn b() {} }\n",
        )
        .unwrap();
        assert!(run(dir.path(), false).is_err());
        // An ignore on a struct cannot borrow the next test's allowance.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\n#[cfg_attr(miri, ignore)]\nstruct Marker;\n#[test]\nfn b() {}\n",
        )
        .unwrap();
        assert!(run(dir.path(), false).is_err());
    }

    #[test]
    fn classification_spoofing_path_does_not_persist_a_seal() {
        // Both diagnostics for this file contain "is unclassified"
        // (it is the filename); only the classification one may let a
        // reseal persist, and the undeclared ignore forbids it.
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/is unclassified.rs"),
            "#[test]\n#[ignore]\nfn extra() {}\n",
        )
        .unwrap();
        let before = std::fs::read_to_string(dir.path().join(CONTRACT_PATH)).unwrap();
        assert!(run(dir.path(), true).is_err());
        let after = std::fs::read_to_string(dir.path().join(CONTRACT_PATH)).unwrap();
        assert_eq!(before, after);
    }
}
