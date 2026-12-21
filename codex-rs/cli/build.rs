fn main() {
    println!("cargo:rerun-if-env-changed=CODEX_BUILD_TIMESTAMP");
    println!("cargo:rerun-if-env-changed=CODEX_JEMALLOC_LIBUNWIND_PREFIX");
    let suffix = std::env::var("CODEX_BUILD_TIMESTAMP")
        .unwrap_or_else(|_| "000000000000-000000000000".to_string());
    println!(
        "cargo:rustc-env=CODEX_BUILD_VERSION={}-{}",
        env!("CARGO_PKG_VERSION"),
        suffix
    );
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg=-ObjC");
    }
    if std::env::var_os("CARGO_FEATURE_JEMALLOC_PROFILING_LIBUNWIND").is_some() {
        let prefix = std::env::var("CODEX_JEMALLOC_LIBUNWIND_PREFIX")
            .expect("CODEX_JEMALLOC_LIBUNWIND_PREFIX is required for jemalloc profiling");
        let lib_dir = std::path::Path::new(&prefix).join("lib");
        assert!(
            lib_dir.join("libunwind.a").is_file(),
            "static libunwind archive not found under {}",
            lib_dir.display()
        );
        println!("cargo:rustc-link-search=native={}", lib_dir.display());
    }
}
