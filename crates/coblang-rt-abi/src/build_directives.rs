//! Pure-safe target linker and `cfg(coverage)` directive planner for `coblang-rt-abi/build.rs`.

#![forbid(unsafe_code)]

/// Collects Cargo `rerun-if-changed`, `rustc-check-cfg`, and ELF `nodelete`/`-rdynamic` directives.
///
/// # Arguments
///
/// * `target_family` - Cargo `CARGO_CFG_TARGET_FAMILY` (`"unix"`, `"windows"`, `"wasm"`).
/// * `target_os` - Cargo `CARGO_CFG_TARGET_OS` (`"linux"`, `"macos"`, `"windows"`, etc.).
#[must_use]
pub fn collect_rt_abi_build_directives(target_family: &str, target_os: &str) -> Vec<String> {
    let mut out = vec![
        String::from("cargo:rerun-if-changed=build.rs"),
        String::from("cargo:rerun-if-changed=src/build_directives.rs"),
        String::from("cargo::rustc-check-cfg=cfg(coverage)"),
    ];
    if target_family == "unix" && target_os != "macos" {
        out.push(String::from("cargo:rustc-cdylib-link-arg=-Wl,-z,nodelete"));
        out.push(String::from("cargo:rustc-link-arg-tests=-rdynamic"));
    }
    out
}

/// Collects `coblang-rt-abi` Cargo build directives from active Cargo environment variables.
#[must_use]
pub fn collect_rt_abi_build_directives_from_env() -> Vec<String> {
    let target_family = std::env::var("CARGO_CFG_TARGET_FAMILY").unwrap_or_default();
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    collect_rt_abi_build_directives(&target_family, &target_os)
}
