//! Pure-safe LLVM/MLIR 20 & 23 toolchain selection and `llvm-config` link-directive parsers.

#![forbid(unsafe_code)]

use std::path::PathBuf;

use coblang_common::{CoblangError, LlvmToolchainVersion, Result};

/// Linking strategy used for host LLVM and MLIR libraries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LlvmLinkMode {
    /// Link individual `libMLIR*.a` and `libLLVM*.a` static archives (release & Linux default).
    Static,
    /// Link static `libMLIRCAPI*.a` C-API wrappers against shared `libMLIR.dylib` + `libLLVM.dylib` (macOS dev/test fast path).
    CapiStaticPlusShared,
    /// Link monolithic `libMLIR` + `libMLIR-C` and `libLLVM-*` shared libraries.
    Shared,
}

impl LlvmLinkMode {
    /// Returns the `llvm-config` mode flag (`"--link-static"` or `"--link-shared"`).
    #[must_use]
    pub const fn llvm_config_flag(self) -> &'static str {
        match self {
            Self::Static => "--link-static",
            Self::CapiStaticPlusShared | Self::Shared => "--link-shared",
        }
    }
}

/// Snapshot of Cargo feature flags and environment variables controlling toolchain selection.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ToolchainEnvInputs {
    /// True when Cargo feature `mlir-20` or `llvm-20` is enabled.
    pub feature_20: bool,
    /// True when Cargo feature `mlir-23` or `llvm-23` is enabled.
    pub feature_23: bool,
    /// Optional `COBLANG_LLVM_VERSION` selector (`"20"` or `"23"`).
    pub explicit_version: Option<String>,
    /// Optional `MLIR_SYS_200_PREFIX` directory.
    pub mlir_200_prefix: Option<PathBuf>,
    /// Optional `LLVM_SYS_201_PREFIX` directory.
    pub llvm_201_prefix: Option<PathBuf>,
    /// Optional `TABLEGEN_200_PREFIX` directory.
    pub tablegen_200_prefix: Option<PathBuf>,
    /// Optional `MLIR_SYS_230_PREFIX` directory.
    pub mlir_230_prefix: Option<PathBuf>,
    /// Optional `LLVM_SYS_231_PREFIX` directory.
    pub llvm_231_prefix: Option<PathBuf>,
    /// Optional `TABLEGEN_230_PREFIX` directory.
    pub tablegen_230_prefix: Option<PathBuf>,
}

impl ToolchainEnvInputs {
    /// Returns the first non-empty installation prefix configured for `version`.
    ///
    /// # Arguments
    ///
    /// * `version` - Target [`LlvmToolchainVersion`] (`V20` or `V23`).
    #[must_use]
    pub fn configured_prefix_for(&self, version: LlvmToolchainVersion) -> Option<&PathBuf> {
        let candidates = match version {
            LlvmToolchainVersion::V20 => [
                self.mlir_200_prefix.as_ref(),
                self.llvm_201_prefix.as_ref(),
                self.tablegen_200_prefix.as_ref(),
            ],
            LlvmToolchainVersion::V23 => [
                self.mlir_230_prefix.as_ref(),
                self.llvm_231_prefix.as_ref(),
                self.tablegen_230_prefix.as_ref(),
            ],
        };
        candidates
            .into_iter()
            .flatten()
            .find(|p| !p.as_os_str().is_empty())
    }
}

