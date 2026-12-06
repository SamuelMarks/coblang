//! Pure-safe LLVM/MLIR 20 & 23 toolchain selection and `llvm-config` link-directive parsers.

#![forbid(unsafe_code)]

use std::path::PathBuf;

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

/// Selects the optimal [`LlvmLinkMode`] given environment overrides, Cargo profile, target OS, and `--libdir` filenames.
///
/// Recognizes both Unix `libMLIR*.a` and MSVC unprefixed `MLIR*.lib` static archives.
///
/// # Arguments
///
/// * `force_shared` - `true` when `LLVM_LINK_SHARED` is set.
/// * `force_static` - `true` when `LLVM_LINK_STATIC` is set.
/// * `profile` - Cargo `PROFILE` string (`"debug"` or `"release"`).
/// * `target_os` - Cargo `CARGO_CFG_TARGET_OS` string.
/// * `lib_dir_filenames` - Filenames present inside `llvm-config --libdir`.
#[must_use]
pub fn classify_llvm_link_mode(
    force_shared: bool,
    force_static: bool,
    profile: &str,
    target_os: &str,
    lib_dir_filenames: &[&str],
) -> LlvmLinkMode {
    if force_shared {
        return LlvmLinkMode::Shared;
    }
    if !force_static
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
    match raw_path.rfind(['/', '\\']) {
        Some(idx) => {
            let parent = raw_path.get(..idx).filter(|p| !p.is_empty());
            let file = raw_path.get(idx + 1..).unwrap_or("");
            (parent, file)
        }
        None => (None, raw_path),
    }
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
                expected_crt: expected.cl_flag(),
                detected_crt: String::from(raw_flag),
                library_path: String::from(lib_dir_display),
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
