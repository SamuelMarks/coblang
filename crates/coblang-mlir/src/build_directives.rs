//! Pure-safe Homebrew native library search-path directive planner for `coblang-mlir/build.rs`.

#![forbid(unsafe_code)]

use std::path::Path;

/// Returns architecture-compatible fallback library directories (`/opt/homebrew/lib` vs `/usr/local/lib`).
///
/// # Arguments
///
/// * `target_arch` - Cargo `CARGO_CFG_TARGET_ARCH` string (`"x86_64"`, `"aarch64"`, or `""`).
#[must_use]
pub fn fallback_homebrew_dirs_for_arch(target_arch: &str) -> &'static [&'static str] {
    match target_arch {
        "x86_64" => &["/usr/local/lib"],
        "aarch64" => &["/opt/homebrew/lib"],
        _ => &["/opt/homebrew/lib", "/usr/local/lib"],
    }
}

/// Collects Cargo `rerun-if-changed` and architecture-filtered Homebrew `rustc-link-search=native=...` directives.
///
/// # Arguments
///
/// * `target_arch` - Cargo `CARGO_CFG_TARGET_ARCH` string.
/// * `is_dir` - Directory-existence predicate for candidate library directories.
#[must_use]
pub fn collect_mlir_build_directives_for_arch(
    target_arch: &str,
    is_dir: &dyn Fn(&Path) -> bool,
) -> Vec<String> {
    let mut out = vec![
        String::from("cargo:rerun-if-changed=build.rs"),
        String::from("cargo:rerun-if-changed=src/build_directives.rs"),
    ];
    for candidate in fallback_homebrew_dirs_for_arch(target_arch) {
        if is_dir(Path::new(candidate)) {
            out.push(format!("cargo:rustc-link-search=native={candidate}"));
        }
    }
    out
}

/// Collects Cargo `rerun-if-changed` and Homebrew `rustc-link-search=native=...` directives.
///
/// # Arguments
///
/// * `is_dir` - Directory-existence predicate for candidate library directories.
#[must_use]
pub fn collect_mlir_build_directives(is_dir: &dyn Fn(&Path) -> bool) -> Vec<String> {
    collect_mlir_build_directives_for_arch("", is_dir)
}

/// Collects `coblang-mlir` Cargo build directives using the host environment and filesystem.
#[must_use]
pub fn collect_mlir_build_directives_from_env() -> Vec<String> {
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    collect_mlir_build_directives_for_arch(&target_arch, &Path::is_dir)
}

#[cfg(test)]
/// Unit tests covering 100% of `coblang-mlir` build-script directive branches.
mod tests {
    use std::path::Path;

    use super::{
        collect_mlir_build_directives, collect_mlir_build_directives_for_arch,
        collect_mlir_build_directives_from_env, fallback_homebrew_dirs_for_arch,
    };

    /// Verifies `collect_mlir_build_directives` across all target architectures and directory states.
    ///
    /// # Panics
    ///
    /// Panics if any expected directive assertion fails.
    #[test]
    fn mlir_build_directives_all_branches_coverage() {
        assert_ne!(collect_mlir_build_directives_from_env().len(), 0);
        let none_dirs = collect_mlir_build_directives(&|_| false);
        assert_eq!(none_dirs.len(), 2);
        let one_dir =
            collect_mlir_build_directives(&|p: &Path| p == Path::new("/opt/homebrew/lib"));
        assert!(one_dir.contains(&String::from(
            "cargo:rustc-link-search=native=/opt/homebrew/lib"
        )));
        assert_eq!(
            fallback_homebrew_dirs_for_arch("x86_64"),
            &["/usr/local/lib"]
        );
        assert_eq!(
            fallback_homebrew_dirs_for_arch("aarch64"),
            &["/opt/homebrew/lib"]
        );
        let x64_dirs = collect_mlir_build_directives_for_arch("x86_64", &|_| true);
        assert!(x64_dirs.contains(&String::from(
            "cargo:rustc-link-search=native=/usr/local/lib"
        )));
        assert!(!x64_dirs.contains(&String::from(
            "cargo:rustc-link-search=native=/opt/homebrew/lib"
        )));
    }
}
