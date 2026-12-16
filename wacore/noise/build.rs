fn main() {
    // libcrux-ml-kem 0.0.12 only exports its AVX2 module when built with
    // SIMD256. Mirror its x86-64 build switch separately from CPU detection.
    println!("cargo:rustc-check-cfg=cfg(libcrux_avx2)");
    println!("cargo:rerun-if-env-changed=LIBCRUX_DISABLE_SIMD256");
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64")
        && !matches!(
            std::env::var("LIBCRUX_DISABLE_SIMD256").as_deref(),
            Ok("1" | "y" | "Y")
        )
    {
        println!("cargo:rustc-cfg=libcrux_avx2");
    }
}
