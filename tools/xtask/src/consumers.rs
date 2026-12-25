//! Independent API hosts: explicit modes, no workspace feature unification.
use anyhow::{Context, Result, ensure};
use clap::{Subcommand, ValueEnum};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::num::NonZeroUsize;
use std::path::{Component, Path};
use std::process::Command;
use std::time::Instant;

const REGISTRY: &str = "tools/xtask/consumers.json";
// These are the only test manifests belonging to the root workspace, not API hosts.
const WORKSPACE_TESTS: &[&str] = &["tests/bench-integration/Cargo.toml", "tests/e2e/Cargo.toml"];

#[derive(Subcommand)]
pub enum Task {
    /// Fail on missing registrations, stale paths or invalid modes (no Cargo builds).
    Check,
    /// Execute the registered commands; test includes rustdoc negative controls.
    Run {
        #[arg(long, value_enum)]
        lane: Lane,
        /// Cargo toolchain for the hosts, independent of the xtask build toolchain.
        #[arg(long)]
        toolchain: Option<String>,
        /// Limit local validation to one registered manifest.
        #[arg(long)]
        manifest: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long, conflicts_with_all = ["manifest", "dry_run"])]
        expected_head: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Lane {
    Native,
    Msrv,
    Wasm,
}
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Check,
    Build,
    Test,
    Run,
}
impl Mode {
    fn command(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Build => "build",
            Self::Test => "test",
            Self::Run => "run",
        }
    }
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Consumer {
    manifest: String,
    // Legacy fixtures without a committed lock resolve independently; never use
    // the root lock or add them to its workspace to make --locked work.
    locked: bool,
    commands: Vec<Invocation>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Invocation {
    lanes: Vec<Lane>,
    mode: Mode,
    #[serde(default)]
    features: Vec<String>,
    #[serde(default)]
    no_default_features: bool,
    #[serde(default)]
    release: bool,
    #[serde(default)]
    bin: Option<String>,
    #[serde(default)]
    test: Option<String>,
    #[serde(default)]
    wasm_test: bool,
    #[serde(default)]
    lib: bool,
    /// A directed negative binary must fail for this diagnostic, not a missing dependency.
    #[serde(default)]
    expect_failure: Option<ExpectedFailure>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectedFailure {
    error_code: String,
    contains: Vec<String>,
    #[serde(default)]
    source: Option<String>,
}
impl ExpectedFailure {
    fn verify(&self, success: bool, stdout: &str) -> Result<()> {
        ensure!(!success, "removed API unexpectedly compiled");
        let errors = stdout
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|message| {
                message["reason"] == "compiler-message" && message["message"]["level"] == "error"
            })
            .collect::<Vec<_>>();
        ensure!(
            errors.len() == 1,
            "negative control needs exactly one compiler error, got {}",
            errors.len()
        );
        let diagnostic = &errors[0]["message"];
        ensure!(
            diagnostic["code"]["code"] == self.error_code,
            "negative control did not report {}",
            self.error_code
        );
        // The rendered diagnostic also carries expected/found type labels and
        // source spans, needed for directed E0308/E0639 library controls.
        let text = diagnostic["rendered"]
            .as_str()
            .or_else(|| diagnostic["message"].as_str())
            .context("compiler diagnostic text")?;
        for needle in &self.contains {
            ensure!(
                text.contains(needle),
                "negative control's {} diagnostic did not report {needle:?}",
                self.error_code
            );
        }
        if let Some(source) = &self.source {
            let spans = diagnostic["spans"]
                .as_array()
                .context("compiler source spans")?;
            ensure!(
                spans.iter().any(|span| {
                    span["is_primary"] == true
                        && span["file_name"]
                            .as_str()
                            .is_some_and(|name| Path::new(name).ends_with(source))
                }),
                "negative control must fail at {source}"
            );
        }
        Ok(())
    }
}

pub(crate) fn verify_mutation(
    output: &std::process::Output,
    code: &str,
    needle: &str,
    source: &str,
) -> Result<()> {
    ExpectedFailure {
        error_code: code.into(),
        contains: vec![needle.into()],
        source: Some(source.into()),
    }
    .verify(
        output.status.success(),
        &String::from_utf8_lossy(&output.stdout),
    )
    .with_context(|| String::from_utf8_lossy(&output.stderr).into_owned())
}

fn manifest_key(path: &Path) -> Result<String> {
    Ok(path
        .components()
        .map(|part| part.as_os_str().to_str().context("non-UTF8 manifest path"))
        .collect::<Result<Vec<_>>>()?
        .join("/"))
}

fn discover(dir: &Path, root: &Path, manifests: &mut BTreeSet<String>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        // Only build output and VCS metadata are excluded; hidden host source
        // directories must not bypass registration.
        if name == "target" || name == ".git" {
            continue;
        }
        let kind = entry.file_type()?;
        ensure!(
            !kind.is_symlink(),
            "symlink in consumer tree: {}",
            entry.path().display()
        );
        if kind.is_dir() {
            discover(&entry.path(), root, manifests)?;
        } else if name == "Cargo.toml" {
            manifests.insert(manifest_key(entry.path().strip_prefix(root)?)?);
        }
    }
    Ok(())
}

