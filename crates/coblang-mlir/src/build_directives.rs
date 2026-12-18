//! Pure-safe Homebrew native library search-path directive planner for `coblang-mlir/build.rs`.

#![forbid(unsafe_code)]

use std::path::Path;

/// Collects Cargo `rerun-if-changed` and Homebrew `rustc-link-search=native=...` directives.
///
/// # Arguments
///
/// * `is_dir` - Directory-existence predicate for candidate library directories.
#[must_use]
pub fn collect_mlir_build_directives(is_dir: &dyn Fn(&Path) -> bool) -> Vec<String> {
    let mut out = vec![
        String::from("cargo:rerun-if-changed=build.rs"),
        String::from("cargo:rerun-if-changed=src/build_directives.rs"),
    ];
    for candidate in ["/opt/homebrew/lib", "/usr/local/lib"] {
        if is_dir(Path::new(candidate)) {
            out.push(format!("cargo:rustc-link-search=native={candidate}"));
        }
    }
    out
}

/// Collects `coblang-mlir` Cargo build directives using the host filesystem.
#[must_use]
pub fn collect_mlir_build_directives_from_env() -> Vec<String> {
    collect_mlir_build_directives(&Path::is_dir)
}

#[cfg(test)]
/// Unit tests covering 100% of `coblang-mlir` build-script directive branches.
mod tests {
    use std::path::Path;

    use super::{collect_mlir_build_directives, collect_mlir_build_directives_from_env};

    /// Verifies `collect_mlir_build_directives` when Homebrew directories are present and absent.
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
    }
}
