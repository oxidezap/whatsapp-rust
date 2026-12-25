//! File-size ratchet: no Rust file grows past 800 lines, and the files
//! already past it are pinned at their exact current size in
//! `tools/xtask/file-size-baseline.json`. Splitting a god-file is the
//! intended fix; `--update` only ever shrinks the baseline (lower an
//! entry, drop one at or under the limit), so raising or adding an
//! entry is always a manual, reviewed edit in the same diff.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::path::{Component, Path};

const BASELINE_PATH: &str = "tools/xtask/file-size-baseline.json";
const LIMIT: usize = 800;

#[derive(Serialize)]
#[serde(deny_unknown_fields)]
struct Baseline {
    files: BTreeMap<String, usize>,
}

/// Hand-written so a duplicated path in the JSON is rejected instead of
/// silently keeping the last entry, which would let one of two pinned
/// sizes hide the other.
impl<'de> Deserialize<'de> for Baseline {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            #[serde(deserialize_with = "unique_files")]
            files: BTreeMap<String, usize>,
        }
        fn unique_files<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<BTreeMap<String, usize>, D::Error> {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = BTreeMap<String, usize>;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a map of path to line count")
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut access: A,
                ) -> Result<Self::Value, A::Error> {
                    let mut files = BTreeMap::new();
                    while let Some((path, lines)) = access.next_entry::<String, usize>()? {
                        if files.insert(path.clone(), lines).is_some() {
                            return Err(serde::de::Error::custom(format!(
                                "duplicate baseline entry for {path:?}"
                            )));
                        }
                    }
                    Ok(files)
                }
            }
            deserializer.deserialize_map(Visitor)
        }
        Raw::deserialize(deserializer).map(|raw| Baseline { files: raw.files })
    }
}

/// Violations split by whether `--update` may persist past them: stale
/// entries are exactly what it rewrites, everything else must be fixed
/// by splitting the file or by a reviewed baseline edit.
#[derive(Default)]
struct Violations {
    blocking: Vec<String>,
    stale: Vec<String>,
}

impl Violations {
    fn is_empty(&self) -> bool {
        self.blocking.is_empty() && self.stale.is_empty()
    }
}

pub fn run(root: &Path, update: bool) -> Result<()> {
    let path = root.join(BASELINE_PATH);
    let mut baseline: Baseline =
        serde_json::from_slice(&std::fs::read(&path).with_context(|| format!("read {path:?}"))?)
            .with_context(|| format!("parse {path:?}"))?;
    let actual = scan(root)?;
    ensure!(!actual.is_empty(), "no Rust files found under {root:?}");
    let mut violations = check(&baseline, &actual);
    if update && violations.blocking.is_empty() {
        shrink(&mut baseline, &actual);
        let mut text = serde_json::to_string_pretty(&baseline)?;
        text.push('\n');
        if std::fs::read(&path)? != text.as_bytes() {
            xtask_support::write(&path, text.as_bytes())?;
            println!("Updated {BASELINE_PATH}; review the diff before committing.");
        }
        violations = check(&baseline, &actual);
    }
    if violations.is_empty() {
        println!(
            "file-size guard: {} Rust files, {} baselined over {LIMIT} lines",
            actual.len(),
            baseline.files.len()
        );
        Ok(())
    } else {
        for message in violations.blocking.iter().chain(&violations.stale) {
            eprintln!("file-size guard: {message}");
        }
        let total = violations.blocking.len() + violations.stale.len();
        if violations.blocking.is_empty() {
            bail!(
                "{total} violation(s); run `cargo xt ci file-size --update` \
                 to shrink stale baseline entries (it never adds or raises entries)"
            )
        } else {
            bail!(
                "{total} violation(s); split the file, or make a reviewed \
                 baseline edit in the same diff to add or raise the entry"
            )
        }
    }
}

