//! Install a pinned Forge release into `FORGE_HOME` for CI.
//!
//! `.github/actions/setup-forge` invokes this binary so platform
//! selection, download, checksum verification, extraction and
//! installation live in Rust with the other repository tooling instead
//! of in a workflow run block. Only `curl`, `tar` and a SHA-256 tool
//! run as subprocesses. The release also ships OpenSSH signatures over
//! `SHA256SUMS.txt`. This installer checks the sums file only, matching
//! the behavior it replaces.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use anyhow::{Context as _, anyhow, bail};
use std::env;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

type Result<T> = anyhow::Result<T>;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("forge-bootstrap: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let version = normalize_tag(&required_env("FORGE_VERSION")?)?;
    let forge_home = forge_home()?;
    let target = asset_target(env::consts::OS, env::consts::ARCH)?;
    reject_musl()?;
    let stage = stage_dir()?;
    let result = install(&version, target, &forge_home, &stage);
    let _ = fs::remove_dir_all(&stage);
    result?;
    append_lines(
        &required_env_path("GITHUB_ENV")?,
        &[
            format!("FORGE_HOME={}", forge_home.display()),
            format!("FORGE_VERSION={version}"),
        ],
    )?;
    append_lines(
        &required_env_path("GITHUB_PATH")?,
        &[format!("{}/bin", forge_home.display())],
    )?;
    println!(
        "forge-bootstrap: installed Forge {version} for {target} into {}",
        forge_home.display()
    );
    Ok(())
}

fn install(version: &str, target: &str, forge_home: &Path, stage: &Path) -> Result<()> {
    let asset = format!("forge-{version}-{target}.tar.gz");
    let base = format!("https://github.com/0xtlt/forge/releases/download/{version}");
    let sums_path = stage.join("SHA256SUMS.txt");
    download(&format!("{base}/SHA256SUMS.txt"), &sums_path)
        .with_context(|| format!("downloading {base}/SHA256SUMS.txt"))?;
    let archive = stage.join(&asset);
    download(&format!("{base}/{asset}"), &archive)
        .with_context(|| format!("downloading {base}/{asset}"))?;
    let sums = fs::read_to_string(&sums_path)
        .with_context(|| format!("reading {}", sums_path.display()))?;
    let expected = parse_sha256sums(&sums, &asset)
        .ok_or_else(|| anyhow!("SHA256SUMS.txt does not list {asset}"))?;
    let actual = sha256_of(&archive)?;
    if actual != expected {
        bail!("SHA-256 mismatch for {asset}: expected {expected}, got {actual}");
    }
    println!("forge-bootstrap: SHA-256 verified ({actual})");
    let unpacked = stage.join("unpacked");
    fs::create_dir(&unpacked).with_context(|| format!("creating {}", unpacked.display()))?;
    checked(
        Command::new("tar")
            .arg("-xzf")
            .arg(&archive)
            .arg("-C")
            .arg(&unpacked),
        "tar",
    )?;
    let exe_name = forge_exe_name(env::consts::OS);
    let forge_bin = unpacked.join("bin").join(exe_name);
    if !forge_bin.is_file() {
        bail!("Forge archive has no bin/{exe_name}");
    }
    if !find_plugin(&unpacked.join("backend"), plugin_file_name(env::consts::OS)) {
        bail!("Forge archive has no backend plugin");
    }
    let install_bin = forge_home.join("bin");
    let install_backend = forge_home.join("backend");
    fs::create_dir_all(&install_bin)?;
    fs::create_dir_all(&install_backend)?;
    copy_tree(&unpacked.join("backend"), &install_backend)?;
    let forge_bin = install_bin.join(exe_name);
    fs::copy(unpacked.join("bin").join(exe_name), &forge_bin)
        .context("installing the forge binary")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&forge_bin, fs::Permissions::from_mode(0o755))?;
    }
    let manifest = unpacked.join("manifest.json");
    if manifest.is_file() {
        fs::copy(&manifest, forge_home.join("manifest.json"))?;
    }
    let smoke = Command::new(&forge_bin)
        .arg("--forge-version")
        .env("FORGE_HOME", forge_home)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !smoke.success() {
        bail!("the forge binary in the archive does not run on this machine");
    }
    checked(
        Command::new(&forge_bin)
            .arg("setup")
            .env("FORGE_HOME", forge_home),
        "forge setup",
    )?;
    Ok(())
}

