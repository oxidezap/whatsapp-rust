//! First-party workflow logic. External programs remain argument-safe process calls.
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use xtask_support::{capture, run};

#[derive(Subcommand)]
pub enum Task {
    /// Bind successful qualification evidence to the caller's exact commit.
    QualificationSha,
    /// Read the installed libc version for the benchmark cache key.
    LibcVersion,
    /// Partition the complete Cargo client benchmark inventory without dropping new targets.
    CodspeedTargets {
        #[arg(long)]
        shard: usize,
        #[arg(long)]
        shards: usize,
    },
    /// Select connected retention measurements for changes to their inputs.
    ConnectedRetentionInputs,
    /// Wait for the local self-signed mock service used by E2E/bench jobs.
    WaitForMock,
    /// Reject direct native pool references outside the SQLite platform shim.
    GuardSqliteShim,
    /// Validate published package versions and emit version/tag outputs.
    ReleaseVersion,
    /// Create the requested release tag only if it is absent remotely.
    ReleaseTag,
    /// Preserve existing release notes, otherwise create the requested GitHub release.
    GithubRelease,
    /// Validate a main dispatch's compiler before it reaches rustup or the measurement process.
    SizeToolchain,
    /// Merge the event's frozen base into its exact head before size measurement.
    SizePrepare,
    /// Check for a validated main measurement before building the PR.
    SizeBaseline {
        #[arg(long, default_value = "base-out")]
        out_dir: PathBuf,
    },
    /// Query the live size-increase-ok label and emit the override value.
    SizeOverride,
    /// Update the existing sticky size report, or create it if absent.
    SizeComment {
        #[arg(long, default_value = "size-out/report.md")]
        report: PathBuf,
    },
    /// Enforce the previously written gate after reports have been published.
    SizeGate {
        #[arg(long, default_value = "size-out/gate.txt")]
        file: PathBuf,
    },
    /// Append a file to GITHUB_STEP_SUMMARY.
    AppendSummary { file: PathBuf },
    /// Install matching libc debug symbols with the benchmark CI's bounded retries/cache.
    InstallLibcDebug,
}
fn output(key: &str, value: &str) -> Result<()> {
    ensure!(!value.contains(['\r', '\n']), "multiline output");
    let path = std::env::var_os("GITHUB_OUTPUT").context("GITHUB_OUTPUT must be set")?;
    writeln!(
        std::fs::OpenOptions::new().append(true).open(path)?,
        "{key}={value}"
    )?;
    Ok(())
}
fn summary(bytes: &[u8]) -> Result<()> {
    let path =
        std::env::var_os("GITHUB_STEP_SUMMARY").context("GITHUB_STEP_SUMMARY must be set")?;
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)?
        .write_all(bytes)?;
    Ok(())
}
fn quiet(command: &mut Command) -> Result<bool> {
    Ok(command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?
        .success())
}
fn env(name: &str) -> Result<String> {
    std::env::var(name).with_context(|| format!("{name} must be set"))
}
fn prepare_size_comparison(root: &Path, base: &str, head: &str) -> Result<()> {
    for sha in [base, head] {
        ensure!(
            sha.len() == 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "size comparison requires full commit SHAs"
        );
    }
    let status = capture(
        Command::new("git")
            .current_dir(root)
            .args(["status", "--porcelain"]),
    )?;
    ensure!(
        status.stdout.is_empty(),
        "size comparison requires a clean checkout"
    );
    run(Command::new("git")
        .current_dir(root)
        .args(["checkout", "--detach", head]))?;
    // Never use the moving merge ref: it can include main commits absent from the baseline.
    run(Command::new("git").current_dir(root).args([
        "-c",
        "user.name=Size comparison",
        "-c",
        "user.email=size-comparison@users.noreply.github.com",
        "-c",
        "commit.gpgsign=false",
        "merge",
        "--no-edit",
        "--no-ff",
        base,
    ]))
}
fn version_valid(version: &str) -> bool {
    regex::Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$")
        .is_ok_and(|r| r.is_match(version))
}
fn size_toolchain<'a>(
    event: &str,
    requested: &'a str,
    default: &'a str,
) -> Result<(&'a str, bool)> {
    let selected = if event == "workflow_dispatch" && !requested.is_empty() {
        requested
    } else {
        default
    };
    ensure!(
        regex::Regex::new(r"\A([0-9]+\.[0-9]+\.[0-9]+|nightly-[0-9]{4}-(0[1-9]|1[0-2])-(0[1-9]|[12][0-9]|3[01]))\z")?
            .is_match(selected),
        "binary size toolchain must be an exact stable version or dated nightly"
    );
    Ok((selected, selected == default))
}
fn tag() -> Result<String> {
    let tag = env("RELEASE_TAG")?;
    ensure!(
        tag.strip_prefix('v').is_some_and(version_valid),
        "invalid release tag"
    );
    Ok(tag)
}
fn github(path: &str) -> Result<Value> {
    Ok(serde_json::from_slice(
        &capture(Command::new("gh").args(["api", path]))?.stdout,
    )?)
}
fn copy_debs(directory: &Path, cache: &Path) -> Result<()> {
    if !directory.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("libc6-dbg_") && n.ends_with(".deb"))
        {
            let _ = std::fs::copy(&path, cache.join(path.file_name().context("package name")?));
        }
    }
    Ok(())
}
fn install_libc_debug() -> Result<()> {
    let work = tempfile::NamedTempFile::new()?;
    std::fs::write(work.path(),b"Acquire::Retries \"3\";\nAcquire::http::Timeout \"20\";\nAcquire::https::Timeout \"20\";\nDPkg::Lock::Timeout \"60\";\nAPT::Keep-Downloaded-Packages \"true\";\n")?;
    run(Command::new("sudo")
        .args(["install", "-m", "644"])
        .arg(work.path())
        .arg("/etc/apt/apt.conf.d/99-ci-bounds"))?;
    let cache = PathBuf::from(env("HOME")?).join(".cache/libc6-dbg");
    std::fs::create_dir_all(&cache)?;
    let packages = std::fs::read_dir(&cache)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "deb"))
        .collect::<Vec<_>>();
    if !packages.is_empty() && quiet(Command::new("sudo").args(["dpkg", "-i"]).args(packages))? {
        return Ok(());
    }
    let version = env("LIBC6_VERSION")?;
    let pin = format!("libc6-dbg={version}");
    for attempt in 0..3 {
        let ready = attempt == 0
            || quiet(Command::new("sudo").args(["timeout", "180", "apt-get", "update", "-q"]))?;
        if ready
            && quiet(
                Command::new("sudo").args(["timeout", "120", "apt-get", "install", "-y", &pin]),
            )?
        {
            copy_debs(Path::new("/var/cache/apt/archives"), &cache)?;
            return Ok(());
        }
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(15));
        }
    }
    if quiet(Command::new("sudo").args([
        "timeout",
        "120",
        "apt-get",
        "install",
        "-y",
        "libc6-dbg",
    ]))? {
        println!("::warning::installed newer libc debug symbols; not cached");
    } else {
        println!("::warning::libc debug pre-install gave up; the benchmark runner installs them");
    }
    Ok(())
}
fn codspeed_targets(metadata: &Value, shard: usize, shards: usize) -> Result<String> {
    let package = metadata["packages"]
        .as_array()
        .context("Cargo metadata packages")?
        .iter()
        .find(|package| package["name"] == "whatsapp-rust")
        .context("client package missing from Cargo metadata")?;
    let mut names = package["targets"]
        .as_array()
        .context("Cargo metadata targets")?
        .iter()
        .filter(|target| {
            target["kind"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|kind| kind == "bench"))
        })
        .map(|target| target["name"].as_str().context("benchmark target name"))
        .collect::<Result<Vec<_>>>()?;
    names.sort_unstable();
    ensure!(
        shards > 0 && shards <= names.len() && shard < shards,
        "invalid benchmark shard"
    );
    ensure!(
        names.windows(2).all(|pair| pair[0] != pair[1]),
        "duplicate benchmark target"
    );
    // Outputs become shell words in both the build and measurement steps.
    ensure!(
        names.iter().all(|name| !name.is_empty()
            && !name.starts_with('-')
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))),
        "unsafe benchmark target name"
    );
    Ok(names
        .into_iter()
        .skip(shard)
        .step_by(shards)
        .map(|name| format!("--bench {name}"))
        .collect::<Vec<_>>()
        .join(" "))
}

