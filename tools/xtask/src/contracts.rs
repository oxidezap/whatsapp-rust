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
    count: usize,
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
        let mut text = serde_json::to_string_pretty(&contracts)?;
        text.push('\n');
        xtask_support::write(&path, text.as_bytes())?;
        println!("Resealed {CONTRACT_PATH}; review the diff before committing.");
    }
    let mut errors = Vec::new();
    let mut claimed = BTreeSet::new();
    let mut names = BTreeSet::new();
    for parcel in &contracts.parcels {
        if !names.insert(parcel.name.as_str()) {
            errors.push(format!("duplicate parcel name {:?}", parcel.name));
        }
        verify(root, parcel, &mut claimed, &mut errors);
    }
    if errors.is_empty() {
        for parcel in &contracts.parcels {
            println!(
                "sealed parcel {:?}: {} files, test floor {}, {} allowed ignores",
                parcel.name,
                parcel.files.len(),
                parcel.min_tests,
                parcel
                    .allowed_ignores
                    .iter()
                    .map(|a| a.count)
                    .sum::<usize>()
            );
        }
        Ok(())
    } else {
        for error in &errors {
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

fn verify(root: &Path, parcel: &Parcel, claimed: &mut BTreeSet<String>, errors: &mut Vec<String>) {
    let name = &parcel.name;
    if parcel.min_tests == 0 {
        errors.push(format!("{name}: min_tests must be positive"));
    }
    let on_disk = match walk(root, parcel) {
        Ok(files) => files,
        Err(error) => {
            errors.push(format!("{name}: {error:#}"));
            return;
        }
    };
    let listed: BTreeMap<&str, &ContractFile> =
        parcel.files.iter().map(|f| (f.path.as_str(), f)).collect();
    if listed.len() != parcel.files.len() {
        errors.push(format!("{name}: duplicate file entries"));
    }
    for path in &on_disk {
        if !claimed.insert(path.clone()) {
            errors.push(format!("{name}: {path} is claimed by another parcel"));
        }
        match listed.get(path.as_str()) {
            None => errors.push(format!("{name}: {path} is not in the contract inventory")),
            Some(file) => verify_file(root, name, file, errors),
        }
    }
    for file in &parcel.files {
        if !on_disk.contains(&file.path) {
            errors.push(format!(
                "{name}: {} is listed but missing on disk",
                file.path
            ));
        }
    }
    match count_tests(root, parcel) {
        Ok(tests) if tests < parcel.min_tests => errors.push(format!(
            "{name}: {tests} tests below the sealed floor of {}; \
             restore the tests or lower the floor in a reviewed contract edit",
            parcel.min_tests
        )),
        Ok(_) => {}
        Err(error) => errors.push(format!("{name}: {error:#}")),
    }
    verify_ignores(root, parcel, errors);
}

fn verify_file(root: &Path, parcel: &str, file: &ContractFile, errors: &mut Vec<String>) {
    if file.class == Class::Unclassified {
        errors.push(format!(
            "{parcel}: {} is unclassified; set its class in {CONTRACT_PATH}",
            file.path
        ));
    }
    match (file.class, &file.sha256) {
        (Class::Fixture, Some(expected)) => match std::fs::read(root.join(&file.path)) {
            Ok(bytes) if &xtask_support::sha256(&bytes) == expected => {}
            Ok(_) => errors.push(format!(
                "{parcel}: fixture {} changed without a reseal; \
                 expected behavior must not move silently with the code",
                file.path
            )),
            Err(error) => errors.push(format!("{parcel}: read {}: {error}", file.path)),
        },
        (Class::Fixture, None) => {
            errors.push(format!("{parcel}: fixture {} has no sha256", file.path))
        }
        (_, Some(_)) => errors.push(format!(
            "{parcel}: {} is not a fixture but carries a sha256",
            file.path
        )),
        (_, None) => {}
    }
}

/// PASS without skip: every `#[ignore]` / `cfg_attr(.., ignore)` in the parcel
/// must be declared, with a reason, at its exact count.
fn verify_ignores(root: &Path, parcel: &Parcel, errors: &mut Vec<String>) {
    let mut actual: BTreeMap<String, usize> = BTreeMap::new();
    for file in parcel.files.iter().filter(|f| f.path.ends_with(".rs")) {
        match std::fs::read_to_string(root.join(&file.path)) {
            Ok(text) => {
                let count = text.lines().filter(|line| is_ignore(line)).count();
                if count > 0 {
                    actual.insert(file.path.clone(), count);
                }
            }
            Err(error) => errors.push(format!("{}: read {}: {error}", parcel.name, file.path)),
        }
    }
    let mut declared: BTreeMap<&str, &AllowedIgnore> = BTreeMap::new();
    for allowed in &parcel.allowed_ignores {
        if allowed.reason.trim().is_empty() || allowed.count == 0 {
            errors.push(format!(
                "{}: allowed ignore for {} needs a positive count and a reason",
                parcel.name, allowed.path
            ));
        }
        if declared.insert(&allowed.path, allowed).is_some() {
            errors.push(format!(
                "{}: duplicate allowed ignore for {}",
                parcel.name, allowed.path
            ));
        }
    }
    for (path, count) in &actual {
        match declared.get(path.as_str()) {
            Some(allowed) if allowed.count == *count => {}
            Some(allowed) => errors.push(format!(
                "{}: {path} has {count} ignored tests, contract allows {}",
                parcel.name, allowed.count
            )),
            None => errors.push(format!(
                "{}: {path} has {count} undeclared ignored test(s); \
                 declare them with a reason or remove the ignore",
                parcel.name
            )),
        }
    }
    for path in declared.keys() {
        if !actual.contains_key(*path) {
            errors.push(format!(
                "{}: allowed ignore for {path} no longer matches any ignored test; \
                 remove the stale allowance",
                parcel.name
            ));
        }
    }
}

fn is_ignore(line: &str) -> bool {
    let line = line.trim();
    line.starts_with("#[ignore") || (line.starts_with("#[cfg_attr(") && line.contains(", ignore"))
}

fn count_tests(root: &Path, parcel: &Parcel) -> Result<usize> {
    let mut tests = 0;
    for file in parcel.files.iter().filter(|f| f.path.ends_with(".rs")) {
        let text = std::fs::read_to_string(root.join(&file.path))
            .with_context(|| format!("read {}", file.path))?;
        tests += text
            .lines()
            .filter(|line| {
                let line = line.trim();
                line == "#[test]" || line.starts_with("#[tokio::test")
            })
            .count();
    }
    Ok(tests)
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
                "path": "parcel/lib.rs", "count": 1, "reason": "miri is too slow"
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
        let dir = fixture_tree();
        std::fs::write(dir.path().join("parcel/lib.rs"), "#[test]\nfn a() {}\n").unwrap();
        assert!(run(dir.path(), false).is_err());
        // Reseal must not lower the floor or drop the ignore allowance.
        assert!(run(dir.path(), true).is_err());
        let dir = fixture_tree();
        std::fs::write(
            dir.path().join("parcel/lib.rs"),
            "#[test]\nfn a() {}\n#[test]\n#[ignore]\nfn b() {}\n#[test]\n#[ignore]\nfn c() {}\n",
        )
        .unwrap();
        assert!(run(dir.path(), false).is_err());
    }
}
