//! Optional reference build. Never download sources or change a checkout.
use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rustc-check-cfg=cfg(smpl_reference)");
    println!("cargo:rerun-if-env-changed=MLOW_REFERENCE_DIR");
    let Some(path) = env::var_os("MLOW_REFERENCE_DIR") else {
        return;
    };
    let root = PathBuf::from(path)
        .canonicalize()
        .expect("reference directory");
    // Bindings below match this revision only. Build from a clean checkout.
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .expect("git");
        assert!(out.status.success(), "reference checkout required");
        String::from_utf8(out.stdout).expect("git output")
    };
    assert_eq!(
        git(&["rev-parse", "HEAD"]).trim(),
        "93e91a74c0a2af610d8313a85e2c811081a73f93"
    );
    assert!(
        git(&[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignored"
        ])
        .is_empty(),
        "use a clean reference checkout"
    );
    println!("cargo:rerun-if-changed={}", root.display());
    println!("cargo:rerun-if-changed=sources.txt");
    println!("cargo:rerun-if-changed=symbols.txt");
    let mut build = cc::Build::new();
    build.files(
        include_str!("sources.txt")
            .lines()
            .map(|file| root.join(file)),
    );
    for dir in [
        "",
        "celt",
        "smpl",
        "silk",
        "include",
        "smpl/pffft",
        "silk/float",
    ] {
        build.include(root.join(dir));
    }
    // Keep shared entropy and SILK symbols separate from ordinary libopus.
    for name in include_str!("symbols.txt").lines() {
        build.define(name, Some(format!("swb_{name}").as_str()));
    }
    for flag in [
        "OPUS_BUILD",
        "ENABLE_SMPL",
        "VAR_ARRAYS",
        "HAVE_LRINTF",
        "SMPL_DISABLE_SIMD",
        "NDEBUG",
    ] {
        build.define(flag, None);
    }
    build
        .std("gnu11")
        .flag_if_supported("-fno-strict-aliasing")
        .flag_if_supported("-fwrapv")
        .warnings(false)
        .opt_level(2)
        .compile("smpl_reference");
    println!("cargo:rustc-cfg=smpl_reference");
}