/// Resolves the requested toolchain constraint (`Some(V20)`, `Some(V23)`, or `None` for auto-probe).
///
/// When both `feature_20` and `feature_23` are enabled simultaneously (for example under
/// `cargo clippy --all-features`), feature pinning yields to environment variables and host probing.
///
/// # Arguments
///
/// * `inputs` - Captured [`ToolchainEnvInputs`] from Cargo features and process environment.
///
/// # Errors
///
/// Returns [`CoblangError::UnsupportedToolchain`] if `COBLANG_LLVM_VERSION` is invalid or conflicts
/// with an exclusive Cargo feature pin.
pub fn resolve_requested_version(
    inputs: &ToolchainEnvInputs,
) -> Result<Option<LlvmToolchainVersion>> {
    let feature_pin = match (inputs.feature_20, inputs.feature_23) {
        (true, false) => Some(LlvmToolchainVersion::V20),
        (false, true) => Some(LlvmToolchainVersion::V23),
        (true, true) | (false, false) => None,
    };

    if let Some(raw_sel) = inputs.explicit_version.as_deref() {
        let trimmed = raw_sel.trim();
        if !trimmed.is_empty() {
            let parsed = LlvmToolchainVersion::parse_selector(trimmed)?;
            if let Some(pin) = feature_pin
                && pin != parsed
            {
                return Err(CoblangError::UnsupportedToolchain {
                    requested: String::from(trimmed),
                    reason: format!(
                        "`COBLANG_LLVM_VERSION={trimmed}` conflicts with active Cargo feature `{}`",
                        pin.feature_flag()
                    ),
                });
            }
            return Ok(Some(parsed));
        }
    }

    if feature_pin.is_some() {
        return Ok(feature_pin);
    }

    let has_23_env = inputs
        .configured_prefix_for(LlvmToolchainVersion::V23)
        .is_some();
    let has_20_env = inputs
        .configured_prefix_for(LlvmToolchainVersion::V20)
        .is_some();
    match (has_20_env, has_23_env) {
        (false, true) => Ok(Some(LlvmToolchainVersion::V23)),
        (true, false) => Ok(Some(LlvmToolchainVersion::V20)),
        (true, true) | (false, false) => Ok(None),
    }
}

/// Builds the ordered list of candidate `llvm-config` executable paths to probe.
///
/// # Arguments
///
/// * `inputs` - Captured [`ToolchainEnvInputs`] with optional prefixes.
/// * `requested` - Optional pinned [`LlvmToolchainVersion`]; when `None`, probes both `20` and `23`.
#[must_use]
pub fn candidate_llvm_config_paths(
    inputs: &ToolchainEnvInputs,
    requested: Option<LlvmToolchainVersion>,
) -> Vec<PathBuf> {
    let versions: &[LlvmToolchainVersion] = match requested {
        Some(LlvmToolchainVersion::V20) => &[LlvmToolchainVersion::V20],
        Some(LlvmToolchainVersion::V23) => &[LlvmToolchainVersion::V23],
        None => &[LlvmToolchainVersion::V20, LlvmToolchainVersion::V23],
    };

    let mut out = Vec::new();
    for &ver in versions {
        if let Some(prefix) = inputs.configured_prefix_for(ver) {
            out.push(prefix.join("bin").join("llvm-config"));
        }
        match ver {
            LlvmToolchainVersion::V20 => {
                for prefix in [
                    "/opt/homebrew/opt/llvm@20",
                    "/usr/local/opt/llvm@20",
                    "/usr/lib/llvm-20",
                ] {
                    out.push(PathBuf::from(prefix).join("bin").join("llvm-config"));
                }
                out.push(PathBuf::from("llvm-config-20"));
            }
            LlvmToolchainVersion::V23 => {
                for prefix in [
                    "/opt/homebrew/opt/llvm@23",
                    "/opt/homebrew/opt/llvm",
                    "/usr/local/opt/llvm@23",
                    "/usr/local/opt/llvm",
                    "/usr/lib/llvm-23",
                ] {
                    out.push(PathBuf::from(prefix).join("bin").join("llvm-config"));
                }
                out.push(PathBuf::from("llvm-config-23"));
            }
        }
    }
    out.push(PathBuf::from("llvm-config"));
    out
}

