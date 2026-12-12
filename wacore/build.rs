fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(wacore_packaged)");
    // Cargo adds the original manifest to package archives.
    if std::path::Path::new("Cargo.toml.orig").is_file() {
        println!("cargo::rustc-cfg=wacore_packaged");
    }
}