fn validate(root: &Path, consumers: &[Consumer]) -> Result<()> {
    let mut registered = BTreeSet::new();
    for consumer in consumers {
        let path = Path::new(&consumer.manifest);
        ensure!(
            !consumer.manifest.contains('\\')
                && path.components().all(|c| matches!(c, Component::Normal(_)))
                && path.starts_with("tests")
                && path.file_name().is_some_and(|n| n == "Cargo.toml"),
            "invalid consumer manifest path: {}",
            consumer.manifest
        );
        ensure!(
            registered.insert(consumer.manifest.clone()),
            "duplicate consumer: {}",
            consumer.manifest
        );
        ensure!(
            root.join(path).is_file(),
            "registered consumer missing: {}",
            consumer.manifest
        );
        let text = std::fs::read_to_string(root.join(path))?;
        ensure!(
            text.lines().any(|line| line.trim() == "[workspace]"),
            "{} must remain a standalone workspace",
            consumer.manifest
        );
        ensure!(
            !consumer.locked || root.join(path).with_file_name("Cargo.lock").is_file(),
            "{} requires a committed Cargo.lock",
            consumer.manifest
        );
        ensure!(
            !consumer.commands.is_empty(),
            "{} has no commands",
            consumer.manifest
        );
        let mut modes = BTreeSet::new();
        let mut has_native = false;
        let mut has_msrv = false;
        for invocation in &consumer.commands {
            ensure!(
                !invocation.lanes.is_empty(),
                "{} has a command without lanes",
                consumer.manifest
            );
            ensure!(
                invocation
                    .lanes
                    .iter()
                    .enumerate()
                    .all(|(i, lane)| !invocation.lanes[..i].contains(lane)),
                "{} has duplicate lanes",
                consumer.manifest
            );
            if invocation.expect_failure.is_none() {
                has_native |= invocation.lanes.contains(&Lane::Native);
                has_msrv |= invocation.lanes.contains(&Lane::Msrv);
            }
            ensure!(
                !invocation.lanes.contains(&Lane::Wasm)
                    || matches!(invocation.mode, Mode::Check | Mode::Build)
                    || invocation.wasm_test,
                "{}: WASM execution requires an explicit test runner",
                consumer.manifest
            );
            ensure!(
                !invocation.wasm_test
                    || (invocation.lanes == [Lane::Wasm]
                        && invocation.mode == Mode::Test
                        && invocation.test.is_some()),
                "{}: configured WASM execution must select a named test on the WASM lane only",
                consumer.manifest
            );
            ensure!(
                usize::from(invocation.lib)
                    + usize::from(invocation.bin.is_some())
                    + usize::from(invocation.test.is_some())
                    <= 1,
                "{}: select one lib, bin or test target",
                consumer.manifest
            );
            ensure!(
                !invocation.lib || invocation.mode != Mode::Run,
                "{}: cannot run a library",
                consumer.manifest
            );
            if let Some(expected) = &invocation.expect_failure {
                ensure!(
                    invocation.mode == Mode::Check && (invocation.bin.is_some() || invocation.lib),
                    "{}: directed negatives must check an explicit lib or named bin target",
                    consumer.manifest
                );
                ensure!(
                    expected.error_code.len() == 5
                        && expected.error_code.starts_with('E')
                        && expected.error_code[1..].bytes().all(|b| b.is_ascii_digit())
                        && !expected.contains.is_empty()
                        && expected.contains.iter().all(|s| !s.is_empty()),
                    "{}: negative control needs an E#### code and API-specific diagnostics",
                    consumer.manifest
                );
            }
            for lane in &invocation.lanes {
                ensure!(
                    modes.insert(format!("{lane:?}:{:?}", invocation.args(consumer, *lane))),
                    "{}: duplicate command",
                    consumer.manifest
                );
            }
        }
        ensure!(
            has_native && has_msrv,
            "{} needs positive execution in both native and MSRV lanes",
            consumer.manifest
        );
    }
    let mut found = BTreeSet::new();
    discover(&root.join("tests"), root, &mut found)?;
    for path in WORKSPACE_TESTS {
        ensure!(
            found.remove(*path),
            "known workspace test manifest missing: {path}"
        );
    }
    let unregistered = found.difference(&registered).cloned().collect::<Vec<_>>();
    let stale = registered.difference(&found).cloned().collect::<Vec<_>>();
    ensure!(
        unregistered.is_empty() && stale.is_empty(),
        "consumer registry drift; unregistered: {unregistered:?}; stale: {stale:?}. Register each tests/ Cargo.toml and meaningful modes in {REGISTRY}"
    );
    Ok(())
}