fn forge_exe_name(os: &str) -> &'static str {
    if os == "windows" {
        "forge.exe"
    } else {
        "forge"
    }
}

fn plugin_file_name(os: &str) -> &'static str {
    match os {
        "windows" => "librustc_codegen_forge.dll",
        "macos" => "librustc_codegen_forge.dylib",
        _ => "librustc_codegen_forge.so",
    }
}

fn asset_target(os: &str, arch: &str) -> Result<&'static str> {
    match (os, arch) {
        ("linux", "x86_64" | "amd64") => Ok("x86_64-unknown-linux-gnu"),
        ("linux", "aarch64" | "arm64") => Ok("aarch64-unknown-linux-gnu"),
        ("macos", "aarch64" | "arm64") => Ok("aarch64-apple-darwin"),
        ("windows", "x86_64" | "amd64") => Ok("x86_64-pc-windows-msvc"),
        _ => Err(anyhow!(
            "no prebuilt Forge for {os}-{arch}: build it from source (https://github.com/0xtlt/forge#quick-start)"
        )),
    }
}

fn normalize_tag(raw: &str) -> Result<String> {
    if matches!(raw, "latest" | "stable" | "nightly") {
        bail!("FORGE_VERSION must pin a release tag, got {raw}");
    }
    let tag = if raw.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("v{raw}")
    } else {
        raw.to_owned()
    };
    let valid = !tag.is_empty()
        && tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
        && !tag.starts_with('-')
        && !tag.starts_with('.');
    if valid {
        Ok(tag)
    } else {
        Err(anyhow!("not a release tag: {raw}"))
    }
}

fn parse_sha256sums(text: &str, asset: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let hash = fields.next()?;
        let name = fields.next()?.trim_start_matches('*');
        (name == asset).then(|| hash.to_lowercase())
    })
}

fn forge_home() -> Result<PathBuf> {
    if let Some(home) = env::var_os("FORGE_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(home));
    }
    let home = env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .ok_or_else(|| anyhow!("neither FORGE_HOME nor HOME is set"))?;
    Ok(PathBuf::from(home).join(".forge"))
}

fn stage_dir() -> Result<PathBuf> {
    let base = env::temp_dir();
    let pid = std::process::id();
    for n in 0_u32.. {
        let candidate = base.join(format!("forge-bootstrap-{pid}-{n}"));
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.into()),
        }
    }
    unreachable!("stage_dir loop is unbounded until create_dir succeeds or errors")
}

fn reject_musl() -> Result<()> {
    if env::consts::OS != "linux" {
        return Ok(());
    }
    let Ok(output) = Command::new("ldd").arg("--version").output() else {
        return Ok(());
    };
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    if text.to_lowercase().contains("musl") {
        bail!("the Forge Linux release needs glibc");
    }
    Ok(())
}

fn download(url: &str, dest: &Path) -> Result<()> {
    checked(
        Command::new("curl")
            .args([
                "-q",
                "--proto",
                "=https",
                "--tlsv1.2",
                "-fsSL",
                "--retry",
                "3",
                "--connect-timeout",
                "15",
                "--max-time",
                "300",
                "-o",
            ])
            .arg(dest)
            .arg(url),
        "curl",
    )
}

fn sha256_of(path: &Path) -> Result<String> {
    match Command::new("sha256sum").arg(path).output() {
        Ok(output) if output.status.success() => first_field(&output.stdout),
        Ok(output) => Err(anyhow!("sha256sum failed with {}", output.status)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let output = Command::new("shasum")
                .arg("-a")
                .arg("256")
                .arg(path)
                .output()?;
            if !output.status.success() {
                return Err(anyhow!("shasum failed with {}", output.status));
            }
            first_field(&output.stdout)
        }
        Err(err) => Err(err.into()),
    }
}

