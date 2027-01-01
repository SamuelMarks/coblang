//! Pure-safe native library search-path directive planner for `coblang-codegen/build.rs`.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

/// Collects Cargo `rerun-if-*` and `rustc-link-search=native=...` directives from host callbacks.
///
/// # Arguments
///
/// * `env_lookup` - Lookup callback returning `Some(value)` when environment variable `key` is set.
/// * `is_dir` - Directory-existence predicate for candidate native library paths.
#[must_use]
pub fn collect_codegen_build_directives(
    env_lookup: &dyn Fn(&str) -> Option<String>,
    is_dir: &dyn Fn(&Path) -> bool,
) -> Vec<String> {
    let mut out = vec![
        String::from("cargo:rerun-if-changed=build.rs"),
        String::from("cargo:rerun-if-changed=src/build_directives.rs"),
    ];
    for env_key in [
        "ZSTD_LIB_DIR",
        "ZLIB_LIB_DIR",
        "VCPKG_ROOT",
        "MLIR_SYS_200_PREFIX",
        "MLIR_SYS_230_PREFIX",
    ] {
        out.push(format!("cargo:rerun-if-env-changed={env_key}"));
    }

    for direct_var in ["ZSTD_LIB_DIR", "ZLIB_LIB_DIR"] {
        if let Some(dir) = env_lookup(direct_var).map(PathBuf::from)
            && is_dir(&dir)
        {
            out.push(format!("cargo:rustc-link-search=native={}", dir.display()));
        }
    }

    for prefix_var in ["MLIR_SYS_200_PREFIX", "MLIR_SYS_230_PREFIX"] {
        if let Some(prefix) = env_lookup(prefix_var).map(PathBuf::from) {
            let lib_dir = prefix.join("lib");
            if is_dir(&lib_dir) {
                out.push(format!(
                    "cargo:rustc-link-search=native={}",
                    lib_dir.display()
                ));
            }
        }
    }

    let target_arch = env_lookup("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let brew_candidates: &[&str] = match target_arch.as_str() {
        "x86_64" => &["/usr/local/lib"],
        "aarch64" => &["/opt/homebrew/lib"],
        _ => &["/opt/homebrew/lib", "/usr/local/lib"],
    };
    for candidate in brew_candidates {
        if is_dir(Path::new(candidate)) {
            out.push(format!("cargo:rustc-link-search=native={candidate}"));
        }
    }

    if let Some(vcpkg_root) = env_lookup("VCPKG_ROOT").map(PathBuf::from) {
        let triplet = if target_arch == "aarch64" {
            "arm64-windows"
        } else {
            "x64-windows"
        };
        let vcpkg_lib = vcpkg_root.join("installed").join(triplet).join("lib");
        if is_dir(&vcpkg_lib) {
            out.push(format!(
                "cargo:rustc-link-search=native={}",
                vcpkg_lib.display()
            ));
        }
    }
    out
}

/// Collects `coblang-codegen` Cargo build directives using active process environment and filesystem.
#[must_use]
pub fn collect_codegen_build_directives_from_env() -> Vec<String> {
    let env_lookup = |key: &str| std::env::var(key).ok();
    collect_codegen_build_directives(&env_lookup, &Path::is_dir)
}

#[cfg(test)]
/// Unit tests covering 100% of `coblang-codegen` build-script directive branches.
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    use super::{collect_codegen_build_directives, collect_codegen_build_directives_from_env};

    /// Verifies `collect_codegen_build_directives` across Homebrew, explicit lib dirs, MLIR prefixes, and vcpkg triplets.
    ///
    /// # Panics
    ///
    /// Panics if any expected directive assertion fails.
    #[test]
    fn codegen_build_directives_all_branches_coverage() {
        let host_lines = collect_codegen_build_directives_from_env();
        assert_ne!(host_lines.len(), 0);

        let empty_lines = collect_codegen_build_directives(&|_| None, &|_| false);
        assert!(empty_lines.contains(&String::from("cargo:rerun-if-changed=build.rs")));

        let mut env_map = BTreeMap::new();
        env_map.insert("ZSTD_LIB_DIR", "/opt/zstd/lib");
        env_map.insert("ZLIB_LIB_DIR", "/opt/zlib/missing");
        env_map.insert("MLIR_SYS_200_PREFIX", "/opt/llvm20");
        env_map.insert("MLIR_SYS_230_PREFIX", "/opt/llvm23_missing");
        env_map.insert("VCPKG_ROOT", "/vcpkg");
        env_map.insert("CARGO_CFG_TARGET_ARCH", "aarch64");

        let mut valid_dirs = BTreeSet::new();
        valid_dirs.insert(PathBuf::from("/opt/homebrew/lib"));
        valid_dirs.insert(PathBuf::from("/opt/zstd/lib"));
        valid_dirs.insert(PathBuf::from("/opt/llvm20/lib"));
        valid_dirs.insert(PathBuf::from("/vcpkg/installed/arm64-windows/lib"));

        let arm_lines = collect_codegen_build_directives(
            &|k| env_map.get(k).map(|v| String::from(*v)),
            &|p: &Path| valid_dirs.contains(p),
        );
        assert!(arm_lines.contains(&String::from(
            "cargo:rustc-link-search=native=/opt/homebrew/lib"
        )));
        assert!(arm_lines.contains(&String::from(
            "cargo:rustc-link-search=native=/opt/zstd/lib"
        )));
        let expected_llvm20 = format!(
            "cargo:rustc-link-search=native={}",
            Path::new("/opt/llvm20").join("lib").display()
        );
        let expected_arm_vcpkg = format!(
            "cargo:rustc-link-search=native={}",
            Path::new("/vcpkg")
                .join("installed")
                .join("arm64-windows")
                .join("lib")
                .display()
        );
        assert!(arm_lines.contains(&expected_llvm20));
        assert!(arm_lines.contains(&expected_arm_vcpkg));

        env_map.insert("CARGO_CFG_TARGET_ARCH", "x86_64");
        let x64_missing = collect_codegen_build_directives(
            &|k| env_map.get(k).map(|v| String::from(*v)),
            &|p: &Path| valid_dirs.contains(p),
        );
        assert!(!x64_missing.iter().any(|l| l.contains("x64-windows")));

        valid_dirs.insert(PathBuf::from("/usr/local/lib"));
        valid_dirs.insert(PathBuf::from("/vcpkg/installed/x64-windows/lib"));
        let x64_found = collect_codegen_build_directives(
            &|k| env_map.get(k).map(|v| String::from(*v)),
            &|p: &Path| valid_dirs.contains(p),
        );
        assert!(x64_found.contains(&String::from(
            "cargo:rustc-link-search=native=/usr/local/lib"
        )));
        assert!(!x64_found.contains(&String::from(
            "cargo:rustc-link-search=native=/opt/homebrew/lib"
        )));
        let expected_x64_vcpkg = format!(
            "cargo:rustc-link-search=native={}",
            Path::new("/vcpkg")
                .join("installed")
                .join("x64-windows")
                .join("lib")
                .display()
        );
        assert!(x64_found.contains(&expected_x64_vcpkg));
    }
}