impl Invocation {
    fn args(&self, consumer: &Consumer, lane: Lane) -> Vec<String> {
        let mut args = vec![
            self.mode.command().into(),
            "--manifest-path".into(),
            consumer.manifest.clone(),
        ];
        if consumer.locked {
            args.push("--locked".into());
        }
        if self.release {
            args.push("--release".into());
        }
        if self.no_default_features {
            args.push("--no-default-features".into());
        }
        if !self.features.is_empty() {
            args.extend(["--features".into(), self.features.join(",")]);
        }
        if let Some(bin) = &self.bin {
            args.extend(["--bin".into(), bin.clone()]);
        }
        if let Some(test) = &self.test {
            args.extend(["--test".into(), test.clone()]);
        }
        if self.lib {
            args.push("--lib".into());
        }
        if lane == Lane::Wasm {
            args.extend(["--target".into(), "wasm32-unknown-unknown".into()]);
        }
        args
    }
}

fn verify_wasm_runner(version: &str, output: &str) -> Result<()> {
    ensure!(
        output.split_whitespace().last() == Some(version),
        "wasm-bindgen-test-runner must match the consumer's wasm-bindgen {version}, got {output:?}"
    );
    Ok(())
}

fn wasm_sdk_source(
    root: &Path,
    consumer: &Consumer,
    invocation: &Invocation,
    toolchain: Option<&str>,
) -> Result<std::path::PathBuf> {
    let mut metadata = Command::new("cargo");
    if let Some(toolchain) = toolchain {
        metadata.arg(format!("+{toolchain}"));
    }
    metadata
        .args([
            "metadata",
            "--format-version",
            "1",
            "--filter-platform",
            "wasm32-unknown-unknown",
            "--manifest-path",
            &consumer.manifest,
            "--features",
            &invocation.features.join(","),
        ])
        .current_dir(root);
    if consumer.locked {
        metadata.arg("--locked");
    }
    if invocation.no_default_features {
        metadata.arg("--no-default-features");
    }
    let resolved: serde_json::Value =
        serde_json::from_slice(&xtask_support::capture(&mut metadata)?.stdout)?;
    let packages = resolved["packages"]
        .as_array()
        .context("consumer packages")?;
    let package = |name: &str| {
        packages
            .iter()
            .find(|p| p["name"] == name)
            .with_context(|| format!("WASM execution requires {name} in the consumer graph"))
    };
    let version = package("wasm-bindgen")?["version"]
        .as_str()
        .context("wasm-bindgen version")?;
    let runner = xtask_support::capture(Command::new("wasm-bindgen-test-runner").arg("--version"))?;
    verify_wasm_runner(version, std::str::from_utf8(&runner.stdout)?)?;
    // Resolve from the consumer graph so package qualification includes the
    // distributed source, never a copied implementation or checkout fallback.
    let manifest = package("whatsapp-rust")?["manifest_path"]
        .as_str()
        .context("SDK manifest")?;
    let source = Path::new(manifest).parent().context("SDK directory")?;
    ensure!(
        source.join("src/client/durability_probe_id.rs").is_file(),
        "SDK probe source is missing"
    );
    println!("WASM SDK source: {}", source.display());
    Ok(source.to_owned())
}

