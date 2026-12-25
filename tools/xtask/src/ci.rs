//! CI decisions derived from metadata rather than duplicated shell lists.
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use serde_json::{Value, json};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::Command;
use xtask_support::{capture, write};

#[derive(Subcommand)]
pub enum Task {
    /// Adapt the shared retention harness to the checked-out base interfaces.
    AdaptRetentionHarness {
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Compare process-isolated connected retention against matched baseline executables.
    SessionRetention {
        #[arg(long)]
        base_executable: PathBuf,
        #[arg(long)]
        head_executable: PathBuf,
        #[arg(long)]
        base_revision: String,
        #[arg(long)]
        head_revision: String,
        #[arg(long, default_value_t = 3)]
        repeats: usize,
        #[arg(long, default_value = ".retention-out")]
        out_dir: PathBuf,
    },
    /// Prove SDK and host-contract removals fail downstream compilation.
    CompatibilityControls {
        #[arg(long, value_enum)]
        lane: super::consumers::Lane,
        #[arg(long)]
        toolchain: String,
    },
    /// Check declared compatibility profiles and the approved immutable baseline.
    Compatibility {
        #[arg(long)]
        release: bool,
        #[arg(long, value_enum)]
        lane: super::consumers::Lane,
        #[arg(long)]
        toolchain: String,
        /// Delegate only preparing native/MSRV checkout consumers to their CI owner.
        #[arg(long, value_enum, default_value = "local")]
        preparing_consumers: super::compatibility::PreparingConsumers,
        /// Cargo build job limit for locally executed checkout consumers.
        #[arg(long)]
        checkout_build_jobs: Option<NonZeroUsize>,
        /// Skip the semver-checks phase. Native preparation runs only;
        /// rejected together with release qualification.
        #[arg(long)]
        skip_semver: bool,
        /// Zero-based index of this semver shard.
        #[arg(long)]
        semver_shard_index: Option<usize>,
        /// Total number of semver shards partitioning the eligible profiles.
        #[arg(long)]
        semver_shard_count: Option<NonZeroUsize>,
        /// Skip the frozen-consumers phase. Wasm preparation runs only;
        /// rejected together with release qualification.
        #[arg(long)]
        skip_consumers: bool,
        /// Zero-based index of this consumer shard.
        #[arg(long)]
        consumer_shard_index: Option<usize>,
        /// Total number of consumer shards partitioning the lane commands.
        #[arg(long)]
        consumer_shard_count: Option<NonZeroUsize>,
    },
    /// Verify the exact-head API host result after delegated preparing qualification.
    CompatibilityOwnerResult {
        #[arg(long, value_enum)]
        lane: super::consumers::Lane,
        #[arg(long)]
        toolchain: String,
        #[arg(long, value_enum, default_value = "local")]
        preparing_consumers: super::compatibility::PreparingConsumers,
    },
    /// Qualify existing consumers against packaged crates outside this checkout.
    PackageConsumers {
        #[arg(long, value_enum)]
        lane: super::consumers::Lane,
        #[arg(long)]
        toolchain: String,
    },
    /// Registered standalone API hosts and drift detection.
    Consumers {
        #[command(subcommand)]
        task: super::consumers::Task,
    },
    /// Additional first-party workflow tasks, including release preflight and reports.
    Workflow {
        #[command(subcommand)]
        task: super::workflow::Task,
    },
    /// Run both protobuf serde representations, keeping the first failure.
    TestWaprotoFeatures,
    /// Run combined compatible features for each package, keeping the first failure.
    TestFeaturePackages { packages: Vec<String> },
    /// Check each feature of every package independently, keeping the first failure.
    CheckFeaturePackages { packages: Vec<String> },
    /// Publishable workspace crates as a JSON array.
    FeatureMatrixCrates {
        #[arg(long)]
        github_output: bool,
    },
    /// Mutually compatible native test features, comma separated.
    TestFeatures { package: String },
    /// Preserve a nextest JUnit report and return the test process's exit status.
    NextestTimed {
        label: String,
        #[arg(last = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Verify sealed parcel contracts (inventory, fixture hashes, test
    /// floor, declared ignores); `--seal` rewrites the mechanical parts.
    SealedContracts {
        #[arg(long)]
        seal: bool,
    },
    /// Verify the 800-line file-size ratchet; `--update` only shrinks
    /// the baseline in `tools/xtask/file-size-baseline.json`.
    FileSize {
        #[arg(long)]
        update: bool,
    },
    /// Check/write workflow literals from the canonical Bartender image pin.
    SyncBartenderImage {
        #[arg(long, conflicts_with = "write")]
        check: bool,
        #[arg(long)]
        write: bool,
    },
    /// Measure the release binary using Cargo, strip, size, bloat and llvm-lines.
    MeasureBinarySize {
        #[arg(long, default_value = ".size-out")]
        out_dir: PathBuf,
        #[arg(long)]
        skip_build: bool,
        /// Measure the linked binary and dependency count without bloat/llvm-lines.
        #[arg(long)]
        gate_only: bool,
        /// Reviewed PR head, distinct from a locally reconstructed merge commit.
        #[arg(long)]
        event_head: Option<String>,
    },
    /// Write the size gate and report; budget failure stays in gate.txt for the workflow.
    BinarySizeReport {
        #[arg(long)]
        head: PathBuf,
        #[arg(long)]
        base: Option<PathBuf>,
        #[arg(long, default_value = ".")]
        out_dir: PathBuf,
    },
}
fn metadata(root: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(
        &capture(
            Command::new("cargo")
                .args(["metadata", "--no-deps", "--format-version", "1"])
                .current_dir(root),
        )?
        .stdout,
    )?)
}
fn github_output(key: &str, value: &str) -> Result<()> {
    use std::io::Write;
    ensure!(!value.contains(['\r', '\n']), "multiline Actions output");
    let path = std::env::var_os("GITHUB_OUTPUT").context("GITHUB_OUTPUT must be set")?;
    writeln!(
        std::fs::OpenOptions::new().append(true).open(path)?,
        "{key}={value}"
    )?;
    Ok(())
}
fn feature_names(meta: &Value, package: &str) -> Result<String> {
    let package = meta["packages"]
        .as_array()
        .context("packages")?
        .iter()
        .find(|p| p["name"] == package)
        .context("unknown package")?;
    let mut features = package["features"]
        .as_object()
        .context("features")?
        .keys()
        .filter(|s| {
            !s.starts_with("danger-skip-")
                && !matches!(
                    s.as_str(),
                    "default" | "dhat-heap" | "js" | "getrandom" | "tracing-pii"
                )
        })
        .cloned()
        .collect::<Vec<_>>();
    features.sort();
    Ok(features.join(","))
}
fn sync_bartender(root: &Path, update: bool) -> Result<()> {
    let image = std::fs::read_to_string(root.join(".github/bartender-image.txt"))?;
    let image = image.trim();
    let valid =
        regex::Regex::new(r"^ghcr\.io/whiskeysockets-devtools/bartender@sha256:[0-9a-f]{64}$")?;
    ensure!(valid.is_match(image), "invalid canonical Bartender image");
    let pattern = regex::Regex::new(
        r#"(?m)^(\s*image:\s+)(["']?)(ghcr\.io/whiskeysockets-devtools/bartender[^\s"']*)(["']?)([ \t]*)$"#,
    )?;
    let mut changes = Vec::new();
    for name in ["codspeed.yml", "copilot-setup-steps.yml", "e2e.yml"] {
        let path = root.join(".github/workflows").join(name);
        let text = std::fs::read_to_string(&path)?;
        let matches = pattern.captures_iter(&text).collect::<Vec<_>>();
        ensure!(matches.len() == 1, "{name}: expected exactly one image pin");
        let found = &matches[0];
        ensure!(found[2] == found[4], "{name}: mismatched image quotes");
        if !update {
            ensure!(
                &found[3] == image,
                "{name}: image drift; run cargo xt ci sync-bartender-image --write"
            );
        }
        let text = pattern
            .replace(&text, |c: &regex::Captures<'_>| {
                format!("{}{}{image}{}{}", &c[1], &c[2], &c[2], &c[5])
            })
            .into_owned();
        changes.push((path, text));
    }
    if update {
        for (path, text) in changes {
            write(&path, text.as_bytes())?;
        }
    }
    println!("Bartender image pins are synchronized (3 references).");
    Ok(())
}
fn timed(root: &Path, label: &str, args: &[String]) -> Result<u8> {
    let dir = PathBuf::from(
        std::env::var_os("TEST_TIMINGS_DIR").context("TEST_TIMINGS_DIR must be set")?,
    );
    let profile = std::env::var("NEXTEST_PROFILE").context("NEXTEST_PROFILE must be set")?;
    timed_report(root, &dir, &profile, label, || {
        Ok(Command::new("cargo")
            .args(["nextest", "run"])
            .args(args)
            .current_dir(root)
            .status()?)
    })
}
fn timed_report(
    root: &Path,
    directory: &Path,
    profile: &str,
    label: &str,
    execute: impl FnOnce() -> Result<std::process::ExitStatus>,
) -> Result<u8> {
    for name in [label, profile] {
        ensure!(
            !name.is_empty() && Path::new(name).file_name().and_then(|s| s.to_str()) == Some(name),
            "invalid report label/profile"
        );
    }
    let report = root.join(format!("target/nextest/{profile}/junit.xml"));
    std::fs::create_dir_all(directory)?;
    if report.exists() {
        std::fs::remove_file(&report)?;
    }
    let status = execute()?;
    if report.is_file() {
        std::fs::copy(&report, directory.join(format!("{label}.xml")))?;
        std::fs::remove_file(report)?;
    }
    Ok(xtask_support::exit_code(status))
}

