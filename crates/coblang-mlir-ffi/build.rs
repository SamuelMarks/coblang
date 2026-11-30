//! Build script discovering LLVM/MLIR 20 or 23, compiling `llvm_mlir_shim.c`, and emitting link flags.

#![forbid(unsafe_code)]

/// Shared pure-safe toolchain discovery and `llvm-config` output parsers.
#[path = "src/toolchain_config.rs"]
pub mod toolchain_config;

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use coblang_common::{CoblangError, LlvmToolchainVersion, Result};
use toolchain_config::{
    LlvmLinkMode, ToolchainEnvInputs, candidate_llvm_config_paths, cxx_stdlib_link_name,
    parse_shared_library_stem, parse_static_archive_stem, parse_system_lib_tokens,
    resolve_requested_version, validate_probed_version,
};

/// Entrypoint invoked by Cargo prior to compiling `coblang-mlir-ffi`.
fn main() -> ExitCode {
    if let Err(err) = try_main() {
        eprintln!("coblang-mlir-ffi build error: {err}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

/// Discovers a compatible LLVM/MLIR 20 or 23 toolchain, builds the C shim, and emits Cargo directives.
///
/// # Errors
///
/// Returns [`CoblangError`] if no matching LLVM/MLIR 20 or 23 `llvm-config` and `mlir-c` headers exist.
fn try_main() -> Result<()> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/toolchain_config.rs");
    println!("cargo:rerun-if-changed=csrc/llvm_mlir_shim.c");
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
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }

    let inputs = ToolchainEnvInputs {
        feature_20: env::var_os("CARGO_FEATURE_MLIR_20").is_some()
            || env::var_os("CARGO_FEATURE_LLVM_20").is_some(),
        feature_23: env::var_os("CARGO_FEATURE_MLIR_23").is_some()
            || env::var_os("CARGO_FEATURE_LLVM_23").is_some(),
        explicit_version: env::var("COBLANG_LLVM_VERSION").ok(),
        mlir_200_prefix: env::var_os("MLIR_SYS_200_PREFIX").map(PathBuf::from),
        llvm_201_prefix: env::var_os("LLVM_SYS_201_PREFIX").map(PathBuf::from),
        tablegen_200_prefix: env::var_os("TABLEGEN_200_PREFIX").map(PathBuf::from),
        mlir_230_prefix: env::var_os("MLIR_SYS_230_PREFIX").map(PathBuf::from),
        llvm_231_prefix: env::var_os("LLVM_SYS_231_PREFIX").map(PathBuf::from),
        tablegen_230_prefix: env::var_os("TABLEGEN_230_PREFIX").map(PathBuf::from),
    };

    let requested = resolve_requested_version(&inputs)?;
    let (llvm_config, _detected) = locate_toolchain(&inputs, requested)?;

    let include_dir = run_llvm_config(&llvm_config, &["--includedir"])?;
    let lib_dir = run_llvm_config(&llvm_config, &["--libdir"])?;
    let link_mode = detect_link_mode(Path::new(&lib_dir));

    // Compile the C shim BEFORE emitting static MLIR/LLVM archive flags so single-pass ELF
    // linkers resolve shim references against the subsequent `-lMLIR*` and `-lLLVM*` archives.
    cc::Build::new()
        .file("csrc/llvm_mlir_shim.c")
        .include(&include_dir)
        .warnings(false)
        .compile("coblang_llvm_mlir_shim");

    for brew_candidate in ["/opt/homebrew/lib", "/usr/local/lib"] {
        if Path::new(brew_candidate).is_dir() {
            println!("cargo:rustc-link-search=native={brew_candidate}");
        }
    }
    println!("cargo:rustc-link-search=native={lib_dir}");

    emit_mlir_and_llvm_libs(&llvm_config, Path::new(&lib_dir), link_mode)?;
    Ok(())
}

/// Probes candidate `llvm-config` paths and returns the first toolchain with MLIR C headers.
///
/// # Arguments
///
/// * `inputs` - Captured [`ToolchainEnvInputs`].
/// * `requested` - Optional required [`LlvmToolchainVersion`].
///
/// # Errors
///
/// Returns [`CoblangError::UnsupportedToolchain`] if no candidate matches `20` or `23` with `mlir-c/IR.h`.
fn locate_toolchain(
    inputs: &ToolchainEnvInputs,
    requested: Option<LlvmToolchainVersion>,
) -> Result<(PathBuf, LlvmToolchainVersion)> {
    let mut diagnostics = Vec::new();
    for candidate in candidate_llvm_config_paths(inputs, requested) {
        let Ok(raw_ver) = run_llvm_config(&candidate, &["--version"]) else {
            continue;
        };
        match validate_probed_version(&raw_ver, requested) {
            Ok(ver) => {
                let inc = run_llvm_config(&candidate, &["--includedir"])?;
                if Path::new(&inc).join("mlir-c").join("IR.h").is_file() {
                    return Ok((candidate, ver));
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

/// Determines whether to link static MLIR/LLVM archives or shared libraries.
///
/// # Arguments
///
/// * `lib_dir` - Directory returned by `llvm-config --libdir`.
fn detect_link_mode(lib_dir: &Path) -> LlvmLinkMode {
    if env::var_os("LLVM_LINK_SHARED").is_some() {
        return LlvmLinkMode::Shared;
    }
    let profile = env::var("PROFILE").unwrap_or_default();
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if env::var_os("LLVM_LINK_STATIC").is_none()
        && profile != "release"
        && target_os == "macos"
        && lib_dir.join("libMLIR.dylib").is_file()
        && lib_dir.join("libLLVM.dylib").is_file()
        && lib_dir.join("libMLIRCAPIIR.a").is_file()
    {
        return LlvmLinkMode::CapiStaticPlusShared;
    }
    let has_static_mlir = fs::read_dir(lib_dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("libMLIR") && parse_static_archive_stem(n).is_some())
        })
    });
    if has_static_mlir {
        LlvmLinkMode::Static
    } else {
        LlvmLinkMode::Shared
    }
}

/// Emits `cargo:rustc-link-lib` directives for MLIR, LLVM, system libraries, and the C++ runtime.
///
/// # Arguments
///
/// * `llvm_config` - Verified `llvm-config` path.
/// * `lib_dir` - Library directory containing `libMLIR*` and `libLLVM*`.
/// * `link_mode` - Selected [`LlvmLinkMode`].
///
/// # Errors
///
/// Returns [`CoblangError`] if directory enumeration or `llvm-config` invocation fails.
fn emit_mlir_and_llvm_libs(
    llvm_config: &Path,
    lib_dir: &Path,
    link_mode: LlvmLinkMode,
) -> Result<()> {
    match link_mode {
        LlvmLinkMode::Static => {
            let mut mlir_stems = Vec::new();
            for entry in fs::read_dir(lib_dir)? {
                let entry = entry?;
                if let Some(name) = entry.path().file_name().and_then(OsStr::to_str)
                    && (name.starts_with("libMLIR") || name.starts_with("MLIR"))
                    && let Some(stem) = parse_static_archive_stem(name)
                {
                    mlir_stems.push(String::from(stem));
                }
            }
            mlir_stems.sort();
            for stem in mlir_stems {
                println!("cargo:rustc-link-lib=static={stem}");
            }
        }
        LlvmLinkMode::CapiStaticPlusShared => {
            let mut capi_stems = Vec::new();
            for entry in fs::read_dir(lib_dir)? {
                let entry = entry?;
                if let Some(name) = entry.path().file_name().and_then(OsStr::to_str)
                    && name.starts_with("libMLIRCAPI")
                    && let Some(stem) = parse_static_archive_stem(name)
                {
                    capi_stems.push(String::from(stem));
                }
            }
            capi_stems.sort();
            for stem in capi_stems {
                println!("cargo:rustc-link-lib=static={stem}");
            }
            println!("cargo:rustc-link-lib=MLIR");
        }
        LlvmLinkMode::Shared => {
            println!("cargo:rustc-link-lib=MLIR");
            println!("cargo:rustc-link-lib=MLIR-C");
        }
    }

    let mode_flag = link_mode.llvm_config_flag();
    let libnames = run_llvm_config(llvm_config, &[mode_flag, "--libnames"])?;
    for token in libnames.split_whitespace() {
        match link_mode {
            LlvmLinkMode::Static => {
                if let Some(stem) = parse_static_archive_stem(token) {
                    println!("cargo:rustc-link-lib=static={stem}");
                }
            }
            LlvmLinkMode::CapiStaticPlusShared | LlvmLinkMode::Shared => {
                if let Some(stem) = parse_shared_library_stem(token) {
                    println!("cargo:rustc-link-lib={stem}");
                }
            }
        }
    }

    if link_mode == LlvmLinkMode::Static {
        let sys_libs = run_llvm_config(llvm_config, &[mode_flag, "--system-libs"])?;
        for lib in parse_system_lib_tokens(&sys_libs) {
            println!("cargo:rustc-link-lib={lib}");
        }
    }

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if let Some(cxx) = cxx_stdlib_link_name(&target_os, &target_env) {
        println!("cargo:rustc-link-lib={cxx}");
    }
    Ok(())
}

/// Executes `llvm-config` with `args` and returns trimmed UTF-8 standard output.
///
/// # Arguments
///
/// * `llvm_config` - Path to `llvm-config`.
/// * `args` - Command-line flags passed to `llvm-config`.
///
/// # Errors
///
/// Returns [`CoblangError::UnsupportedToolchain`] if the command fails to spawn or exits non-zero.
fn run_llvm_config(llvm_config: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new(llvm_config)
        .args(args)
        .output()
        .map_err(|err| CoblangError::UnsupportedToolchain {
            requested: llvm_config.display().to_string(),
            reason: err.to_string(),
        })?;
    if !output.status.success() {
        return Err(CoblangError::UnsupportedToolchain {
            requested: llvm_config.display().to_string(),
            reason: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