fn configure_cargo(command: &mut Command, root: &Path, lane: Lane, build_jobs: Option<&OsStr>) {
    command
        .current_dir(root)
        // Keep the conservative default for callers without a memory budget,
        // but let CI choose parallel compilation within each isolated profile.
        // Cargo owns validation, including relative job counts such as -1.
        .env("CARGO_BUILD_JOBS", build_jobs.unwrap_or(OsStr::new("1")))
        // Many independent profiles compile the generated protocol crate.
        // Debug symbols and incremental state dwarf these contract tests.
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .env("CARGO_PROFILE_TEST_DEBUG", "0")
        .env("CARGO_TARGET_DIR", root.join("target/consumers"))
        // Do not leak host nightly flags into the MSRV or WASM hosts.
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env(
            "RUSTFLAGS",
            if lane == Lane::Wasm {
                "--cfg getrandom_backend=\"wasm_js\""
            } else {
                ""
            },
        );
}

fn shard_selects(position: usize, shard: Option<(usize, NonZeroUsize)>) -> bool {
    shard.is_none_or(|(index, count)| position % count == index)
}

pub fn run(
    root: &Path,
    task: Task,
    build_jobs: Option<NonZeroUsize>,
    shard: Option<(usize, NonZeroUsize)>,
) -> Result<u8> {
    let consumers: Vec<Consumer> = serde_json::from_slice(&std::fs::read(root.join(REGISTRY))?)?;
    validate(root, &consumers)?;
    let Task::Run {
        lane,
        toolchain,
        manifest,
        dry_run,
        expected_head,
    } = task
    else {
        println!(
            "Consumer registry covers all {} standalone tests/ manifests.",
            consumers.len()
        );
        return Ok(0);
    };
    ensure!(
        lane != Lane::Msrv || toolchain.is_some(),
        "MSRV execution requires --toolchain (CI pins the published floor)"
    );
    if let Some(manifest) = &manifest {
        ensure!(
            consumers.iter().any(|c| &c.manifest == manifest),
            "unknown consumer: {manifest}"
        );
    }
    let mut count = 0;
    let mut first_failure = 0;
    let build_jobs = build_jobs
        .map(|jobs| OsString::from(jobs.to_string()))
        .or_else(|| std::env::var_os("CARGO_BUILD_JOBS"));
    if !dry_run {
        println!(
            "[{lane:?}] Cargo build jobs: {:?}",
            build_jobs.as_deref().unwrap_or(OsStr::new("1"))
        );
    }
    let mut position = 0;
    for consumer in &consumers {
        if manifest.as_ref().is_some_and(|m| m != &consumer.manifest) {
            continue;
        }
        for invocation in &consumer.commands {
            if !invocation.lanes.contains(&lane) {
                continue;
            }
            let selected = shard_selects(position, shard);
            position += 1;
            if !selected {
                continue;
            }
            count += 1;
            let mut args = Vec::new();
            if let Some(toolchain) = &toolchain {
                args.push(format!("+{toolchain}"));
            }
            args.extend(invocation.args(consumer, lane));
            println!("[{lane:?}] cargo {}", args.join(" "));
            if dry_run {
                continue;
            }
            verify_source(root, expected_head.as_deref())?;
            let mut command = Command::new("cargo");
            command.args(&args);
            configure_cargo(&mut command, root, lane, build_jobs.as_deref());
            if invocation.wasm_test {
                command
                    .env(
                        "CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER",
                        "wasm-bindgen-test-runner",
                    )
                    .env(
                        "WHATSAPP_SDK_SOURCE_ROOT",
                        wasm_sdk_source(root, consumer, invocation, toolchain.as_deref())?,
                    );
            }
            // Host tooling measures Cargo wall time, not the SDK's pluggable clock.
            #[allow(clippy::disallowed_methods)]
            let started = Instant::now();
            let (code, elapsed) = if let Some(expected) = &invocation.expect_failure {
                // Structured diagnostics tie the code and API fragments to one
                // primary error, independent of ANSI or unrelated stderr text.
                command
                    .args(["--message-format", "json"])
                    .env("CARGO_TERM_COLOR", "never");
                let output = command
                    .output()
                    .with_context(|| format!("execute {}", consumer.manifest))?;
                let elapsed = started.elapsed();
                let stderr = String::from_utf8_lossy(&output.stderr);
                eprint!("{stderr}");
                let code = match expected.verify(
                    output.status.success(),
                    &String::from_utf8_lossy(&output.stdout),
                ) {
                    Ok(()) => 0,
                    Err(error) => {
                        eprintln!("{error:#}");
                        1
                    }
                };
                (code, elapsed)
            } else {
                let status = command
                    .status()
                    .with_context(|| format!("execute {}", consumer.manifest))?;
                let elapsed = started.elapsed();
                (xtask_support::exit_code(status), elapsed)
            };
            println!(
                "[{lane:?}] finished in {:.3}s; validation status: {code}",
                elapsed.as_secs_f64()
            );
            if code != 0 {
                eprintln!(
                    "consumer failed: {} ({:?}, {lane:?})",
                    consumer.manifest, invocation.mode
                );
                if first_failure == 0 {
                    first_failure = code;
                }
            }
        }
    }
    ensure!(
        count > 0,
        "no registered commands for requested lane/manifest"
    );
    verify_source(root, expected_head.as_deref())?;
    println!("{count} consumer commands selected; first failure: {first_failure}");
    Ok(first_failure)
}