pub fn run(root: &Path, task: Task) -> Result<u8> {
    match task {
        Task::AdaptRetentionHarness { root: target } => {
            super::retention_harness::run(target.as_deref().unwrap_or(root))?
        }
        Task::SessionRetention {
            base_executable,
            head_executable,
            base_revision,
            head_revision,
            repeats,
            out_dir,
        } => {
            super::session_retention::run(
                root,
                super::session_retention::Options {
                    base_executable,
                    head_executable,
                    base_revision,
                    head_revision,
                    repeats,
                    out_dir,
                },
            )?;
        }
        Task::Consumers { task } => return super::consumers::run(root, task, None, None),
        Task::CompatibilityControls { lane, toolchain } => {
            super::compatibility::controls(root, lane, &toolchain)?;
            return Ok(0);
        }
        Task::Compatibility {
            release,
            lane,
            toolchain,
            preparing_consumers,
            checkout_build_jobs,
            skip_semver,
            semver_shard_index,
            semver_shard_count,
            skip_consumers,
            consumer_shard_index,
            consumer_shard_count,
        } => {
            let phases = super::compatibility::CompatibilityPhases {
                semver: super::compatibility::SemverPhase::from_parts(
                    skip_semver,
                    semver_shard_index,
                    semver_shard_count,
                )?,
                consumers: super::compatibility::ConsumersPhase::from_parts(
                    skip_consumers,
                    consumer_shard_index,
                    consumer_shard_count,
                )?,
            };
            return super::compatibility::run(
                root,
                release,
                lane,
                &toolchain,
                preparing_consumers,
                checkout_build_jobs,
                phases,
            );
        }
        Task::PackageConsumers { lane, toolchain } => {
            return super::package_consumers::run(root, lane, &toolchain);
        }
        Task::CompatibilityOwnerResult {
            lane,
            toolchain,
            preparing_consumers,
        } => {
            super::compatibility::verify_preparing_consumers(
                root,
                lane,
                &toolchain,
                preparing_consumers,
            )?;
            return Ok(0);
        }
        Task::Workflow { task } => super::workflow::run_task(root, task)?,
        Task::TestWaprotoFeatures => {
            let mut status = 0;
            for feature in ["serde-enum-repr", "serde-snake-case"] {
                let rc = timed(
                    root,
                    feature,
                    &[
                        "-p".into(),
                        "waproto".into(),
                        "--features".into(),
                        feature.into(),
                    ],
                )?;
                if status == 0 {
                    status = rc;
                }
            }
            return Ok(status);
        }
        Task::TestFeaturePackages { packages } => {
            ensure!(!packages.is_empty(), "at least one package is required");
            let meta = metadata(root)?;
            let mut status = 0;
            for package in packages {
                let features = feature_names(&meta, &package)?;
                let rc = timed(
                    root,
                    &package,
                    &[
                        "-p".into(),
                        package.clone(),
                        "--features".into(),
                        features,
                        "--lib".into(),
                        "--tests".into(),
                    ],
                )?;
                if status == 0 {
                    status = rc;
                }
            }
            return Ok(status);
        }
        Task::CheckFeaturePackages { packages } => {
            ensure!(!packages.is_empty(), "at least one package is required");
            let mut status = 0;
            for package in packages {
                println!("::group::Feature check ({package})");
                let result = Command::new("cargo")
                    .args([
                        "hack",
                        "check",
                        "--each-feature",
                        "--no-dev-deps",
                        "-p",
                        &package,
                    ])
                    .current_dir(root)
                    .status();
                println!("::endgroup::");
                let rc = xtask_support::exit_code(result?);
                if status == 0 {
                    status = rc;
                }
            }
            return Ok(status);
        }
        Task::FeatureMatrixCrates {
            github_output: output,
        } => {
            let meta = metadata(root)?;
            let mut names = meta["packages"]
                .as_array()
                .context("packages")?
                .iter()
                .filter(|p| p["publish"] != json!([]))
                .map(|p| {
                    p["name"]
                        .as_str()
                        .context("package name")
                        .map(str::to_owned)
                })
                .collect::<Result<Vec<_>>>()?;
            names.sort();
            if output {
                // Each crate keeps its own cargo-hack invocation. These
                // shorter checks can share a runner and its artifact cache.
                let (short, separate): (Vec<_>, Vec<_>) = names.into_iter().partition(|name| {
                    matches!(
                        name.as_str(),
                        "wacore-appstate"
                            | "wacore-binary"
                            | "wacore-derive"
                            | "wacore-libsignal"
                            | "wacore-noise"
                    )
                });
                let mut shards: Vec<_> = separate
                    .into_iter()
                    .map(|name| json!({ "name": name, "crates": [&name] }))
                    .collect();
                if !short.is_empty() {
                    shards.push(json!({ "name": "wacore support", "crates": short }));
                }
                github_output("shards", &serde_json::to_string(&shards)?)?;
            } else {
                println!("{}", serde_json::to_string(&names)?);
            }
        }
        Task::TestFeatures { package } => {
            println!("{}", feature_names(&metadata(root)?, &package)?)
        }
        Task::NextestTimed { label, args } => return timed(root, &label, &args),
        Task::SealedContracts { seal } => super::contracts::run(root, seal)?,
        Task::FileSize { update } => super::file_size::run(root, update)?,
        Task::SyncBartenderImage { write, .. } => sync_bartender(root, write)?,
        Task::MeasureBinarySize {
            out_dir,
            skip_build,
            gate_only,
            event_head,
        } => super::size::measure(root, &out_dir, skip_build, gate_only, event_head.as_deref())?,
        Task::BinarySizeReport {
            head,
            base,
            out_dir,
        } => super::size::report(
            &head,
            base.or_else(|| {
                std::env::var_os("BASE_DIR")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .as_deref(),
            &out_dir,
        )?,
    }
    Ok(0)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plugins_declare_the_workspace_license_for_downstream_audits() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let meta = metadata(&root).unwrap();
        let packages = meta["packages"].as_array().unwrap();
        let sdk = packages
            .iter()
            .find(|p| p["name"] == "whatsapp-rust")
            .unwrap();
        let license = sdk["license"].as_str().unwrap();
        let plugins_dir = Path::new(meta["workspace_root"].as_str().unwrap()).join("plugins");
        let plugins: Vec<_> = packages
            .iter()
            .filter(|p| Path::new(p["manifest_path"].as_str().unwrap()).starts_with(&plugins_dir))
            .collect();
        assert!(!plugins.is_empty());
        for plugin in plugins {
            // publish = false does not exempt a dependency from downstream license audits.
            assert_eq!(plugin["license"], license, "{}", plugin["name"]);
        }
    }

    #[test]
    fn security_and_backend_features_cannot_join_the_native_suite() {
        let meta = json!({"packages":[{"name":"sample","features":{"default":[],"danger-skip-cert":[],"tracing":[],"tracing-pii":[],"js":[],"alpha":[]}}]});
        assert_eq!(feature_names(&meta, "sample").unwrap(), "alpha,tracing");
        assert!(feature_names(&meta, "missing").is_err());
    }
    #[cfg(unix)]
    #[test]
    fn failing_tests_keep_their_report_but_build_failures_cannot_reuse_stale_xml() {
        use std::os::unix::process::ExitStatusExt;
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("timings");
        let source = root.path().join("target/nextest/ci/junit.xml");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, b"stale").unwrap();
        let status = timed_report(root.path(), &destination, "ci", "failed-test", || {
            assert!(!source.exists());
            std::fs::write(&source, b"fresh failure")?;
            Ok(std::process::ExitStatus::from_raw(7 << 8))
        })
        .unwrap();
        assert_eq!(status, 7);
        assert_eq!(
            std::fs::read(destination.join("failed-test.xml")).unwrap(),
            b"fresh failure"
        );
        std::fs::write(&source, b"stale restored target").unwrap();
        let status = timed_report(root.path(), &destination, "ci", "failed-build", || {
            Ok(std::process::ExitStatus::from_raw(1 << 8))
        })
        .unwrap();
        assert_eq!(status, 1);
        assert!(!source.exists());
        assert!(!destination.join("failed-build.xml").exists());
    }
}
