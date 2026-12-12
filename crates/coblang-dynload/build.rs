//! Build script configuring target ELF `-rdynamic` symbol exports and Windows PE/COFF `8 MiB` test stack reserves.

/// Emits target-specific linker directives for test binaries (`-rdynamic` on ELF, `/STACK:8388608` on MSVC).
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let target_family = std::env::var("CARGO_CFG_TARGET_FAMILY").unwrap_or_default();
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_family == "unix" && target_os != "macos" {
        println!("cargo:rustc-link-arg-tests=-rdynamic");
    }
    if target_env == "msvc" {
        println!("cargo:rustc-link-arg-tests=/STACK:8388608");
    }
}
