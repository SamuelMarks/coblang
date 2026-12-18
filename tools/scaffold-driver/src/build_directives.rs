//! Pure-safe target linker directive planner for `tools/scaffold-driver/build.rs`.

#![forbid(unsafe_code)]

/// Collects Cargo `rerun-if-changed` and binary/test linker directives (`-rdynamic` on ELF, `/STACK` + `/BREPRO` on MSVC).
///
/// # Arguments
///
/// * `target_family` - Cargo `CARGO_CFG_TARGET_FAMILY` (`"unix"`, `"windows"`, `"wasm"`).
/// * `target_os` - Cargo `CARGO_CFG_TARGET_OS` (`"linux"`, `"macos"`, `"windows"`, etc.).
/// * `target_env` - Cargo `CARGO_CFG_TARGET_ENV` (`"gnu"`, `"msvc"`, `""`, etc.).
#[must_use]
pub fn collect_driver_build_directives(
    target_family: &str,
    target_os: &str,
    target_env: &str,
) -> Vec<String> {
    let mut out = vec![
        String::from("cargo:rerun-if-changed=build.rs"),
        String::from("cargo:rerun-if-changed=src/build_directives.rs"),
    ];
    if target_family == "unix" && target_os != "macos" {
        out.push(String::from("cargo:rustc-link-arg-bins=-rdynamic"));
        out.push(String::from("cargo:rustc-link-arg-tests=-rdynamic"));
    }
    if target_env == "msvc" {
        out.push(String::from("cargo:rustc-link-arg-bins=/STACK:8388608"));
        out.push(String::from("cargo:rustc-link-arg-bins=/BREPRO"));
        out.push(String::from("cargo:rustc-link-arg-tests=/STACK:8388608"));
    }
    out
}

/// Collects `coblang-scaffold-driver` Cargo build directives from active Cargo environment variables.
#[must_use]
pub fn collect_driver_build_directives_from_env() -> Vec<String> {
    let target_family = std::env::var("CARGO_CFG_TARGET_FAMILY").unwrap_or_default();
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    collect_driver_build_directives(&target_family, &target_os, &target_env)
}

#[cfg(test)]
/// Unit tests covering 100% of `coblang-scaffold-driver` build-script directive branches.
mod tests {
    use super::{collect_driver_build_directives, collect_driver_build_directives_from_env};

    /// Verifies `collect_driver_build_directives` across ELF Unix, macOS, and Windows MSVC targets.
    ///
    /// # Panics
    ///
    /// Panics if any expected directive assertion fails.
    #[test]
    fn driver_build_directives_all_targets_coverage() {
        assert_ne!(collect_driver_build_directives_from_env().len(), 0);
        let linux = collect_driver_build_directives("unix", "linux", "gnu");
        assert!(linux.contains(&String::from("cargo:rustc-link-arg-bins=-rdynamic")));
        let macos = collect_driver_build_directives("unix", "macos", "");
        assert_eq!(macos.len(), 2);
        let msvc = collect_driver_build_directives("windows", "windows", "msvc");
        assert!(msvc.contains(&String::from("cargo:rustc-link-arg-bins=/BREPRO")));
    }
}