/// Validates whether a `llvm-config --version` string satisfies `requested`.
///
/// # Arguments
///
/// * `raw_version` - Output of `llvm-config --version`.
/// * `requested` - Optional required [`LlvmToolchainVersion`].
///
/// # Errors
///
/// Returns [`CoblangError::UnsupportedToolchain`] if `raw_version` is not `20.x`/`23.x` or mismatches `requested`.
pub fn validate_probed_version(
    raw_version: &str,
    requested: Option<LlvmToolchainVersion>,
) -> Result<LlvmToolchainVersion> {
    let detected = LlvmToolchainVersion::parse_llvm_config_version(raw_version)?;
    if let Some(expected) = requested
        && detected != expected
    {
        return Err(CoblangError::UnsupportedToolchain {
            requested: String::from(expected.as_str()),
            reason: format!(
                "found LLVM/MLIR `{}` instead of required `{}.x`",
                raw_version.trim(),
                expected.major()
            ),
        });
    }
    Ok(detected)
}

/// Extracts the linkable library stem from a static archive filename (e.g. `"libMLIRIR.a"` -> `"MLIRIR"`).
///
/// # Arguments
///
/// * `file_name` - Archive filename from `llvm-config --libdir` or `--libnames`.
#[must_use]
pub fn parse_static_archive_stem(file_name: &str) -> Option<&str> {
    if let Some(rest) = file_name.strip_prefix("lib") {
        return rest.strip_suffix(".a");
    }
    file_name
        .strip_suffix(".lib")
        .filter(|stem| *stem != "MLIR-C")
}

/// Extracts the linkable library stem from a shared library filename (e.g. `"libLLVM-23.so"` -> `"LLVM-23"`).
///
/// # Arguments
///
/// * `file_name` - Shared library filename from `llvm-config --link-shared --libnames`.
#[must_use]
pub fn parse_shared_library_stem(file_name: &str) -> Option<&str> {
    if let Some(rest) = file_name.strip_prefix("lib") {
        if let Some(stem) = rest.strip_suffix(".dylib") {
            return Some(stem);
        }
        if let Some((stem, _)) = rest.split_once(".so") {
            return Some(stem);
        }
    }
    file_name.strip_suffix(".dll").or_else(|| {
        file_name
            .strip_suffix(".lib")
            .filter(|_| !file_name.starts_with("lib"))
    })
}

/// Parses `llvm-config --system-libs` tokens into Cargo `rustc-link-lib` names (`z`, `zstd`, `pthread`, etc.).
///
/// # Arguments
///
/// * `system_libs_output` - Whitespace-separated output of `llvm-config --link-static --system-libs`.
#[must_use]
pub fn parse_system_lib_tokens(system_libs_output: &str) -> Vec<String> {
    let mut libs = Vec::new();
    for raw in system_libs_output.split_whitespace() {
        if raw.starts_with("-Wl,") || raw.starts_with("-L") {
            continue;
        }
        if let Some(flag_lib) = raw.strip_prefix("-l") {
            if !flag_lib.is_empty() {
                libs.push(String::from(flag_lib));
            }
            continue;
        }
        let file_name = std::path::Path::new(raw)
            .file_name()
            .and_then(|os| os.to_str())
            .unwrap_or(raw);
        if let Some(stem) =
            parse_shared_library_stem(file_name).or_else(|| parse_static_archive_stem(file_name))
        {
            libs.push(String::from(stem));
        } else if let Some(stem) = file_name
            .strip_prefix("lib")
            .and_then(|s| s.strip_suffix(".tbd"))
        {
            libs.push(String::from(stem));
        }
    }
    libs
}

/// Returns the platform C++ standard library link target (`"c++"` on Apple/FreeBSD/OpenBSD, `"stdc++"` on Linux/GNU).
///
/// # Arguments
///
/// * `target_os` - Cargo `CARGO_CFG_TARGET_OS` value (e.g. `"macos"`, `"linux"`).
/// * `target_env` - Cargo `CARGO_CFG_TARGET_ENV` value (e.g. `""`, `"gnu"`, `"msvc"`).
#[must_use]
pub fn cxx_stdlib_link_name(target_os: &str, target_env: &str) -> Option<&'static str> {
    if target_env == "msvc" {
        return None;
    }
    if matches!(target_os, "macos" | "ios" | "freebsd" | "openbsd") {
        Some("c++")
    } else {
        Some("stdc++")
    }
}