fn first_field(bytes: &[u8]) -> Result<String> {
    String::from_utf8_lossy(bytes)
        .split_whitespace()
        .next()
        .map(str::to_lowercase)
        .ok_or_else(|| anyhow!("checksum tool printed no hash"))
}

fn find_plugin(dir: &Path, file_name: &str) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if find_plugin(&entry.path(), file_name) {
                return true;
            }
        } else if kind.is_file() && entry.file_name() == file_name {
            return true;
        }
    }
    false
}

fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let to = dst.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &to)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &to)?;
        } else {
            bail!(
                "unsupported file type in Forge archive: {}",
                entry.path().display()
            );
        }
    }
    Ok(())
}

fn checked(cmd: &mut Command, what: &str) -> Result<()> {
    let status = cmd.status().with_context(|| format!("running {what}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(anyhow!("{what} failed with {status}"))
    }
}

fn append_lines(path: &Path, lines: &[String]) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    for line in lines {
        writeln!(file, "{line}")?;
    }
    Ok(())
}

fn required_env(name: &str) -> Result<String> {
    match env::var(name) {
        Ok(value) => Ok(value),
        Err(_) => Err(anyhow!("{name} is required")),
    }
}

fn required_env_path(name: &str) -> Result<PathBuf> {
    Ok(PathBuf::from(required_env(name)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_target_maps_every_prebuilt_platform() {
        assert_eq!(
            asset_target("linux", "x86_64").unwrap(),
            "x86_64-unknown-linux-gnu"
        );
        assert_eq!(
            asset_target("linux", "amd64").unwrap(),
            "x86_64-unknown-linux-gnu"
        );
        assert_eq!(
            asset_target("linux", "aarch64").unwrap(),
            "aarch64-unknown-linux-gnu"
        );
        assert_eq!(
            asset_target("macos", "aarch64").unwrap(),
            "aarch64-apple-darwin"
        );
        assert_eq!(
            asset_target("windows", "x86_64").unwrap(),
            "x86_64-pc-windows-msvc"
        );
        assert!(asset_target("linux", "riscv64").is_err());
        assert!(asset_target("windows", "aarch64").is_err());
        assert!(asset_target("macos", "x86_64").is_err());
    }

    #[test]
    fn platform_names_match_the_pinned_archives() {
        assert_eq!(forge_exe_name("windows"), "forge.exe");
        assert_eq!(forge_exe_name("linux"), "forge");
        assert_eq!(forge_exe_name("macos"), "forge");
        assert_eq!(plugin_file_name("windows"), "librustc_codegen_forge.dll");
        assert_eq!(plugin_file_name("linux"), "librustc_codegen_forge.so");
        assert_eq!(plugin_file_name("macos"), "librustc_codegen_forge.dylib");
    }

    #[test]
    fn parse_sha256sums_finds_asset_and_normalizes() {
        let text = "ABCDEF  forge-v0.2.1-x86_64-unknown-linux-gnu.tar.gz\n\
                    0123 *forge-v0.2.1-aarch64-apple-darwin.tar.gz\n";
        assert_eq!(
            parse_sha256sums(text, "forge-v0.2.1-x86_64-unknown-linux-gnu.tar.gz").unwrap(),
            "abcdef"
        );
        assert_eq!(
            parse_sha256sums(text, "forge-v0.2.1-aarch64-apple-darwin.tar.gz").unwrap(),
            "0123"
        );
        assert!(parse_sha256sums(text, "forge-v0.2.1-absent.tar.gz").is_none());
    }

    #[test]
    fn normalize_tag_requires_a_pinned_release() {
        assert_eq!(normalize_tag("0.2.1").unwrap(), "v0.2.1");
        assert_eq!(normalize_tag("v0.2.1").unwrap(), "v0.2.1");
        for bad in [
            "latest",
            "stable",
            "nightly",
            "",
            "../evil",
            "-x",
            "v0.2.1/extra",
        ] {
            assert!(normalize_tag(bad).is_err(), "{bad:?}");
        }
    }
}