fn connected_retention_inputs(root: &Path, base: &str, head: &str) -> Result<&'static str> {
    for sha in [base, head] {
        ensure!(
            sha.len() == 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "connected retention requires full commit SHAs"
        );
    }
    let status = Command::new("git")
        .current_dir(root)
        .args([
            "diff",
            "--quiet",
            "--no-ext-diff",
            "--no-renames",
            base,
            head,
            "--",
            ".",
            ":(exclude,literal).github/workflows/main.yml",
            ":(exclude,literal).github/workflows/wasm.yml",
            ":(exclude,literal).github/workflows/e2e.yml",
        ])
        .status()?;
    match status.code() {
        Some(0) => Ok("false"),
        Some(1) => Ok("true"),
        _ => anyhow::bail!("could not compare connected retention inputs: {status}"),
    }
}

pub fn run_task(root: &Path, task: Task) -> Result<()> {
    match task {
        Task::ConnectedRetentionInputs => {
            let base = env("BASE_REVISION")?;
            let head = env("HEAD_REVISION")?;
            let measure = connected_retention_inputs(root, &base, &head)?;
            println!("Connected retention measurement needed: {measure}");
            output("measure", measure)?;
        }
        Task::QualificationSha => {
            let expected = env("EXPECTED_SHA")?;
            let actual = String::from_utf8(
                capture(
                    Command::new("git")
                        .args(["rev-parse", "HEAD"])
                        .current_dir(root),
                )?
                .stdout,
            )?;
            ensure!(
                actual.trim() == expected,
                "qualification checkout does not match requested SHA"
            );
            summary(format!("Qualified commit: `{expected}`\n").as_bytes())?;
        }
        Task::LibcVersion => {
            let v = String::from_utf8(
                capture(Command::new("dpkg-query").args(["-W", "-f=${Version}", "libc6"]))?.stdout,
            )?;
            output("version", v.trim())?;
        }
        Task::CodspeedTargets { shard, shards } => {
            let metadata: Value = serde_json::from_slice(
                &capture(Command::new("cargo").current_dir(root).args([
                    "metadata",
                    "--locked",
                    "--no-deps",
                    "--format-version",
                    "1",
                ]))?
                .stdout,
            )?;
            let args = codspeed_targets(&metadata, shard, shards)?;
            println!("Client benchmark shard {shard}/{shards}: {args}");
            output("args", &args)?;
        }
        Task::WaitForMock => {
            for _ in 0..30 {
                if quiet(Command::new("curl").args(["-sk", "https://localhost:8080/"]))? {
                    println!("Mock server is ready");
                    return Ok(());
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            anyhow::bail!("Mock server failed to become ready");
        }
        Task::GuardSqliteShim => {
            let base = root.join("storages/sqlite-storage/src");
            let mut dirs = vec![base.clone()];
            let re = regex::Regex::new(
                r"tokio::task::spawn_blocking|r2d2::Pool|^\s*use .*tokio::task|^\s*use .*r2d2::\{[^}]*Pool",
            )?;
            let mut violations = Vec::new();
            while let Some(dir) = dirs.pop() {
                for entry in std::fs::read_dir(dir)? {
                    let path = entry?.path();
                    if path.is_dir() {
                        dirs.push(path);
                    } else if path.extension().is_some_and(|e| e == "rs")
                        && path != base.join("pool.rs")
                    {
                        for (i, line) in std::fs::read_to_string(&path)?.lines().enumerate() {
                            if re.is_match(line) {
                                violations.push(format!("{}:{}: {line}", path.display(), i + 1));
                            }
                        }
                    }
                }
            }
            ensure!(
                violations.is_empty(),
                "use crate::pool instead of direct native pool APIs:\n{}",
                violations.join("\n")
            );
        }
        Task::ReleaseVersion => {
            let version = super::package_consumers::release_version(root)?.to_string();
            ensure!(
                version_valid(&version),
                "refusing release: expected MAJOR.MINOR.PATCH[-prerelease], no build metadata"
            );
            output("version", &version)?;
            output("tag", &format!("v{version}"))?;
        }
        Task::ReleaseTag => {
            let tag = tag()?;
            if !quiet(
                Command::new("git")
                    .args([
                        "ls-remote",
                        "--exit-code",
                        "--tags",
                        "origin",
                        &format!("refs/tags/{tag}"),
                    ])
                    .current_dir(root),
            )? {
                run(Command::new("git").args(["tag", &tag]).current_dir(root))?;
                run(Command::new("git")
                    .args(["push", "origin", &tag])
                    .current_dir(root))?;
            }
        }
        Task::GithubRelease => {
            let tag = tag()?;
            if !quiet(
                Command::new("gh")
                    .args(["release", "view", &tag])
                    .current_dir(root),
            )? {
                let mut c = Command::new("gh");
                c.args(["release", "create", &tag, "--title", &tag, "--latest"])
                    .current_dir(root);
                c.arg("--generate-notes");
                run(&mut c)?;
            }
        }
        Task::SizeToolchain => {
            let requested = std::env::var("REQUESTED_TOOLCHAIN").unwrap_or_default();
            let default = env("DEFAULT_SIZE_TOOLCHAIN")?;
            let (selected, publish) =
                size_toolchain(&env("GITHUB_EVENT_NAME")?, &requested, &default)?;
            output("toolchain", selected)?;
            output("publish", if publish { "true" } else { "false" })?;
        }
        Task::SizePrepare => {
            prepare_size_comparison(root, &env("BASE_SHA")?, &env("HEAD_SHA")?)?;
        }
        Task::SizeBaseline { out_dir } => {
            let repo = env("GITHUB_REPOSITORY")?;
            let rustc = capture(Command::new("rustc").arg("--version").current_dir(root))?;
            let baseline = super::size_baseline::download(
                std::str::from_utf8(&rustc.stdout)?.trim(),
                &root.join(&out_dir),
                &repo,
                &env("BASE_SHA")?,
                |args| Ok(capture(Command::new("gh").args(args).current_dir(root))?.stdout),
                |id, out| {
                    let archive = tempfile::NamedTempFile::new_in(out)?;
                    let bytes = capture(Command::new("gh").args([
                        "api",
                        "--allow-escape-sequences",
                        &format!("repos/{repo}/actions/artifacts/{id}/zip"),
                    ]))?
                    .stdout;
                    std::fs::write(archive.path(), bytes)?;
                    // Read only fixed members, never artifact-controlled extraction paths.
                    for name in ["size-meta.json", "size-metrics.json"] {
                        let bytes = capture(
                            Command::new("unzip")
                                .arg("-p")
                                .arg(archive.path())
                                .arg(name),
                        )?
                        .stdout;
                        std::fs::write(out.join(name), bytes)?;
                    }
                    Ok(())
                },
            );
            match baseline {
                Ok(()) => output("available", "true")?,
                Err(error) => {
                    eprintln!("Measuring the PR base locally. {error:#}");
                    output("available", "false")?;
                }
            }
        }
        Task::SizeOverride => {
            let value = github(&format!(
                "repos/{}/issues/{}/labels",
                env("GITHUB_REPOSITORY")?,
                env("PR_NUMBER")?
            ))?;
            let allow = value
                .as_array()
                .context("labels")?
                .iter()
                .any(|v| v["name"] == "size-increase-ok");
            output("allow", if allow { "true" } else { "false" })?;
        }
        Task::SizeComment { report } => {
            let repo = env("GITHUB_REPOSITORY")?;
            let number = env("PR_NUMBER")?;
            let comments: Value = serde_json::from_slice(
                &capture(Command::new("gh").args([
                    "api",
                    "--paginate",
                    "--slurp",
                    &format!("repos/{repo}/issues/{number}/comments"),
                ]))?
                .stdout,
            )?;
            let id = comments
                .as_array()
                .context("comments")?
                .iter()
                .flat_map(|page| page.as_array().into_iter().flatten())
                .find(|c| {
                    c["body"]
                        .as_str()
                        .is_some_and(|s| s.starts_with("<!-- binary-size-report -->"))
                })
                .and_then(|c| c["id"].as_u64());
            let (method, path) = if let Some(id) = id {
                ("PATCH", format!("repos/{repo}/issues/comments/{id}"))
            } else {
                ("POST", format!("repos/{repo}/issues/{number}/comments"))
            };
            run(Command::new("gh")
                .args(["api", "-X", method, &path, "-F"])
                .arg(format!("body=@{}", report.display())))?;
        }
        Task::SizeGate { file } => {
            let text = std::fs::read_to_string(file)?;
            let status = text.lines().next().context("empty size gate")?;
            ensure!(
                matches!(status, "PASS" | "FAIL" | "OVERRIDDEN"),
                "unknown gate status"
            );
            ensure!(
                status != "FAIL",
                "binary size budget exceeded; see the report"
            );
            println!("Gate status: {status}");
        }
        Task::AppendSummary { file } => summary(&std::fs::read(file)?)?,
        Task::InstallLibcDebug => install_libc_debug()?,
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    fn benchmark_metadata(names: &[String]) -> Value {
        serde_json::json!({"packages": [
            {"name": "other", "targets": [{"name": "foreign", "kind": ["bench"]}]},
            {"name": "whatsapp-rust", "targets": names.iter()
                .map(|name| serde_json::json!({"name": name, "kind": ["bench"]}))
                .chain([serde_json::json!({"name": "library", "kind": ["lib"]})])
                .collect::<Vec<_>>()}
        ]})
    }

    #[test]
    fn benchmark_shards_cover_every_target_once_including_new_targets() {
        for count in 1..=17 {
            let names = (0..count)
                .map(|index| format!("bench_{index:02}"))
                .collect::<Vec<_>>();
            let mut shuffled = names.clone();
            shuffled.reverse();
            for shards in 1..=count {
                let mut selected = Vec::new();
                for shard in 0..shards {
                    let args =
                        codspeed_targets(&benchmark_metadata(&shuffled), shard, shards).unwrap();
                    let words = args.split_whitespace().collect::<Vec<_>>();
                    assert!(!words.is_empty());
                    let (pairs, remainder) = words.as_chunks::<2>();
                    assert!(remainder.is_empty());
                    for pair in pairs {
                        assert_eq!(pair[0], "--bench");
                        selected.push(pair[1].to_owned());
                    }
                    assert_eq!(
                        args,
                        codspeed_targets(&benchmark_metadata(&names), shard, shards).unwrap()
                    );
                }
                selected.sort();
                assert_eq!(selected, names, "count={count}, shards={shards}");
            }
        }
    }

    #[test]
    fn benchmark_shards_reject_incomplete_or_unsafe_inventories() {
        let valid = benchmark_metadata(&["bench".into()]);
        for (shard, shards) in [(0, 0), (1, 1), (0, 2)] {
            assert!(codspeed_targets(&valid, shard, shards).is_err());
        }
        for names in [
            vec![],
            vec!["same", "same"],
            vec![""],
            vec!["space name"],
            vec!["$(id)"],
            vec!["--help"],
            vec!["line\nbreak"],
        ] {
            let names = names.into_iter().map(String::from).collect::<Vec<_>>();
            assert!(codspeed_targets(&benchmark_metadata(&names), 0, 1).is_err());
        }
        assert!(codspeed_targets(&serde_json::json!({"packages": []}), 0, 1).is_err());
    }
    fn git(root: &Path, args: &[&str]) -> String {
        String::from_utf8(
            capture(Command::new("git").current_dir(root).args(args))
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_owned()
    }

    fn test_repository() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]);
        git(root, &["config", "user.name", "Test"]);
        git(root, &["config", "user.email", "test@example.invalid"]);
        git(root, &["config", "commit.gpgsign", "false"]);
        std::fs::write(root.join("shared"), "common\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "common"]);
        git(root, &["branch", "pr"]);
        dir
    }

    #[test]
    fn connected_retention_keeps_non_excluded_changes_and_rejects_missing_revisions() {
        let dir = test_repository();
        let root = dir.path();
        let base = git(root, &["rev-parse", "HEAD"]);
        std::fs::create_dir_all(root.join(".github/workflows")).unwrap();
        for workflow in ["main", "wasm", "e2e"] {
            std::fs::write(
                root.join(format!(".github/workflows/{workflow}.yml")),
                "name: fixture\n",
            )
            .unwrap();
        }
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "unrelated workflows"]);
        let excluded = git(root, &["rev-parse", "HEAD"]);
        assert_eq!(
            connected_retention_inputs(root, &base, &excluded).unwrap(),
            "false"
        );

        std::fs::write(
            root.join(".github/workflows/codspeed.yml"),
            "name: performance\n",
        )
        .unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "change CodSpeed"]);
        let codspeed = git(root, &["rev-parse", "HEAD"]);
        assert_eq!(
            connected_retention_inputs(root, &excluded, &codspeed).unwrap(),
            "true"
        );

        git(root, &["mv", "-f", "shared", ".github/workflows/main.yml"]);
        git(root, &["commit", "-qm", "rename into excluded workflow"]);
        let renamed = git(root, &["rev-parse", "HEAD"]);
        assert_eq!(
            connected_retention_inputs(root, &codspeed, &renamed).unwrap(),
            "true"
        );

        std::fs::write(root.join("Cargo.toml"), "# manifest change\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "change build inputs"]);
        let source = git(root, &["rev-parse", "HEAD"]);
        assert_eq!(
            connected_retention_inputs(root, &renamed, &source).unwrap(),
            "true"
        );
        assert!(connected_retention_inputs(root, &"0".repeat(40), &source).is_err());
    }

    #[test]
    fn size_comparison_includes_frozen_base_but_excludes_later_main_commits() {
        let dir = test_repository();
        let root = dir.path();
        std::fs::write(root.join("base-only"), "base\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "frozen base"]);
        let base = git(root, &["rev-parse", "HEAD"]);
        std::fs::write(root.join("later-main"), "unrelated\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "later main"]);
        git(root, &["switch", "-q", "pr"]);
        std::fs::write(root.join("head-only"), "head\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "PR change"]);
        let head = git(root, &["rev-parse", "HEAD"]);
        assert!(!root.join("base-only").exists());
        git(root, &["switch", "-q", "main"]);
        git(root, &["merge", "--no-edit", "--no-ff", &head]);
        assert!(root.join("later-main").exists());
        prepare_size_comparison(root, &base, &base).unwrap();
        assert_eq!(git(root, &["rev-parse", "HEAD"]), base);
        assert!(!root.join("head-only").exists());
        assert!(!root.join("later-main").exists());
        prepare_size_comparison(root, &base, &head).unwrap();
        assert_eq!(git(root, &["show", "HEAD:base-only"]), "base");
        assert_eq!(git(root, &["show", "HEAD:head-only"]), "head");
        assert!(!root.join("later-main").exists());
        assert_eq!(git(root, &["status", "--porcelain"]), "");
    }

    #[test]
    fn size_comparison_preserves_a_current_head_and_refuses_dirty_checkouts() {
        let dir = test_repository();
        let root = dir.path();
        let base = git(root, &["rev-parse", "HEAD"]);
        std::fs::write(root.join("head-only"), "head\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "PR change"]);
        let head = git(root, &["rev-parse", "HEAD"]);
        std::fs::write(root.join("uncommitted"), "dirty\n").unwrap();
        assert!(prepare_size_comparison(root, &base, &head).is_err());
        std::fs::remove_file(root.join("uncommitted")).unwrap();
        prepare_size_comparison(root, &base, &head).unwrap();
        assert_eq!(git(root, &["rev-parse", "HEAD"]), head);
    }

    #[test]
    fn size_comparison_refuses_conflicts_and_invalid_heads() {
        let dir = test_repository();
        let root = dir.path();
        std::fs::write(root.join("shared"), "base\n").unwrap();
        git(root, &["commit", "-qam", "base change"]);
        let base = git(root, &["rev-parse", "HEAD"]);
        git(root, &["switch", "-q", "pr"]);
        std::fs::write(root.join("shared"), "head\n").unwrap();
        git(root, &["commit", "-qam", "head change"]);
        let head = git(root, &["rev-parse", "HEAD"]);
        assert!(prepare_size_comparison(root, &base, &"0".repeat(40)).is_err());
        assert_eq!(git(root, &["rev-parse", "HEAD"]), head);
        assert!(prepare_size_comparison(root, "--help", &head).is_err());
        assert!(prepare_size_comparison(root, &base, &head).is_err());
        assert_eq!(git(root, &["status", "--porcelain"]), "UU shared");
    }

    #[test]
    fn size_compiler_override_is_dispatch_only_and_does_not_publish() {
        let default = include_str!("../../../rust-toolchain.toml")
            .lines()
            .find_map(|line| {
                line.strip_prefix("channel = \"")?
                    .strip_suffix('"')
                    .map(str::to_string)
            })
            .expect("rust-toolchain.toml channel");
        let default = default.as_str();
        let alternate = "1.99.1";
        for event in ["push", "pull_request"] {
            assert_eq!(
                size_toolchain(event, alternate, default).unwrap(),
                (default, true)
            );
        }
        for requested in ["", default] {
            assert_eq!(
                size_toolchain("workflow_dispatch", requested, default).unwrap(),
                (default, true)
            );
        }
        assert_eq!(
            size_toolchain("workflow_dispatch", alternate, default).unwrap(),
            (alternate, false)
        );
        assert_eq!(
            size_toolchain("workflow_dispatch", "nightly-2026-06-16", default).unwrap(),
            ("nightly-2026-06-16", false)
        );
        let workflow = include_str!("../../../.github/workflows/binary-size.yml");
        assert!(workflow.contains(&format!("default: {default}")));
        assert!(workflow.contains("REQUESTED_TOOLCHAIN: ${{ inputs.toolchain }}"));
        assert!(workflow.contains("DEFAULT_SIZE_TOOLCHAIN: ${{ env.RUSTUP_TOOLCHAIN }}"));
        assert!(workflow.contains("RUSTUP_TOOLCHAIN: ${{ steps.compiler.outputs.toolchain }}"));
        assert!(workflow.contains("if: steps.compiler.outputs.publish == 'true'"));
    }
    #[test]
    fn size_compiler_input_cannot_supply_flags_paths_or_shell_syntax() {
        for requested in [
            "--help",
            "+nightly-2026-06-16",
            "nightly",
            "stable",
            "1.100",
            "1.100.0-beta",
            "1.100.0\n",
            "1.100.0;id",
            "../toolchain",
            "nightly-2026-06-16 --profile complete",
            "nightly-2026-06-16;id",
            "$(id)",
            "nightly-2026-06-16\nRUSTFLAGS=-O",
            "nightly-2026-06-16\r",
            "nightly-2026-00-16",
            "nightly-2026-06-00",
            "nightly-2026-13-16",
        ] {
            assert!(
                size_toolchain("workflow_dispatch", requested, "1.100.0").is_err(),
                "{requested:?}"
            );
        }
    }
    #[test]
    fn release_preflight_rejects_docker_tag_collisions() {
        assert!(version_valid("0.7.0"));
        assert!(version_valid("0.7.0-rc.1"));
        assert!(!version_valid("0.7.0+build.1"));
        assert!(!version_valid("--force"));
    }
}
