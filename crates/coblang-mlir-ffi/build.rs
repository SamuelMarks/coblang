//! Build script discovering LLVM/MLIR 20 or 23, compiling `llvm_mlir_shim.c`, and emitting link flags.

#![forbid(unsafe_code)]

/// Shared pure-safe toolchain discovery and `llvm-config` output parsers.
#[allow(dead_code)]
#[path = "src/toolchain_config.rs"]
pub mod toolchain_config;

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use coblang_common::{CoblangError, LlvmToolchainVersion, MsvcCrtLinkage, Result};
use toolchain_config::{
    LlvmLinkMode, REQUIRED_LLVM_COMPONENTS, ToolchainEnvInputs, candidate_llvm_config_paths,
    classify_llvm_link_mode, cxx_stdlib_link_name, parse_shared_library_stem,
    parse_static_archive_stem, parse_system_lib_directives, resolve_requested_version,
    should_link_mlir_static_stem, tokenize_llvm_config_words, validate_probed_version,
    verify_msvc_crt_compatibility,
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
    println!("cargo:rerun-if-changed=csrc/llvm_global_shim.cpp");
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
    let cxxflags = run_llvm_config(&llvm_config, &["--cxxflags"])?;
    let link_mode = detect_link_mode(Path::new(&lib_dir));

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_features = env::var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
    let cargo_crt_static = target_features.split(',').any(|f| f == "crt-static");
    let crt_mode =
        verify_msvc_crt_compatibility(&target_env, cargo_crt_static, &cxxflags, &lib_dir)?;

    // Compile the C shim BEFORE emitting static MLIR/LLVM archive flags so single-pass ELF
    // linkers resolve shim references against the subsequent `-lMLIR*` and `-lLLVM*` archives.
    let mut shim_build = cc::Build::new();
    shim_build
        .file("csrc/llvm_mlir_shim.c")
        .include(&include_dir)
        .warnings(false);
    if target_env == "msvc" {
        shim_build
            .static_crt(crt_mode == MsvcCrtLinkage::StaticMt)
            .flag_if_supported("/std:c17")
            .flag_if_supported("/O2")
            .flag_if_supported("/Gy")
            .flag_if_supported("/Gw")
            .flag_if_supported("/Brepro")
            .flag_if_supported("/Zc:preprocessor");
    }
    shim_build.compile("coblang_llvm_mlir_shim");

    let mut cpp_shim_build = cc::Build::new();
    cpp_shim_build
        .cpp(true)
        .file("csrc/llvm_global_shim.cpp")
        .include(&include_dir)
        .warnings(false);
    if target_env == "msvc" {
        cpp_shim_build
            .static_crt(crt_mode == MsvcCrtLinkage::StaticMt)
            .flag_if_supported("/std:c++17")
            .flag_if_supported("/EHs-c-")
            .flag_if_supported("/GR-")
            .flag_if_supported("/O2")
            .flag_if_supported("/Gy")
            .flag_if_supported("/Gw")
            .flag_if_supported("/Brepro")
            .flag_if_supported("/Zc:preprocessor");
    } else {
        cpp_shim_build
            .flag_if_supported("-std=c++17")
            .flag_if_supported("-fno-exceptions")
            .flag_if_supported("-fno-rtti")
            .flag_if_supported("-O2");
    }
    cpp_shim_build.compile("coblang_llvm_global_shim");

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
    let profile = env::var("PROFILE").unwrap_or_default();
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let owned_names: Vec<String> = fs::read_dir(lib_dir).map_or_default(|entries| {
        entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect()
    });
    let borrowed: Vec<&str> = owned_names.iter().map(String::as_str).collect();
    classify_llvm_link_mode(
        env::var_os("LLVM_LINK_SHARED").is_some(),
        env::var_os("LLVM_LINK_STATIC").is_some(),
        &profile,
        &target_os,
        &borrowed,
    )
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
                    && should_link_mlir_static_stem(stem)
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
                    && should_link_mlir_static_stem(stem)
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
    let mut libname_args = Vec::with_capacity(2 + REQUIRED_LLVM_COMPONENTS.len());
    libname_args.push(mode_flag);
    libname_args.push("--libnames");
    libname_args.extend_from_slice(&REQUIRED_LLVM_COMPONENTS);
    let libnames = run_llvm_config(llvm_config, &libname_args)?;
    for token in tokenize_llvm_config_words(&libnames) {
        match link_mode {
            LlvmLinkMode::Static => {
                if let Some(stem) = parse_static_archive_stem(&token) {
                    println!("cargo:rustc-link-lib=static={stem}");
                }
            }
            LlvmLinkMode::CapiStaticPlusShared | LlvmLinkMode::Shared => {
                if let Some(stem) = parse_shared_library_stem(&token) {
                    println!("cargo:rustc-link-lib={stem}");
                }
            }
        }
    }

    if link_mode == LlvmLinkMode::Static {
        let mut syslib_args = Vec::with_capacity(2 + REQUIRED_LLVM_COMPONENTS.len());
        syslib_args.push(mode_flag);
        syslib_args.push("--system-libs");
        syslib_args.extend_from_slice(&REQUIRED_LLVM_COMPONENTS);
        let sys_libs = run_llvm_config(llvm_config, &syslib_args)?;
        let parsed_sys = parse_system_lib_directives(&sys_libs);
        for search_dir in parsed_sys.search_dirs {
            println!("cargo:rustc-link-search=native={}", search_dir.display());
        }
        for lib in parsed_sys.link_libs {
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