fn verify_source(root: &Path, expected: Option<&str>) -> Result<()> {
    let Some(expected) = expected else {
        return Ok(());
    };
    ensure!(
        expected.len() == 40 && expected.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid expected consumer source head"
    );
    let actual = xtask_support::capture(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(root),
    )?;
    ensure!(
        std::str::from_utf8(&actual.stdout)?.trim() == expected,
        "consumer checkout changed from expected head {expected}"
    );
    let status = xtask_support::capture(
        Command::new("git")
            .args(["status", "--porcelain", "--untracked-files=no"])
            .current_dir(root),
    )?;
    ensure!(
        status.stdout.is_empty(),
        "consumer tracked sources changed during qualification"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn consumer_shards_partition_every_position_once() {
        for count in 1..=4usize {
            let total = NonZeroUsize::new(count).unwrap();
            for positions in [0usize, 1, 2, 13, 14, 40] {
                let mut seen = Vec::new();
                for index in 0..count {
                    for position in 0..positions {
                        if shard_selects(position, Some((index, total))) {
                            seen.push(position);
                        }
                    }
                }
                seen.sort_unstable();
                assert_eq!(seen, (0..positions).collect::<Vec<_>>());
            }
        }
        assert!(shard_selects(0, None));
        // An empty selection is rejected by the caller's count guard.
        assert!(
            (0..3)
                .all(|position| !shard_selects(position, Some((3, NonZeroUsize::new(3).unwrap()))))
        );
    }
    #[test]
    fn source_assertion_rejects_recheckout_and_tracked_mutation() {
        let cache = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.cache");
        std::fs::create_dir_all(&cache).unwrap();
        let root = tempfile::tempdir_in(cache).unwrap();
        let git = |args: &[&str]| {
            xtask_support::capture(Command::new("git").args(args).current_dir(root.path())).unwrap()
        };
        git(&["init", "--quiet"]);
        std::fs::write(root.path().join("source"), "original").unwrap();
        git(&["add", "source"]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--quiet",
            "-m",
            "fixture",
        ]);
        let head = String::from_utf8(git(&["rev-parse", "HEAD"]).stdout).unwrap();
        verify_source(root.path(), Some(head.trim())).unwrap();
        assert!(verify_source(root.path(), Some(&"f".repeat(40))).is_err());
        std::fs::write(root.path().join("source"), "changed").unwrap();
        assert!(verify_source(root.path(), Some(head.trim())).is_err());
        verify_source(root.path(), None).unwrap();
    }

    #[test]
    fn compilation_budget_preserves_lane_isolation() {
        let root = Path::new("isolated-host");
        for lane in [Lane::Native, Lane::Msrv, Lane::Wasm] {
            for jobs in [
                None,
                Some("1"),
                Some("2"),
                Some("4"),
                Some("-1"),
                Some("invalid"),
            ] {
                let mut command = Command::new("cargo");
                command.args(["+host-toolchain", "test", "--locked"]);
                command.env("RUSTFLAGS", "nightly-only");
                command.env("CARGO_ENCODED_RUSTFLAGS", "nightly-only");
                configure_cargo(&mut command, root, lane, jobs.map(OsStr::new));
                let env = command
                    .get_envs()
                    .collect::<std::collections::BTreeMap<_, _>>();
                assert_eq!(
                    env[OsStr::new("CARGO_BUILD_JOBS")],
                    Some(OsStr::new(jobs.unwrap_or("1")))
                );
                assert_eq!(env[OsStr::new("CARGO_ENCODED_RUSTFLAGS")], None);
                assert_eq!(
                    env[OsStr::new("RUSTFLAGS")],
                    Some(OsStr::new(if lane == Lane::Wasm {
                        "--cfg getrandom_backend=\"wasm_js\""
                    } else {
                        ""
                    }))
                );
                for name in [
                    "CARGO_INCREMENTAL",
                    "CARGO_PROFILE_DEV_DEBUG",
                    "CARGO_PROFILE_TEST_DEBUG",
                ] {
                    assert_eq!(env[OsStr::new(name)], Some(OsStr::new("0")));
                }
                assert_eq!(
                    env[OsStr::new("CARGO_TARGET_DIR")],
                    Some(root.join("target/consumers").as_os_str())
                );
                assert_eq!(command.get_current_dir(), Some(root));
                assert_eq!(
                    command.get_args().collect::<Vec<_>>(),
                    ["+host-toolchain", "test", "--locked"]
                );
            }
        }
    }

    fn fixture() -> (tempfile::TempDir, Vec<Consumer>) {
        let root = tempfile::tempdir().unwrap();
        for path in WORKSPACE_TESTS
            .iter()
            .copied()
            .chain(["tests/fixtures/host/Cargo.toml"])
        {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "[workspace]\n").unwrap();
        }
        let consumers = serde_json::from_str(r#"[{"manifest":"tests/fixtures/host/Cargo.toml","locked":false,"commands":[{"lanes":["native","msrv"],"mode":"test"}]}]"#).unwrap();
        (root, consumers)
    }
    #[test]
    fn detects_new_manifests_even_without_consumer_in_their_name() {
        let (root, consumers) = fixture();
        validate(root.path(), &consumers).unwrap();
        assert_eq!(
            manifest_key(Path::new("tests/fixtures/host/Cargo.toml")).unwrap(),
            "tests/fixtures/host/Cargo.toml"
        );
        let added = root.path().join("tests/.new-domain/deep");
        std::fs::create_dir_all(&added).unwrap();
        std::fs::write(added.join("Cargo.toml"), "[workspace]").unwrap();
        let error = validate(root.path(), &consumers).unwrap_err().to_string();
        assert!(
            error.contains("unregistered") && error.contains("tests/.new-domain/deep/Cargo.toml")
        );
    }
    #[test]
    fn rejects_stale_duplicate_nonstandalone_and_empty_registrations() {
        let (root, mut consumers) = fixture();
        consumers[0].commands.clear();
        assert!(validate(root.path(), &consumers).is_err());
        let (root, mut consumers) = fixture();
        consumers[0].manifest = "tests/absent/Cargo.toml".into();
        assert!(validate(root.path(), &consumers).is_err());
        let (root, mut consumers) = fixture();
        consumers.push(serde_json::from_str(&serde_json::json!({"manifest":consumers[0].manifest,"locked":false,"commands":[{"mode":"test","lanes":["native"]}]}).to_string()).unwrap());
        assert!(validate(root.path(), &consumers).is_err());
        let (root, consumers) = fixture();
        std::fs::write(root.path().join(&consumers[0].manifest), "[package]").unwrap();
        assert!(validate(root.path(), &consumers).is_err());
    }
    #[test]
    fn builds_explicit_modes_and_never_uses_all_features_or_test_filters() {
        let (_, consumers) = fixture();
        let invocation: Invocation = serde_json::from_str(r#"{"lanes":["wasm"],"mode":"build","features":["requests"],"release":true,"no_default_features":true}"#).unwrap();
        let args = invocation.args(&consumers[0], Lane::Wasm);
        assert_eq!(
            args,
            [
                "build",
                "--manifest-path",
                "tests/fixtures/host/Cargo.toml",
                "--release",
                "--no-default-features",
                "--features",
                "requests",
                "--target",
                "wasm32-unknown-unknown"
            ]
        );
        let args = consumers[0].commands[0].args(&consumers[0], Lane::Msrv);
        assert_eq!(args[0], "test"); // No --lib: rustdoc negative controls must run too.
        assert!(
            !args
                .iter()
                .any(|arg| arg == "--all-features" || arg == "--lib")
        );
    }
    #[test]
    fn wasm_links_the_sdk_binaries_and_the_typed_requests_probe() {
        let consumers: Vec<Consumer> =
            serde_json::from_str(include_str!("../consumers.json")).unwrap();
        let consumer = consumers
            .iter()
            .find(|consumer| consumer.manifest == "tests/api-consumer/Cargo.toml")
            .unwrap();
        let release_build = |features: &[&str]| {
            consumer
                .commands
                .iter()
                .find(|invocation| {
                    invocation.lanes.contains(&Lane::Wasm)
                        && invocation.mode == Mode::Build
                        && invocation.release
                        && invocation.features == features
                })
                .unwrap()
        };
        let sdk = release_build(&["sdk"]);
        assert!(sdk.bin.is_none() && sdk.test.is_none() && !sdk.lib);
        assert_eq!(
            release_build(&["requests"]).bin.as_deref(),
            Some("requests_probe")
        );
    }

    #[test]
    fn negative_controls_require_the_specific_failure_and_reject_success() {
        let expected = ExpectedFailure {
            error_code: "E0599".into(),
            contains: vec!["VideoStateChanged".into(), "CallEvent".into()],
            source: None,
        };
        let diagnostic = |code: &str, message: &str| {
            serde_json::json!({"reason":"compiler-message","message":{"level":"error","code":{"code":code},"message":message}}).to_string()
        };
        let correct = diagnostic(
            "E0599",
            "no variant named `VideoStateChanged` found for enum `CallEvent`",
        );
        assert!(expected.verify(false, &correct).is_ok());
        assert!(expected.verify(true, &correct).is_err());
        assert!(
            expected
                .verify(false, &diagnostic("E0432", "unresolved import"))
                .is_err()
        );
        assert!(
            expected
                .verify(false, &diagnostic("E0599", "unrelated method absent"))
                .is_err()
        );
        let split = format!(
            "{}\n{}",
            diagnostic("E0599", "unrelated method absent"),
            diagnostic("E0432", "VideoStateChanged CallEvent")
        );
        assert!(expected.verify(false, &split).is_err());
        let typed = ExpectedFailure {
            error_code: "E0308".into(),
            contains: vec!["expected `MessageId`".into(), "found `String`".into()],
            source: None,
        };
        let typed_output = serde_json::json!({"reason":"compiler-message","message":{"level":"error","code":{"code":"E0308"},"message":"mismatched types","rendered":"error[E0308]: mismatched types\nexpected `MessageId`, found `String`"}}).to_string();
        assert!(typed.verify(false, &typed_output).is_ok());
        assert!(
            expected
                .verify(
                    false,
                    &format!("{correct}\n{}", diagnostic("E0432", "another error"))
                )
                .is_err()
        );
    }
    #[test]
    fn negative_controls_require_the_primary_source_when_specified() {
        let expected = ExpectedFailure {
            error_code: "E0639".into(),
            contains: vec!["ImageOptions".into()],
            source: Some("src/media_cache/negative.rs".into()),
        };
        let diagnostic = |file: &str, primary: bool| {
            serde_json::json!({"reason":"compiler-message","message":{
                "level":"error","code":{"code":"E0639"},"message":"ImageOptions",
                "spans":[{"file_name":file,"is_primary":primary}]
            }})
            .to_string()
        };
        assert!(
            expected
                .verify(false, &diagnostic("src/media_cache/negative.rs", true))
                .is_ok()
        );
        assert!(
            expected
                .verify(false, &diagnostic("src/unrelated.rs", true))
                .is_err()
        );
        assert!(
            expected
                .verify(false, &diagnostic("src/media_cache/negative.rs", false))
                .is_err()
        );
    }

    #[test]
    fn refuses_silent_native_or_msrv_coverage_gaps() {
        let (root, mut consumers) = fixture();
        consumers[0].commands[0].lanes = vec![Lane::Native];
        assert!(validate(root.path(), &consumers).is_err());
        consumers[0].commands[0].lanes = vec![Lane::Msrv];
        assert!(validate(root.path(), &consumers).is_err());
    }
    #[test]
    fn named_tests_are_explicit_and_target_selectors_are_exclusive() {
        let (root, mut consumers) = fixture();
        consumers[0].commands[0].test = Some("event_delivery".into());
        assert!(validate(root.path(), &consumers).is_ok());
        let args = consumers[0].commands[0].args(&consumers[0], Lane::Native);
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--test", "event_delivery"])
        );
        consumers[0].commands[0].lib = true;
        assert!(validate(root.path(), &consumers).is_err());
        consumers[0].commands[0].lib = false;
        consumers[0].commands[0].bin = Some("probe".into());
        assert!(validate(root.path(), &consumers).is_err());
        assert!(
            serde_json::from_str::<Invocation>(
                r#"{"lanes":["native"],"mode":"test","test":"event_delivery","unknown":true}"#
            )
            .is_err()
        );
    }
    #[test]
    fn refuses_wasm_test_run_and_missing_locks() {
        let (root, mut consumers) = fixture();
        consumers[0].commands[0].lanes = vec![Lane::Native, Lane::Wasm];
        assert!(validate(root.path(), &consumers).is_err());
        consumers[0].commands[0].lanes = vec![Lane::Native];
        consumers[0].locked = true;
        assert!(validate(root.path(), &consumers).is_err());
    }

    #[test]
    fn wasm_execution_requires_a_named_target_and_matching_runner() {
        let (root, mut consumers) = fixture();
        consumers[0].commands.push(
            serde_json::from_str(
                r#"{"lanes":["wasm"],"mode":"test","test":"timer","wasm_test":true}"#,
            )
            .unwrap(),
        );
        validate(root.path(), &consumers).unwrap();
        verify_wasm_runner("0.2.129", "wasm-bindgen-test-runner 0.2.129\n").unwrap();
        assert!(verify_wasm_runner("0.2.129", "wasm-bindgen-test-runner 0.2.127").is_err());
        let test = consumers[0].commands.last_mut().unwrap();
        test.test = None;
        assert!(validate(root.path(), &consumers).is_err());
        let test = consumers[0].commands.last_mut().unwrap();
        test.test = Some("timer".into());
        test.lanes.push(Lane::Native);
        assert!(validate(root.path(), &consumers).is_err());
    }
}
