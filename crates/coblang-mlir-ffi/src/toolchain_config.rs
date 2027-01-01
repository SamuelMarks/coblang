//! Pure-safe LLVM/MLIR 20 & 23 toolchain selection and `llvm-config` link-directive parsers.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use coblang_common::{CoblangError, LlvmToolchainVersion, MsvcCrtLinkage, Result, TargetOsFamily};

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

/// Builds the ordered list of candidate `llvm-config` executable paths to probe on the current host.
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
    #[cfg(windows)]
    let host_os = TargetOsFamily::Windows;
    #[cfg(not(windows))]
    let host_os = TargetOsFamily::Linux;
    candidate_llvm_config_paths_for_os(inputs, requested, host_os)
}

/// Builds the ordered list of candidate `llvm-config` / `llvm-config.exe` paths for `host_os`.
///
/// # Arguments
///
/// * `inputs` - Captured [`ToolchainEnvInputs`] with optional prefixes.
/// * `requested` - Optional pinned [`LlvmToolchainVersion`]; when `None`, probes both `20` and `23`.
/// * `host_os` - Host [`TargetOsFamily`] (`Windows` adds `.exe` binaries and standard Windows prefixes).
#[must_use]
pub fn candidate_llvm_config_paths_for_os(
    inputs: &ToolchainEnvInputs,
    requested: Option<LlvmToolchainVersion>,
    host_os: TargetOsFamily,
) -> Vec<PathBuf> {
    let versions: &[LlvmToolchainVersion] = match requested {
        Some(LlvmToolchainVersion::V20) => &[LlvmToolchainVersion::V20],
        Some(LlvmToolchainVersion::V23) => &[LlvmToolchainVersion::V23],
        None => &[LlvmToolchainVersion::V20, LlvmToolchainVersion::V23],
    };
    let bin_name = if host_os == TargetOsFamily::Windows {
        "llvm-config.exe"
    } else {
        "llvm-config"
    };

    let mut out = Vec::new();
    for &ver in versions {
        if let Some(prefix) = inputs.configured_prefix_for(ver) {
            out.push(prefix.join("bin").join(bin_name));
            if host_os == TargetOsFamily::Windows {
                out.push(prefix.join("bin").join("llvm-config"));
            }
        }
        match ver {
            LlvmToolchainVersion::V20 => {
                if host_os == TargetOsFamily::Windows {
                    for win_prefix in [
                        "C:/llvm-mlir-20",
                        "C:/llvm-mlir-20-x64",
                        "C:/llvm-mlir-20-arm64",
                        "C:/Program Files/LLVM",
                    ] {
                        out.push(PathBuf::from(win_prefix).join("bin").join(bin_name));
                    }
                    out.push(PathBuf::from("llvm-config-20.exe"));
                } else {
                    for prefix in [
                        "/opt/homebrew/opt/llvm@20",
                        "/usr/local/opt/llvm@20",
                        "/usr/lib/llvm-20",
                    ] {
                        out.push(PathBuf::from(prefix).join("bin").join("llvm-config"));
                    }
                    out.push(PathBuf::from("llvm-config-20"));
                }
            }
            LlvmToolchainVersion::V23 => {
                if host_os == TargetOsFamily::Windows {
                    for win_prefix in [
                        "C:/llvm-mlir-23",
                        "C:/llvm-mlir-23-x64",
                        "C:/llvm-mlir-23-arm64",
                        "C:/Program Files/LLVM",
                    ] {
                        out.push(PathBuf::from(win_prefix).join("bin").join(bin_name));
                    }
                    out.push(PathBuf::from("llvm-config-23.exe"));
                } else {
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
    }
    out.push(PathBuf::from(bin_name));
    out
}

/// Explicit user environment override for LLVM/MLIR library linkage (`LLVM_LINK_SHARED` vs `LLVM_LINK_STATIC`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlvmLinkOverride {
    /// Automatic selection based on Cargo profile, target OS, and available libraries.
    Auto,
    /// `LLVM_LINK_SHARED` environment override was set.
    ForceShared,
    /// `LLVM_LINK_STATIC` environment override was set.
    ForceStatic,
}

/// Selects the optimal [`LlvmLinkMode`] given an [`LlvmLinkOverride`], Cargo profile, target OS, and `--libdir` filenames.
///
/// Recognizes both Unix `libMLIR*.a` and MSVC unprefixed `MLIR*.lib` static archives.
///
/// # Arguments
///
/// * `link_override` - Explicit environment link-mode override (`Auto`, `ForceShared`, `ForceStatic`).
/// * `profile` - Cargo `PROFILE` string (`"debug"` or `"release"`).
/// * `target_os` - Cargo `CARGO_CFG_TARGET_OS` string.
/// * `lib_dir_filenames` - Filenames present inside `llvm-config --libdir`.
#[must_use]
pub fn classify_llvm_link_mode(
    link_override: LlvmLinkOverride,
    profile: &str,
    target_os: &str,
    lib_dir_filenames: &[&str],
) -> LlvmLinkMode {
    if link_override == LlvmLinkOverride::ForceShared {
        return LlvmLinkMode::Shared;
    }
    if link_override != LlvmLinkOverride::ForceStatic
        && profile != "release"
        && target_os == "macos"
        && lib_dir_filenames.contains(&"libMLIR.dylib")
        && lib_dir_filenames.contains(&"libLLVM.dylib")
        && lib_dir_filenames.contains(&"libMLIRCAPIIR.a")
    {
        return LlvmLinkMode::CapiStaticPlusShared;
    }
    let has_static_mlir = lib_dir_filenames.iter().any(|name| {
        (name.starts_with("libMLIR") || name.starts_with("MLIR"))
            && parse_static_archive_stem(name).is_some()
    });
    if has_static_mlir {
        LlvmLinkMode::Static
    } else {
        LlvmLinkMode::Shared
    }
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

/// Parsed link libraries and search directories extracted from `llvm-config --link-static --system-libs`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedSystemLibs {
    /// Ordered library stems for `cargo:rustc-link-lib=<name>`.
    pub link_libs: Vec<String>,
    /// Unique parent directories of full library paths (e.g. Windows `DIA SDK\lib\amd64`) for `cargo:rustc-link-search=native=<dir>`.
    pub search_dirs: Vec<PathBuf>,
}

/// Splits a `llvm-config` output line into tokens while honoring double-quoted spaced Windows paths.
///
/// # Arguments
///
/// * `raw` - Raw output line from `llvm-config` (e.g. `--system-libs` or `--libnames`).
#[must_use]
pub fn tokenize_llvm_config_words(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in raw.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
        } else if ch.is_whitespace() && !in_quotes {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

/// Splits a Unix or Windows path string on the rightmost `'/'` or `'\\'`, returning `(parent_dir, file_name)`.
///
/// # Arguments
///
/// * `raw_path` - Path token potentially using POSIX `'/'` or Windows `'\\'` separators.
#[must_use]
pub fn split_cross_platform_path(raw_path: &str) -> (Option<&str>, &str) {
    raw_path.rfind(['/', '\\']).map_or((None, raw_path), |idx| {
        let parent = raw_path.get(..idx).filter(|p| !p.is_empty());
        let file = raw_path.get(idx + 1..).unwrap_or("");
        (parent, file)
    })
}

/// Parses `llvm-config --system-libs` output into both `rustc-link-lib` stems and `rustc-link-search` directories.
///
/// Handles `-lfoo`, `-L<dir>`, `/LIBPATH:<dir>`, and quoted spaced Windows `.lib` paths.
///
/// # Arguments
///
/// * `system_libs_output` - Raw output of `llvm-config --link-static --system-libs`.
#[must_use]
pub fn parse_system_lib_directives(system_libs_output: &str) -> ParsedSystemLibs {
    let mut out = ParsedSystemLibs::default();
    for raw in tokenize_llvm_config_words(system_libs_output) {
        if raw.starts_with("-Wl,") {
            continue;
        }
        if let Some(search_dir) = raw
            .strip_prefix("/LIBPATH:")
            .or_else(|| raw.strip_prefix("-LIBPATH:"))
            .or_else(|| raw.strip_prefix("-L"))
        {
            if !search_dir.is_empty() {
                let pb = PathBuf::from(search_dir);
                if !out.search_dirs.contains(&pb) {
                    out.search_dirs.push(pb);
                }
            }
            continue;
        }
        if let Some(flag_lib) = raw.strip_prefix("-l") {
            if !flag_lib.is_empty() {
                out.link_libs.push(String::from(flag_lib));
            }
            continue;
        }
        let (parent_opt, file_name) = split_cross_platform_path(&raw);
        let stem_opt = parse_shared_library_stem(file_name)
            .or_else(|| parse_static_archive_stem(file_name))
            .or_else(|| {
                file_name
                    .strip_prefix("lib")
                    .and_then(|s| s.strip_suffix(".tbd"))
            });
        if let Some(stem) = stem_opt {
            if let Some(parent) = parent_opt {
                let pb = PathBuf::from(parent);
                if !out.search_dirs.contains(&pb) {
                    out.search_dirs.push(pb);
                }
            }
            out.link_libs.push(String::from(stem));
        }
    }
    out
}

/// Parses `llvm-config --system-libs` tokens into Cargo `rustc-link-lib` names (`z`, `zstd`, `pthread`, etc.).
///
/// # Arguments
///
/// * `system_libs_output` - Whitespace- or quote-delimited output of `llvm-config --link-static --system-libs`.
#[must_use]
pub fn parse_system_lib_tokens(system_libs_output: &str) -> Vec<String> {
    parse_system_lib_directives(system_libs_output).link_libs
}

/// Validates that MSVC `/MD` vs `/MT` flags in `llvm-config --cxxflags` match Cargo's `crt-static` target feature.
///
/// Prevents cryptic `LNK2038: mismatch detected for 'RuntimeLibrary'` errors when linking static LLVM/MLIR `.lib`s.
///
/// # Arguments
///
/// * `target_env` - Cargo `CARGO_CFG_TARGET_ENV` (`"msvc"`, `"gnu"`, `""`, etc.).
/// * `cargo_crt_static` - `true` when `CARGO_CFG_TARGET_FEATURE` contains `"crt-static"`.
/// * `llvm_cxxflags` - Output of `llvm-config --cxxflags`.
/// * `lib_dir_display` - Display path of `llvm-config --libdir` for diagnostic reporting.
///
/// # Errors
///
/// Returns [`CoblangError::CrtLinkageMismatch`] when `target_env == "msvc"` and `llvm_cxxflags`
/// explicitly specifies a conflicting `/MT`/`/MTd` or `/MD`/`/MDd` runtime library.
pub fn verify_msvc_crt_compatibility(
    target_env: &str,
    cargo_crt_static: bool,
    llvm_cxxflags: &str,
    lib_dir_display: &str,
) -> Result<MsvcCrtLinkage> {
    let expected = if cargo_crt_static {
        MsvcCrtLinkage::StaticMt
    } else {
        MsvcCrtLinkage::DynamicMd
    };
    if target_env != "msvc" {
        return Ok(expected);
    }
    for tok in tokenize_llvm_config_words(llvm_cxxflags) {
        let detected = match tok.as_str() {
            "/MT" | "-MT" | "/MTd" | "-MTd" => Some((MsvcCrtLinkage::StaticMt, tok.as_str())),
            "/MD" | "-MD" | "/MDd" | "-MDd" => Some((MsvcCrtLinkage::DynamicMd, tok.as_str())),
            _ => None,
        };
        if let Some((found_mode, raw_flag)) = detected
            && found_mode != expected
        {
            return Err(CoblangError::CrtLinkageMismatch {
                expected_crt: expected,
                detected_crt: String::from(raw_flag),
                library_path: PathBuf::from(lib_dir_display),
            });
        }
    }
    Ok(expected)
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

/// Ordered `llvm-config` component names required by `coblang-mlir-ffi` and `coblang-codegen`.
///
/// Explicitly listing these components avoids expanding `llvm-config`'s default `all` meta-component
/// (which demands unused `OrcJIT`, `DWARFLinker`, `ObjCopy`, `Interpreter`, and `XRay` archives on
/// compact cached Windows MSVC SDKs).
pub const REQUIRED_LLVM_COMPONENTS: [&str; 31] = [
    "all-targets",
    "core",
    "target",
    "targetparser",
    "analysis",
    "bitreader",
    "bitwriter",
    "irreader",
    "irprinter",
    "linker",
    "ipo",
    "instrumentation",
    "passes",
    "lto",
    "mc",
    "mcparser",
    "mcdisassembler",
    "asmprinter",
    "codegen",
    "selectiondag",
    "globalisel",
    "debuginfodwarf",
    "debuginfocodeview",
    "debuginfopdb",
    "object",
    "option",
    "remarks",
    "support",
    "demangle",
    "binaryformat",
    "profiledata",
];

/// Returns `true` when static archive `stem` (e.g. `"MLIRIR"`) should be linked into `coblang-mlir-ffi`.
///
/// Excludes umbrella registration/CLI-driver archives (`MLIRCAPIRegisterEverything`,
/// `MLIRRegisterAll*`, `MLIRCAPIConversion`, `MLIRMlirOptMain`) that reference unused GPU/ML dialects.
///
/// # Arguments
///
/// * `stem` - Parsed static library stem without `lib` prefix or `.a`/`.lib` suffix.
#[must_use]
pub fn should_link_mlir_static_stem(stem: &str) -> bool {
    !matches!(
        stem,
        "MLIRCAPIRegisterEverything"
            | "MLIRCAPIConversion"
            | "MLIRRegisterAllDialects"
            | "MLIRRegisterAllExtensions"
            | "MLIRRegisterAllPasses"
            | "MLIRMlirOptMain"
            | "MLIRMain"
    )
}

/// Source language dialect for a `coblang-mlir-ffi` native shim translation unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FfiShimLanguage {
    /// ISO C17 translation unit (`csrc/llvm_mlir_shim.c`).
    C17,
    /// ISO C++17 translation unit (`csrc/llvm_global_shim.cpp`).
    Cpp17,
}

/// Whether LLVM source-based coverage instrumentation (`-fprofile-instr-generate -fcoverage-mapping`) is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoverageInstrumentation {
    /// Normal uninstrumented `-O2` / `/O2` shim compilation.
    Disabled,
    /// Coverage-instrumented `-O0` / `/Od` shim compilation (`CARGO_LLVM_COV` or `cfg(coverage)`).
    Enabled,
}

impl CoverageInstrumentation {
    /// Detects whether Cargo / `cargo-llvm-cov` coverage instrumentation is active from environment flags.
    ///
    /// # Arguments
    ///
    /// * `cargo_llvm_cov` - Optional `CARGO_LLVM_COV` environment variable value.
    /// * `cargo_cfg_coverage` - Optional `CARGO_CFG_COVERAGE` environment variable value.
    #[must_use]
    pub fn from_env_values(cargo_llvm_cov: Option<&str>, cargo_cfg_coverage: Option<&str>) -> Self {
        let cov_tool_active = cargo_llvm_cov.is_some_and(|v| !v.trim().is_empty());
        let cfg_active = cargo_cfg_coverage.is_some();
        if cov_tool_active || cfg_active {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }
}

/// Verified C and C++ Clang executables matching `rustc`'s `LLVM version` major release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverageClangPair {
    /// C compiler path (`clang` on Unix, `clang-cl.exe` on MSVC).
    pub c_compiler: PathBuf,
    /// C++ compiler path (`clang++` on Unix, `clang-cl.exe` on MSVC).
    pub cpp_compiler: PathBuf,
}

/// Complete compilation plan for a single `coblang-mlir-ffi` C or C++ shim archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShimCompileSpec {
    /// Source file path relative to `crates/coblang-mlir-ffi`.
    pub source_file: &'static str,
    /// Output static library stem passed to `cc::Build::compile`.
    pub archive_name: &'static str,
    /// Language mode (`C17` vs `Cpp17`).
    pub language: FfiShimLanguage,
    /// Verified MSVC CRT linkage mode (`StaticMt` vs `DynamicMd`).
    pub crt_mode: MsvcCrtLinkage,
    /// Optional explicit Clang executable override (set when coverage instrumentation matches `rustc`).
    pub compiler_override: Option<PathBuf>,
    /// Mandatory compiler flags passed via `cc::Build::flag`.
    pub required_flags: Vec<String>,
    /// Standards/optimization flags passed via `cc::Build::flag_if_supported` (always non-empty).
    pub optional_flags: Vec<String>,
}

impl ShimCompileSpec {
    /// Returns `true` when this translation unit must be compiled in C++ mode.
    #[must_use]
    pub const fn is_cpp(&self) -> bool {
        matches!(self.language, FfiShimLanguage::Cpp17)
    }

    /// Returns `true` when static MSVC CRT (`/MT`) linkage is active.
    #[must_use]
    pub const fn use_static_crt(&self) -> bool {
        matches!(self.crt_mode, MsvcCrtLinkage::StaticMt)
    }

    /// Returns `compiler_override` when set, otherwise falls back to `default_compiler`.
    ///
    /// # Arguments
    ///
    /// * `default_compiler` - Default compiler path discovered by `cc::Build::get_compiler`.
    #[must_use]
    pub fn effective_compiler<'a>(&'a self, default_compiler: &'a Path) -> &'a Path {
        self.compiler_override
            .as_deref()
            .unwrap_or(default_compiler)
    }

    /// Filters `CFLAGS*` and `CXXFLAGS*` environment pairs so `cargo-llvm-cov --include-ffi`
    /// never injects `-fprofile-instr-generate`, `-fcoverage-mapping`, or `-fprofile-update`
    /// into a fallback compiler whose LLVM major version was not verified against `rustc`.
    ///
    /// # Arguments
    ///
    /// * `vars` - Ambient `(key, value)` environment pairs (typically [`std::env::vars_os`]).
    #[must_use]
    pub fn sanitized_env_vars<I>(&self, vars: I) -> Vec<(OsString, OsString)>
    where
        I: IntoIterator<Item = (OsString, OsString)>,
    {
        if self.compiler_override.is_some() {
            return vars.into_iter().collect();
        }
        vars.into_iter()
            .map(|(key, val)| {
                let key_str = key.to_string_lossy();
                if key_str.contains("CFLAGS") || key_str.contains("CXXFLAGS") {
                    let val_str = val.to_string_lossy();
                    let filtered: Vec<&str> = val_str
                        .split_whitespace()
                        .filter(|tok| !is_clang_coverage_env_token(tok))
                        .collect();
                    (key, OsString::from(filtered.join(" ")))
                } else {
                    (key, val)
                }
            })
            .collect()
    }
}

/// Returns `true` when `token` is a Clang source-based coverage flag injected by `cargo-llvm-cov --include-ffi`.
///
/// # Arguments
///
/// * `token` - Whitespace-delimited flag token from `CFLAGS*` or `CXXFLAGS*`.
#[must_use]
fn is_clang_coverage_env_token(token: &str) -> bool {
    let stripped = token.strip_prefix("-clang:").unwrap_or(token);
    stripped.starts_with("-fprofile-instr-generate")
        || stripped.starts_with("-fcoverage-mapping")
        || stripped.starts_with("-fprofile-update")
}

/// Extracts the LLVM major version reported by `rustc -vV` (`"LLVM version: <major>.<minor>..."`).
///
/// # Arguments
///
/// * `rustc_verbose_version` - Standard output of `rustc -vV`.
#[must_use]
pub fn parse_rustc_llvm_major(rustc_verbose_version: &str) -> Option<u32> {
    for line in rustc_verbose_version.lines() {
        if let Some(rest) = line.trim().strip_prefix("LLVM version:") {
            let major_str = rest.trim().split('.').next().unwrap_or("");
            if let Ok(major) = major_str.parse::<u32>() {
                return Some(major);
            }
        }
    }
    None
}

/// Checks whether `clang --version` output belongs to upstream/distro LLVM `expected_major`.
///
/// Rejects `"Apple clang version ..."` because Xcode's version numbering diverges from upstream
/// LLVM `InstrProf` raw profile layout versions.
///
/// # Arguments
///
/// * `clang_version_output` - Standard output of `clang --version` or `clang-cl --version`.
/// * `expected_major` - Required LLVM major version matching `rustc -vV`.
#[must_use]
pub fn clang_output_matches_major(clang_version_output: &str, expected_major: u32) -> bool {
    if clang_version_output.contains("Apple clang version") {
        return false;
    }
    let needle = format!("clang version {expected_major}.");
    clang_version_output.contains(&needle)
}

/// Builds candidate `(c_compiler, cpp_compiler)` pairs for coverage instrumentation matching `expected_major`.
///
/// # Arguments
///
/// * `target_env` - Cargo `CARGO_CFG_TARGET_ENV` (`"msvc"` on Windows MSVC).
/// * `expected_major` - Required LLVM major version from `rustc -vV`.
/// * `custom_clang_dir` - Optional `COBLANG_COVERAGE_CLANG_DIR` directory override.
/// * `llvm_config_path` - Discovered `llvm-config` path (whose parent `bin/` is probed early).
#[must_use]
pub fn candidate_coverage_clang_pairs(
    target_env: &str,
    expected_major: u32,
    custom_clang_dir: Option<&Path>,
    llvm_config_path: &Path,
) -> Vec<CoverageClangPair> {
    let mut pairs = Vec::new();
    let mut candidate_dirs: Vec<PathBuf> = Vec::new();
    if let Some(dir) = custom_clang_dir
        && !dir.as_os_str().is_empty()
    {
        candidate_dirs.push(dir.to_path_buf());
    }
    if let Some(parent) = llvm_config_path.parent()
        && !parent.as_os_str().is_empty()
    {
        candidate_dirs.push(parent.to_path_buf());
    }
    if target_env == "msvc" {
        for win_dir in [
            format!("C:/llvm-mlir-{expected_major}/bin"),
            format!("C:/llvm-mlir-{expected_major}-x64/bin"),
            format!("C:/llvm-mlir-{expected_major}-arm64/bin"),
            String::from("C:/Program Files/LLVM/bin"),
        ] {
            candidate_dirs.push(PathBuf::from(win_dir));
        }
        for dir in candidate_dirs {
            let cl = dir.join("clang-cl.exe");
            pairs.push(CoverageClangPair {
                c_compiler: cl.clone(),
                cpp_compiler: cl,
            });
        }
        pairs.push(CoverageClangPair {
            c_compiler: PathBuf::from("clang-cl.exe"),
            cpp_compiler: PathBuf::from("clang-cl.exe"),
        });
    } else {
        for unix_dir in [
            format!("/opt/homebrew/opt/llvm@{expected_major}/bin"),
            String::from("/opt/homebrew/opt/llvm/bin"),
            format!("/usr/local/opt/llvm@{expected_major}/bin"),
            String::from("/usr/local/opt/llvm/bin"),
            format!("/usr/lib/llvm-{expected_major}/bin"),
        ] {
            candidate_dirs.push(PathBuf::from(unix_dir));
        }
        for dir in candidate_dirs {
            pairs.push(CoverageClangPair {
                c_compiler: dir.join("clang"),
                cpp_compiler: dir.join("clang++"),
            });
        }
        pairs.push(CoverageClangPair {
            c_compiler: PathBuf::from(format!("clang-{expected_major}")),
            cpp_compiler: PathBuf::from(format!("clang++-{expected_major}")),
        });
        pairs.push(CoverageClangPair {
            c_compiler: PathBuf::from("clang"),
            cpp_compiler: PathBuf::from("clang++"),
        });
    }
    pairs
}

/// Builds `(c_required, c_optional, cpp_required, cpp_optional)` flags for MSVC `cl.exe` / `clang-cl.exe`.
///
/// # Arguments
///
/// * `include_dir` - LLVM/MLIR header path returned by `llvm-config --includedir`.
/// * `instrument_with_clang` - `true` when compiling under `clang-cl.exe` with coverage flags.
fn plan_msvc_shim_flags(
    include_dir: &str,
    instrument_with_clang: bool,
) -> (Vec<String>, Vec<String>, Vec<String>, Vec<String>) {
    let ext_inc = format!("/external:I{include_dir}");
    let mut c_r = vec![
        String::from("/external:anglebrackets"),
        String::from("/external:W0"),
        ext_inc.clone(),
        String::from("/W4"),
        String::from("/WX"),
    ];
    let mut cpp_r = vec![
        String::from("/external:anglebrackets"),
        String::from("/external:W0"),
        ext_inc,
        String::from("/W4"),
        String::from("/wd4702"),
        String::from("/WX"),
    ];
    let mut c_o = vec![
        String::from("/std:c17"),
        String::from("/Gy"),
        String::from("/Gw"),
        String::from("/Brepro"),
        String::from("/Zc:preprocessor"),
    ];
    let mut cpp_o = vec![
        String::from("/std:c++17"),
        String::from("/EHs-c-"),
        String::from("/GR-"),
        String::from("/Gy"),
        String::from("/Gw"),
        String::from("/Brepro"),
        String::from("/Zc:preprocessor"),
    ];
    if instrument_with_clang {
        c_r.push(String::from("/Od"));
        c_r.push(String::from("-clang:-fprofile-instr-generate"));
        c_r.push(String::from("-clang:-fcoverage-mapping"));
        cpp_r.push(String::from("/Od"));
        cpp_r.push(String::from("-clang:-fprofile-instr-generate"));
        cpp_r.push(String::from("-clang:-fcoverage-mapping"));
    } else {
        c_o.push(String::from("/O2"));
        cpp_o.push(String::from("/O2"));
    }
    (c_r, c_o, cpp_r, cpp_o)
}

/// Builds `(c_required, c_optional, cpp_required, cpp_optional)` flags for Unix C17/C++17 compilers.
///
/// # Arguments
///
/// * `include_dir` - LLVM/MLIR header path returned by `llvm-config --includedir`.
/// * `instrument_with_clang` - `true` when compiling under Clang with `-fprofile-instr-generate -fcoverage-mapping`.
fn plan_unix_shim_flags(
    include_dir: &str,
    instrument_with_clang: bool,
) -> (Vec<String>, Vec<String>, Vec<String>, Vec<String>) {
    let opt_flag = if instrument_with_clang { "-O0" } else { "-O2" };
    let mut c_r = vec![
        String::from("-isystem"),
        String::from(include_dir),
        String::from("-Wall"),
        String::from("-Wextra"),
        String::from("-Wpedantic"),
        String::from("-Wconversion"),
        String::from("-Wstrict-prototypes"),
        String::from("-Werror"),
        String::from(opt_flag),
    ];
    let mut cpp_r = vec![
        String::from("-isystem"),
        String::from(include_dir),
        String::from("-Wall"),
        String::from("-Wextra"),
        String::from("-Wpedantic"),
        String::from("-Wconversion"),
        String::from("-Werror"),
        String::from("-fno-exceptions"),
        String::from("-fno-rtti"),
        String::from(opt_flag),
    ];
    if instrument_with_clang {
        c_r.push(String::from("-fprofile-instr-generate"));
        c_r.push(String::from("-fcoverage-mapping"));
        cpp_r.push(String::from("-fprofile-instr-generate"));
        cpp_r.push(String::from("-fcoverage-mapping"));
    }
    (
        c_r,
        vec![String::from("-std=c17")],
        cpp_r,
        vec![String::from("-std=c++17")],
    )
}

/// Plans compilation specs for `csrc/llvm_mlir_shim.c` and `csrc/llvm_global_shim.cpp`.
///
/// When `coverage` is [`CoverageInstrumentation::Enabled`] and `coverage_clang` supplies a verified
/// Clang pair matching `rustc`'s LLVM major version, both shims are compiled at `-O0` / `/Od` with
/// `-fprofile-instr-generate` and `-fcoverage-mapping`.
///
/// # Arguments
///
/// * `include_dir` - LLVM/MLIR header path returned by `llvm-config --includedir`.
/// * `target_env` - Cargo `CARGO_CFG_TARGET_ENV` (`"msvc"` vs Unix/GNU).
/// * `crt_mode` - Verified [`MsvcCrtLinkage`] mode.
/// * `coverage` - Active [`CoverageInstrumentation`] state.
/// * `coverage_clang` - Verified Clang compiler pair matching `rustc`'s LLVM major version (if available).
#[must_use]
pub fn plan_ffi_shim_compiles(
    include_dir: &str,
    target_env: &str,
    crt_mode: MsvcCrtLinkage,
    coverage: CoverageInstrumentation,
    coverage_clang: Option<&CoverageClangPair>,
) -> [ShimCompileSpec; 2] {
    let instrument_with_clang =
        coverage == CoverageInstrumentation::Enabled && coverage_clang.is_some();
    let c_override = if instrument_with_clang {
        coverage_clang.map(|p| p.c_compiler.clone())
    } else {
        None
    };
    let cpp_override = if instrument_with_clang {
        coverage_clang.map(|p| p.cpp_compiler.clone())
    } else {
        None
    };
    let (c_req, c_opt, cpp_req, cpp_opt) = if target_env == "msvc" {
        plan_msvc_shim_flags(include_dir, instrument_with_clang)
    } else {
        plan_unix_shim_flags(include_dir, instrument_with_clang)
    };
    [
        ShimCompileSpec {
            source_file: "csrc/llvm_mlir_shim.c",
            archive_name: "coblang_llvm_mlir_shim",
            language: FfiShimLanguage::C17,
            crt_mode,
            compiler_override: c_override,
            required_flags: c_req,
            optional_flags: c_opt,
        },
        ShimCompileSpec {
            source_file: "csrc/llvm_global_shim.cpp",
            archive_name: "coblang_llvm_global_shim",
            language: FfiShimLanguage::Cpp17,
            crt_mode,
            compiler_override: cpp_override,
            required_flags: cpp_req,
            optional_flags: cpp_opt,
        },
    ]
}

/// Host environment, filesystem, process, and diagnostic interface for `coblang-mlir-ffi/build.rs`.
pub trait BuildScriptHost {
    /// Looks up environment variable `key`.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name.
    fn env_var(&self, key: &str) -> Option<String>;

    /// Executes `program` with `args` and returns trimmed UTF-8 standard output.
    ///
    /// # Arguments
    ///
    /// * `program` - Executable path or name.
    /// * `args` - Command-line arguments.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::UnsupportedToolchain`] if `program` cannot be spawned or exits non-zero.
    fn run_command(&self, program: &Path, args: &[&str]) -> Result<String>;

    /// Enumerates sorted filenames inside directory `dir`.
    ///
    /// # Arguments
    ///
    /// * `dir` - Directory path to read.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if `dir` cannot be opened.
    fn read_dir_names(&self, dir: &Path) -> Result<Vec<String>>;

    /// Returns `true` when `path` exists as a regular file.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate file path.
    fn is_file(&self, path: &Path) -> bool;

    /// Returns `true` when `path` exists as a directory.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate directory path.
    fn is_dir(&self, path: &Path) -> bool;

    /// Emits a `cargo:...` directive line to stdout.
    ///
    /// # Arguments
    ///
    /// * `line` - Complete directive line without trailing newline.
    fn emit_cargo_line(&mut self, line: &str);

    /// Writes a human-readable build failure message to stderr.
    ///
    /// # Arguments
    ///
    /// * `message` - Diagnostic message text.
    fn write_error(&mut self, message: &str);
}

/// Production [`BuildScriptHost`] backed by `std::env`, `std::fs`, `std::process::Command`, and stdio.
#[derive(Debug, Clone, Copy, Default)]
pub struct RealBuildScriptHost;

impl BuildScriptHost for RealBuildScriptHost {
    /// Reads `key` from `std::env::var`.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name.
    fn env_var(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }

    /// Runs `program` via [`run_process_trimmed`].
    ///
    /// # Arguments
    ///
    /// * `program` - Executable path or name.
    /// * `args` - Command-line arguments.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::UnsupportedToolchain`] on spawn or exit failure.
    fn run_command(&self, program: &Path, args: &[&str]) -> Result<String> {
        run_process_trimmed(program, args)
    }

    /// Reads sorted entry names via [`list_directory_filenames`].
    ///
    /// # Arguments
    ///
    /// * `dir` - Directory path to enumerate.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError`] if `fs::read_dir` fails.
    fn read_dir_names(&self, dir: &Path) -> Result<Vec<String>> {
        list_directory_filenames(dir)
    }

    /// Checks `path.is_file()`.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate file path.
    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    /// Checks `path.is_dir()`.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate directory path.
    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    /// Prints `line` to Cargo stdout.
    ///
    /// # Arguments
    ///
    /// * `line` - Cargo directive line.
    fn emit_cargo_line(&mut self, line: &str) {
        println!("{line}");
    }

    /// Prints `message` to Cargo stderr.
    ///
    /// # Arguments
    ///
    /// * `message` - Error description.
    fn write_error(&mut self, message: &str) {
        eprintln!("coblang-mlir-ffi build error: {message}");
    }
}

/// Executes `program` with `args` and returns trimmed UTF-8 standard output.
///
/// # Arguments
///
/// * `program` - Executable path.
/// * `args` - Command-line flags passed to `program`.
///
/// # Errors
///
/// Returns [`CoblangError::UnsupportedToolchain`] if `program` fails to spawn or exits non-zero.
pub fn run_process_trimmed(program: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new(program).args(args).output().map_err(|err| {
        CoblangError::UnsupportedToolchain {
            requested: program.display().to_string(),
            reason: err.to_string(),
        }
    })?;
    if !output.status.success() {
        return Err(CoblangError::UnsupportedToolchain {
            requested: program.display().to_string(),
            reason: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Lists sorted entry filenames inside `dir`.
///
/// # Arguments
///
/// * `dir` - Directory path to enumerate.
///
/// # Errors
///
/// Returns [`CoblangError`] if `fs::read_dir(dir)` fails.
pub fn list_directory_filenames(dir: &Path) -> Result<Vec<String>> {
    let entries = fs::read_dir(dir)?;
    let mut names: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}

/// Captures [`ToolchainEnvInputs`] from a [`BuildScriptHost`].
///
/// # Arguments
///
/// * `host` - Active [`BuildScriptHost`] providing environment lookups.
#[must_use]
pub fn capture_toolchain_env_inputs(host: &dyn BuildScriptHost) -> ToolchainEnvInputs {
    let opt_path = |key: &str| host.env_var(key).map(PathBuf::from);
    ToolchainEnvInputs {
        feature_20: host.env_var("CARGO_FEATURE_MLIR_20").is_some()
            || host.env_var("CARGO_FEATURE_LLVM_20").is_some(),
        feature_23: host.env_var("CARGO_FEATURE_MLIR_23").is_some()
            || host.env_var("CARGO_FEATURE_LLVM_23").is_some(),
        explicit_version: host.env_var("COBLANG_LLVM_VERSION"),
        mlir_200_prefix: opt_path("MLIR_SYS_200_PREFIX"),
        llvm_201_prefix: opt_path("LLVM_SYS_201_PREFIX"),
        tablegen_200_prefix: opt_path("TABLEGEN_200_PREFIX"),
        mlir_230_prefix: opt_path("MLIR_SYS_230_PREFIX"),
        llvm_231_prefix: opt_path("LLVM_SYS_231_PREFIX"),
        tablegen_230_prefix: opt_path("TABLEGEN_230_PREFIX"),
    }
}

/// Probes candidate `llvm-config` paths via `host` and returns `(llvm_config, version, include_dir)`.
///
/// # Arguments
///
/// * `host` - Active [`BuildScriptHost`].
/// * `candidates` - Ordered `llvm-config` candidate paths to probe.
/// * `requested` - Optional required [`LlvmToolchainVersion`].
///
/// # Errors
///
/// Returns [`CoblangError::UnsupportedToolchain`] if no candidate matches `20` or `23` with `mlir-c/IR.h`.
pub fn locate_toolchain_with_host(
    host: &dyn BuildScriptHost,
    candidates: &[PathBuf],
    requested: Option<LlvmToolchainVersion>,
) -> Result<(PathBuf, LlvmToolchainVersion, String)> {
    let mut diagnostics = Vec::new();
    for candidate in candidates {
        let Ok(raw_ver) = host.run_command(candidate, &["--version"]) else {
            continue;
        };
        match validate_probed_version(&raw_ver, requested) {
            Ok(ver) => {
                let inc = host.run_command(candidate, &["--includedir"])?;
                if host.is_file(&Path::new(&inc).join("mlir-c").join("IR.h")) {
                    return Ok((candidate.clone(), ver, inc));
                }
                diagnostics.push(format!(
                    "{} ({}) missing `{inc}/mlir-c/IR.h`",
                    candidate.display(),
                    raw_ver.trim()
                ));
            }
            Err(err) => diagnostics.push(format!("{}: {err}", candidate.display())),
        }
    }

    let req_label = requested.map_or("20 or 23", LlvmToolchainVersion::as_str);
    let detail = if diagnostics.is_empty() {
        String::from(
            "no `llvm-config` found; set `MLIR_SYS_200_PREFIX` (LLVM/MLIR 20) or `MLIR_SYS_230_PREFIX` (LLVM/MLIR 23)",
        )
    } else {
        diagnostics.join("; ")
    };
    Err(CoblangError::UnsupportedToolchain {
        requested: String::from(req_label),
        reason: detail,
    })
}

/// Resolves a Clang C/C++ compiler pair matching `rustc`'s `LLVM version` when coverage is active.
///
/// # Arguments
///
/// * `host` - Active [`BuildScriptHost`].
/// * `target_env` - Cargo `CARGO_CFG_TARGET_ENV`.
/// * `llvm_config` - Selected `llvm-config` path.
/// * `coverage` - Active [`CoverageInstrumentation`] state.
#[must_use]
pub fn resolve_coverage_clang_pair(
    host: &dyn BuildScriptHost,
    target_env: &str,
    llvm_config: &Path,
    coverage: CoverageInstrumentation,
) -> Option<CoverageClangPair> {
    if coverage == CoverageInstrumentation::Disabled {
        return None;
    }
    let rustc_bin = host
        .env_var("RUSTC")
        .unwrap_or_else(|| String::from("rustc"));
    let rustc_vv = host.run_command(Path::new(&rustc_bin), &["-vV"]).ok()?;
    let expected_major = parse_rustc_llvm_major(&rustc_vv)?;
    let custom_dir = host
        .env_var("COBLANG_COVERAGE_CLANG_DIR")
        .map(PathBuf::from);
    for pair in candidate_coverage_clang_pairs(
        target_env,
        expected_major,
        custom_dir.as_deref(),
        llvm_config,
    ) {
        let Ok(c_ver) = host.run_command(&pair.c_compiler, &["--version"]) else {
            continue;
        };
        if !clang_output_matches_major(&c_ver, expected_major) {
            continue;
        }
        let Ok(cpp_ver) = host.run_command(&pair.cpp_compiler, &["--version"]) else {
            continue;
        };
        if clang_output_matches_major(&cpp_ver, expected_major) {
            return Some(pair);
        }
    }
    None
}

/// Returns architecture-compatible fallback library directories (`/opt/homebrew/lib` vs `/usr/local/lib`).
///
/// Prevents Apple Silicon `/opt/homebrew/lib` (`arm64`) archives from poisoning `x86_64-apple-darwin`
/// cross-links under Apple's `ld-prime` linker, and prevents Intel `/usr/local/lib` archives from
/// shadowing `aarch64-apple-darwin` native links.
///
/// # Arguments
///
/// * `target_arch` - Cargo `CARGO_CFG_TARGET_ARCH` string (`"x86_64"`, `"aarch64"`, or `""`).
#[must_use]
pub fn fallback_unix_lib_dirs_for_arch(target_arch: &str) -> &'static [&'static str] {
    match target_arch {
        "x86_64" => &["/usr/local/lib"],
        "aarch64" => &["/opt/homebrew/lib"],
        _ => &["/opt/homebrew/lib", "/usr/local/lib"],
    }
}

/// Builds all `cargo:rustc-link-lib` and `cargo:rustc-link-search` lines for MLIR, LLVM, and C++ stdlib.
///
/// # Arguments
///
/// * `host` - Active [`BuildScriptHost`].
/// * `llvm_config` - Verified `llvm-config` path.
/// * `lib_dir` - Library directory returned by `llvm-config --libdir`.
/// * `lib_dir_names` - Sorted filenames inside `lib_dir`.
/// * `link_mode` - Selected [`LlvmLinkMode`].
/// * `target_os` - Cargo `CARGO_CFG_TARGET_OS`.
/// * `target_env` - Cargo `CARGO_CFG_TARGET_ENV`.
///
/// # Errors
///
/// Returns [`CoblangError`] if `llvm-config --libnames` or `--system-libs` fails.
pub fn plan_mlir_and_llvm_link_directives(
    host: &dyn BuildScriptHost,
    llvm_config: &Path,
    lib_dir: &Path,
    lib_dir_names: &[String],
    link_mode: LlvmLinkMode,
    target_os: &str,
    target_env: &str,
) -> Result<Vec<String>> {
    let mut out = Vec::new();
    out.push(format!(
        "cargo:rustc-link-search=native={}",
        lib_dir.display()
    ));
    let target_arch = host.env_var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    for brew_candidate in fallback_unix_lib_dirs_for_arch(&target_arch) {
        if host.is_dir(Path::new(brew_candidate)) {
            out.push(format!("cargo:rustc-link-search=native={brew_candidate}"));
        }
    }

    match link_mode {
        LlvmLinkMode::Static => {
            for name in lib_dir_names {
                if (name.starts_with("libMLIR") || name.starts_with("MLIR"))
                    && let Some(stem) = parse_static_archive_stem(name)
                    && should_link_mlir_static_stem(stem)
                {
                    out.push(format!("cargo:rustc-link-lib=static={stem}"));
                }
            }
        }
        LlvmLinkMode::CapiStaticPlusShared => {
            for name in lib_dir_names {
                if name.starts_with("libMLIRCAPI")
                    && let Some(stem) = parse_static_archive_stem(name)
                    && should_link_mlir_static_stem(stem)
                {
                    out.push(format!("cargo:rustc-link-lib=static={stem}"));
                }
            }
            out.push(String::from("cargo:rustc-link-lib=MLIR"));
        }
        LlvmLinkMode::Shared => {
            out.push(String::from("cargo:rustc-link-lib=MLIR"));
            out.push(String::from("cargo:rustc-link-lib=MLIR-C"));
        }
    }

    let mode_flag = link_mode.llvm_config_flag();
    let mut libname_args = Vec::with_capacity(2 + REQUIRED_LLVM_COMPONENTS.len());
    libname_args.push(mode_flag);
    libname_args.push("--libnames");
    libname_args.extend_from_slice(&REQUIRED_LLVM_COMPONENTS);
    let libnames = host.run_command(llvm_config, &libname_args)?;
    for token in tokenize_llvm_config_words(&libnames) {
        match link_mode {
            LlvmLinkMode::Static => {
                if let Some(stem) = parse_static_archive_stem(&token) {
                    out.push(format!("cargo:rustc-link-lib=static={stem}"));
                }
            }
            LlvmLinkMode::CapiStaticPlusShared | LlvmLinkMode::Shared => {
                if let Some(stem) = parse_shared_library_stem(&token) {
                    out.push(format!("cargo:rustc-link-lib={stem}"));
                }
            }
        }
    }

    if link_mode == LlvmLinkMode::Static {
        let mut syslib_args = Vec::with_capacity(2 + REQUIRED_LLVM_COMPONENTS.len());
        syslib_args.push(mode_flag);
        syslib_args.push("--system-libs");
        syslib_args.extend_from_slice(&REQUIRED_LLVM_COMPONENTS);
        let sys_libs = host.run_command(llvm_config, &syslib_args)?;
        let parsed_sys = parse_system_lib_directives(&sys_libs);
        for search_dir in parsed_sys.search_dirs {
            out.push(format!(
                "cargo:rustc-link-search=native={}",
                search_dir.display()
            ));
        }
        for lib in parsed_sys.link_libs {
            out.push(format!("cargo:rustc-link-lib={lib}"));
        }
    }

    if let Some(cxx) = cxx_stdlib_link_name(target_os, target_env) {
        out.push(format!("cargo:rustc-link-lib={cxx}"));
    }
    Ok(out)
}

/// Emits `cargo:rerun-if-*` and `cargo::rustc-check-cfg=cfg(coverage)` headers via `host`.
///
/// # Arguments
///
/// * `host` - Active [`BuildScriptHost`].
fn emit_build_rerun_and_cfg_headers(host: &mut dyn BuildScriptHost) {
    for rerun_file in [
        "build.rs",
        "src/toolchain_config.rs",
        "csrc/llvm_mlir_shim.c",
        "csrc/llvm_global_shim.cpp",
    ] {
        host.emit_cargo_line(&format!("cargo:rerun-if-changed={rerun_file}"));
    }
    host.emit_cargo_line("cargo::rustc-check-cfg=cfg(coverage)");
    for var in [
        "COBLANG_LLVM_VERSION",
        "MLIR_SYS_200_PREFIX",
        "LLVM_SYS_201_PREFIX",
        "TABLEGEN_200_PREFIX",
        "MLIR_SYS_230_PREFIX",
        "LLVM_SYS_231_PREFIX",
        "TABLEGEN_230_PREFIX",
        "LLVM_LINK_SHARED",
        "LLVM_LINK_STATIC",
        "CARGO_LLVM_COV",
        "COBLANG_COVERAGE_CLANG_DIR",
    ] {
        host.emit_cargo_line(&format!("cargo:rerun-if-env-changed={var}"));
    }
}

/// Runs the complete `coblang-mlir-ffi` build-script workflow against `host` and `compile_shim`.
///
/// # Arguments
///
/// * `host` - Active [`BuildScriptHost`].
/// * `compile_shim` - Callback compiling each [`ShimCompileSpec`] before link flags are emitted.
///
/// # Errors
///
/// Returns [`CoblangError`] if toolchain discovery, MSVC CRT verification, or `llvm-config` queries fail.
pub fn try_run_mlir_ffi_build_with_host(
    host: &mut dyn BuildScriptHost,
    compile_shim: &mut dyn FnMut(&ShimCompileSpec),
) -> Result<()> {
    emit_build_rerun_and_cfg_headers(host);

    let inputs = capture_toolchain_env_inputs(host);
    let requested = resolve_requested_version(&inputs)?;
    let candidates = candidate_llvm_config_paths(&inputs, requested);
    let (llvm_config, _detected, include_dir) =
        locate_toolchain_with_host(host, &candidates, requested)?;

    let lib_dir_str = host.run_command(&llvm_config, &["--libdir"])?;
    let cxxflags = host.run_command(&llvm_config, &["--cxxflags"])?;
    let lib_dir = Path::new(&lib_dir_str);
    let lib_dir_names = host.read_dir_names(lib_dir).unwrap_or_default();
    let borrowed_names: Vec<&str> = lib_dir_names.iter().map(String::as_str).collect();

    let profile = host.env_var("PROFILE").unwrap_or_default();
    let target_os = host.env_var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = host.env_var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_features = host.env_var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
    let cargo_crt_static = target_features.split(',').any(|f| f == "crt-static");
    let link_override = if host.env_var("LLVM_LINK_SHARED").is_some() {
        LlvmLinkOverride::ForceShared
    } else if host.env_var("LLVM_LINK_STATIC").is_some() {
        LlvmLinkOverride::ForceStatic
    } else {
        LlvmLinkOverride::Auto
    };
    let link_mode = classify_llvm_link_mode(link_override, &profile, &target_os, &borrowed_names);
    let crt_mode =
        verify_msvc_crt_compatibility(&target_env, cargo_crt_static, &cxxflags, &lib_dir_str)?;

    let cov_env = host.env_var("CARGO_LLVM_COV");
    let cfg_cov = host.env_var("CARGO_CFG_COVERAGE");
    let coverage = CoverageInstrumentation::from_env_values(cov_env.as_deref(), cfg_cov.as_deref());
    let cov_clang = resolve_coverage_clang_pair(host, &target_env, &llvm_config, coverage);

    // Compile C/C++ shims BEFORE emitting static MLIR/LLVM archive flags so single-pass ELF
    // linkers resolve shim symbol references against subsequent `-lMLIR*` and `-lLLVM*` archives.
    for spec in plan_ffi_shim_compiles(
        &include_dir,
        &target_env,
        crt_mode,
        coverage,
        cov_clang.as_ref(),
    ) {
        compile_shim(&spec);
    }

    for line in plan_mlir_and_llvm_link_directives(
        host,
        &llvm_config,
        lib_dir,
        &lib_dir_names,
        link_mode,
        &target_os,
        &target_env,
    )? {
        host.emit_cargo_line(&line);
    }
    Ok(())
}

/// Converts [`try_run_mlir_ffi_build_with_host`] outcomes into a Cargo [`ExitCode`], reporting errors via `host`.
///
/// # Arguments
///
/// * `host` - Active [`BuildScriptHost`].
/// * `compile_shim` - Callback compiling each [`ShimCompileSpec`].
pub fn execute_mlir_ffi_build_script_with_host(
    host: &mut dyn BuildScriptHost,
    compile_shim: &mut dyn FnMut(&ShimCompileSpec),
) -> ExitCode {
    if let Err(err) = try_run_mlir_ffi_build_with_host(host, compile_shim) {
        host.write_error(&err.to_string());
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

/// Production entrypoint invoked by `crates/coblang-mlir-ffi/build.rs`.
///
/// # Arguments
///
/// * `compile_shim` - Callback compiling each [`ShimCompileSpec`] with `cc::Build`.
pub fn execute_mlir_ffi_build_script(compile_shim: &mut dyn FnMut(&ShimCompileSpec)) -> ExitCode {
    let mut host = RealBuildScriptHost;
    execute_mlir_ffi_build_script_with_host(&mut host, compile_shim)
}
