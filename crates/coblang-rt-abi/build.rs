//! Build script ensuring target ELF binaries export dynamic symbols for `dlopen(NULL)` and mark `libcoblang_rt.so` `NODELETE`.

/// Emits `-rdynamic` for test targets and `-Wl,-z,nodelete` for the `cdylib` runtime when targeting non-Apple Unix platforms.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let target_family = std::env::var("CARGO_CFG_TARGET_FAMILY").unwrap_or_default();
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_family == "unix" && target_os != "macos" {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-z,nodelete");
        println!("cargo:rustc-link-arg-tests=-rdynamic");
    }
}