fn check(baseline: &Baseline, actual: &BTreeMap<String, usize>) -> Violations {
    let mut violations = Violations::default();
    for (path, pinned) in &baseline.files {
        if !valid_path(path) {
            violations
                .blocking
                .push(format!("invalid baseline path {path:?}"));
            continue;
        }
        match actual.get(path) {
            None => violations
                .stale
                .push(format!("{path}: baselined at {pinned} lines but missing")),
            Some(&lines) if lines > *pinned => violations.blocking.push(format!(
                "{path}: {lines} lines, baselined at {pinned}; split it instead of growing it"
            )),
            Some(&lines) if lines <= LIMIT => violations.stale.push(format!(
                "{path}: {lines} lines is within the {LIMIT}-line limit; drop the baseline entry"
            )),
            Some(&lines) if lines < *pinned => violations.stale.push(format!(
                "{path}: {lines} lines, baselined at {pinned}; ratchet the baseline down"
            )),
            Some(_) => {}
        }
    }
    for (path, lines) in actual {
        if *lines > LIMIT && !baseline.files.contains_key(path) {
            violations.blocking.push(format!(
                "{path}: {lines} lines exceeds the {LIMIT}-line limit and is not baselined; \
                 split it, or add a baseline entry in the same diff for review"
            ));
        }
    }
    violations
}

/// The only rewrite `--update` performs: pin each surviving entry at its
/// current size and drop entries that no longer exceed the limit. New
/// or grown files are blocking violations, so this never adds or
/// raises an entry.
fn shrink(baseline: &mut Baseline, actual: &BTreeMap<String, usize>) {
    baseline
        .files
        .retain(|path, pinned| match actual.get(path) {
            Some(&lines) if lines > LIMIT => {
                *pinned = lines;
                true
            }
            _ => false,
        });
}

fn valid_path(path: &str) -> bool {
    path.ends_with(".rs")
        && !path.contains('\\')
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

/// Every `.rs` file under the root, keyed by `/`-separated relative
/// path. Only the root `target/` (build output) and `.git/` are
/// skipped: a nested directory named `target` is source like any
/// other, and exempting test or generated files would make renaming
/// the way around the guard.
fn scan(root: &Path) -> Result<BTreeMap<String, usize>> {
    let mut files = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries = std::fs::read_dir(&dir)
            .with_context(|| format!("read {dir:?}"))?
            .collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let relative = path
                .strip_prefix(root)
                .expect("walk stays under root")
                .components()
                .map(|c| c.as_os_str().to_str().context("non-UTF-8 path"))
                .collect::<Result<Vec<_>>>()?
                .join("/");
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                // Following one could count a file twice or escape the
                // tree; the repository tracks no symlinks.
                bail!("{relative}: symlinks are not allowed in the tree");
            } else if kind.is_dir() {
                if relative != "target" && relative != ".git" {
                    stack.push(path);
                }
            } else if relative.ends_with(".rs") {
                let bytes = std::fs::read(&path).with_context(|| format!("read {path:?}"))?;
                files.insert(relative, count_lines(&bytes));
            }
        }
    }
    Ok(files)
}

