//! Build script adding native library search paths (`zstd` / `zlib`) on macOS Homebrew and Windows vcpkg/LLVM prefixes.

use std::env;
use std::path::{Path, PathBuf};

/// Emits native link search directories for system dependencies (`zstd`, `zlib`, `DIA SDK`) required by LLVM/MLIR 20 and 23.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    for env_key in [
        "ZSTD_LIB_DIR",
        "ZLIB_LIB_DIR",
        "VCPKG_ROOT",
        "MLIR_SYS_200_PREFIX",
        "MLIR_SYS_230_PREFIX",
    ] {
        println!("cargo:rerun-if-env-changed={env_key}");
    }

    for candidate in ["/opt/homebrew/lib", "/usr/local/lib"] {
        if Path::new(candidate).is_dir() {
            println!("cargo:rustc-link-search=native={candidate}");
        }
    }

    for direct_var in ["ZSTD_LIB_DIR", "ZLIB_LIB_DIR"] {
        if let Some(dir) = env::var_os(direct_var).map(PathBuf::from)
            && dir.is_dir()
        {
            println!("cargo:rustc-link-search=native={}", dir.display());
        }
    }

    for prefix_var in ["MLIR_SYS_200_PREFIX", "MLIR_SYS_230_PREFIX"] {
        if let Some(prefix) = env::var_os(prefix_var).map(PathBuf::from) {
            let lib_dir = prefix.join("lib");
            if lib_dir.is_dir() {
                println!("cargo:rustc-link-search=native={}", lib_dir.display());
            }
        }
    }

    if let Some(vcpkg_root) = env::var_os("VCPKG_ROOT").map(PathBuf::from) {
        let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
        let triplet = if target_arch == "aarch64" {
            "arm64-windows"
        } else {
            "x64-windows"
        };
        let vcpkg_lib = vcpkg_root.join("installed").join(triplet).join("lib");
        if vcpkg_lib.is_dir() {
            println!("cargo:rustc-link-search=native={}", vcpkg_lib.display());
        }
    }
}