fn count_lines(bytes: &[u8]) -> usize {
    let newlines = bytes.iter().filter(|&&b| b == b'\n').count();
    // A final line without a terminator is still a line.
    newlines + usize::from(!bytes.is_empty() && !bytes.ends_with(b"\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[(&str, usize)]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (path, lines) in files {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x\n".repeat(*lines)).unwrap();
        }
        root
    }

    fn baseline(files: &[(&str, usize)]) -> Baseline {
        Baseline {
            files: files.iter().map(|(p, n)| (p.to_string(), *n)).collect(),
        }
    }

    #[test]
    fn limit_is_inclusive_and_unbaselined_growth_fails() {
        let root = tree(&[("src/at.rs", LIMIT), ("src/over.rs", LIMIT + 1)]);
        let actual = scan(root.path()).unwrap();
        let violations = check(&baseline(&[]), &actual);
        assert_eq!(violations.blocking.len(), 1);
        assert!(violations.blocking[0].contains("src/over.rs"));
        assert!(violations.stale.is_empty());
    }

    #[test]
    fn baselined_file_must_match_exactly() {
        let root = tree(&[
            ("src/exact.rs", 900),
            ("src/grown.rs", 901),
            ("src/shrunk.rs", 899),
            ("src/fixed.rs", LIMIT),
        ]);
        let actual = scan(root.path()).unwrap();
        let violations = check(
            &baseline(&[
                ("src/exact.rs", 900),
                ("src/grown.rs", 900),
                ("src/shrunk.rs", 900),
                ("src/fixed.rs", 900),
                ("src/gone.rs", 900),
            ]),
            &actual,
        );
        assert_eq!(violations.blocking.len(), 1);
        assert!(violations.blocking[0].contains("src/grown.rs"));
        assert_eq!(violations.stale.len(), 3);
    }

    #[test]
    fn update_only_shrinks() {
        let root = tree(&[("src/shrunk.rs", 899), ("src/fixed.rs", LIMIT)]);
        let actual = scan(root.path()).unwrap();
        let mut base = baseline(&[("src/shrunk.rs", 900), ("src/fixed.rs", 900)]);
        shrink(&mut base, &actual);
        assert_eq!(base.files, BTreeMap::from([("src/shrunk.rs".into(), 899)]));
    }

    #[test]
    fn duplicate_and_invalid_baseline_entries_fail() {
        let duplicate = br#"{"files":{"src/a.rs":900,"src/a.rs":901}}"#;
        assert!(serde_json::from_slice::<Baseline>(duplicate).is_err());
        let root = tree(&[("src/a.rs", 10)]);
        let actual = scan(root.path()).unwrap();
        for path in ["../a.rs", "/abs/a.rs", "src/a.txt", "src\\a.rs"] {
            let violations = check(&baseline(&[(path, 900)]), &actual);
            assert_eq!(violations.blocking.len(), 1, "{path}");
        }
    }

    #[test]
    fn only_root_target_and_git_are_skipped() {
        let root = tree(&[
            ("target/gen.rs", 900),
            (".git/hook.rs", 900),
            ("src/target/nested.rs", 900),
            ("src/tests.rs", 900),
        ]);
        let actual = scan(root.path()).unwrap();
        assert_eq!(
            actual.keys().collect::<Vec<_>>(),
            ["src/target/nested.rs", "src/tests.rs"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_fail_closed() {
        let root = tree(&[("src/real.rs", 10)]);
        std::os::unix::fs::symlink(
            root.path().join("src/real.rs"),
            root.path().join("src/link.rs"),
        )
        .unwrap();
        assert!(scan(root.path()).is_err());
    }

    #[test]
    fn update_fixes_stale_entries_but_never_writes_past_blocking_ones() {
        let root = tree(&[("src/shrunk.rs", 899), ("src/new.rs", 900)]);
        let baseline_path = root.path().join(BASELINE_PATH);
        std::fs::create_dir_all(baseline_path.parent().unwrap()).unwrap();
        let original = "{\"files\":{\"src/shrunk.rs\":900}}\n";
        std::fs::write(&baseline_path, original).unwrap();
        // src/new.rs is blocking, so --update must not persist the shrink,
        // and the failure must not advise running it.
        let error = run(root.path(), true).unwrap_err().to_string();
        assert!(error.contains("reviewed baseline edit"), "{error}");
        assert!(!error.contains("--update"), "{error}");
        assert_eq!(std::fs::read_to_string(&baseline_path).unwrap(), original);
        std::fs::remove_file(root.path().join("src/new.rs")).unwrap();
        // Stale-only failure without --update names the command that fixes it.
        let error = run(root.path(), false).unwrap_err().to_string();
        assert!(error.contains("--update"), "{error}");
        run(root.path(), true).unwrap();
        assert_eq!(
            std::fs::read_to_string(&baseline_path).unwrap(),
            "{\n  \"files\": {\n    \"src/shrunk.rs\": 899\n  }\n}\n"
        );
        run(root.path(), false).unwrap();
    }

    #[test]
    fn line_counting_covers_unterminated_and_empty_files() {
        assert_eq!(count_lines(b""), 0);
        assert_eq!(count_lines(b"x"), 1);
        assert_eq!(count_lines(b"x\n"), 1);
        assert_eq!(count_lines(b"x\r\ny"), 2);
    }
}
