//! Pure-safe Binaryen `wasm-opt` post-link WebAssembly binary optimizer discovery and invocation builder.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::{Path, PathBuf};
use std::process::Command;

use coblang_common::{
    CoblangError, OptimizationLevel, Result, TargetOsFamily, WasmFeatureSet, WasmOptMode,
};

use crate::linker::format_combined_command_error;
use crate::wasm_linker::{WasmFsProbe, split_host_path_list};

/// Complete specification for invoking Binaryen `wasm-opt` on a linked `.wasm` artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmOptSpec {
    /// Executable path to `wasm-opt` / `wasm-opt.exe`.
    pub wasm_opt_bin: PathBuf,
    /// Input `.wasm` module path.
    pub input_wasm: PathBuf,
    /// Destination `.wasm` module path (may equal `input_wasm` for in-place optimization).
    pub output_wasm: PathBuf,
    /// Active optimization level (`O1`..`Oz`; returns `None` from [`Self::opt_flag`] at `O0`).
    pub opt_level: OptimizationLevel,
    /// Active WebAssembly ISA feature set mapped to `--enable-*` Binaryen flags.
    pub features: WasmFeatureSet,
    /// Preserve DWARF debug sections and function names (`--debuginfo` when `-g` is active).
    pub preserve_debug_info: bool,
    /// Iterate passes to fixed-point convergence (`--converge`, automatically enabled at `O3` and `Oz`).
    pub converge: bool,
}

impl WasmOptSpec {
    /// Maps `self.opt_level` to its Binaryen optimization flag (`None` at `-O0`).
    #[must_use]
    pub const fn opt_flag(&self) -> Option<&'static str> {
        match self.opt_level {
            OptimizationLevel::O0 => None,
            OptimizationLevel::O1 => Some("-O1"),
            OptimizationLevel::O2 => Some("-O2"),
            OptimizationLevel::O3 => Some("-O3"),
            OptimizationLevel::Os => Some("-Os"),
            OptimizationLevel::Oz => Some("-Oz"),
        }
    }

    /// Builds the complete Binaryen `wasm-opt` CLI argument vector, or returns `None` when `opt_level == O0`.
    #[must_use]
    pub fn build_args(&self) -> Option<Vec<String>> {
        let level_flag = self.opt_flag()?;
        let mut args = vec![String::from(level_flag)];
        if self.converge
            || matches!(
                self.opt_level,
                OptimizationLevel::O3 | OptimizationLevel::Oz
            )
        {
            args.push(String::from("--converge"));
        }
        if self.preserve_debug_info {
            args.push(String::from("--debuginfo"));
        } else if matches!(
            self.opt_level,
            OptimizationLevel::Os | OptimizationLevel::Oz
        ) {
            args.push(String::from("--strip-debug"));
            args.push(String::from("--strip-producers"));
        }
        for feat_flag in self.features.to_wasm_opt_flags() {
            args.push(String::from(feat_flag));
        }
        args.push(self.input_wasm.to_string_lossy().into_owned());
        args.push(String::from("-o"));
        args.push(self.output_wasm.to_string_lossy().into_owned());
        Some(args)
    }
}

/// Discovers `wasm-opt` / `wasm-opt.exe` across `COBLANG_WASM_OPT`, sibling SDK `bin/`, `.wasm-cache/`, and `PATH`.
///
/// # Arguments
///
/// * `coblang_exe` - Optional running `coblang` binary path for sibling SDK `bin/` lookup.
/// * `host_os` - Host [`TargetOsFamily`] (`Windows` appends `.exe`).
/// * `env_lookup` - Environment variable reader callback.
/// * `fs_probe` - Filesystem probe implementation.
#[must_use]
pub fn discover_wasm_opt(
    coblang_exe: Option<&Path>,
    host_os: TargetOsFamily,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    fs_probe: &dyn WasmFsProbe,
) -> Option<PathBuf> {
    if let Some(env_bin) = env_lookup("COBLANG_WASM_OPT").filter(|v| !v.trim().is_empty()) {
        let p = PathBuf::from(env_bin.trim());
        if fs_probe.is_file(&p) {
            return Some(p);
        }
    }

    let bin_name = if host_os == TargetOsFamily::Windows {
        "wasm-opt.exe"
    } else {
        "wasm-opt"
    };
    let mut candidates = Vec::new();
    if let Some(exe) = coblang_exe
        && let Some(bin_dir) = exe.parent()
    {
        candidates.push(bin_dir.join(bin_name));
    }
    if let Some(raw_path) = env_lookup("PATH") {
        for dir in split_host_path_list(&raw_path, host_os) {
            candidates.push(dir.join(bin_name));
        }
    }
    candidates.into_iter().find(|p| fs_probe.is_file(p))
}

/// Executes a [`WasmOptSpec`] via `std::process::Command` (no-op returning `Ok(false)` at `-O0`).
///
/// # Arguments
///
/// * `spec` - Complete [`WasmOptSpec`].
///
/// # Errors
///
/// Returns [`CoblangError::WasmOptimizerInvocation`] if spawning `spec.wasm_opt_bin` fails or exits non-zero.
pub fn invoke_wasm_opt(spec: &WasmOptSpec) -> Result<bool> {
    let Some(args) = spec.build_args() else {
        return Ok(false);
    };
    let tool_disp = spec.wasm_opt_bin.display().to_string();
    let output = Command::new(&spec.wasm_opt_bin)
        .args(&args)
        .output()
        .map_err(|err| CoblangError::WasmOptimizerInvocation {
            tool_bin: PathBuf::from(tool_disp.clone()),
            exit_code: coblang_common::ProcessExitStatus::Unavailable,
            stderr: err.to_string(),
        })?;
    if !output.status.success() {
        return Err(CoblangError::WasmOptimizerInvocation {
            tool_bin: PathBuf::from(tool_disp),
            exit_code: coblang_common::ProcessExitStatus::from_option(output.status.code()),
            stderr: format_combined_command_error(&output.stdout, &output.stderr),
        });
    }
    Ok(true)
}

/// Post-link Binaryen `wasm-opt` request options evaluated by [`maybe_run_wasm_opt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WasmOptRunRequest<'a> {
    /// Requested [`WasmOptMode`] (`Disabled`, `Auto`, or `Required`).
    pub mode: WasmOptMode,
    /// Linked `.wasm` artifact path optimized in place.
    pub wasm_path: &'a Path,
    /// Active [`OptimizationLevel`].
    pub opt_level: OptimizationLevel,
    /// Active [`WasmFeatureSet`].
    pub features: WasmFeatureSet,
    /// `true` when `-g` DWARF sections should be preserved (`--debuginfo`).
    pub preserve_debug_info: bool,
}

/// Evaluates [`WasmOptMode`] (`Disabled`, `Auto`, or `Required`) and runs Binaryen `wasm-opt` in place on `request.wasm_path`.
///
/// Returns `Ok(true)` when `wasm-opt` executed, `Ok(false)` when skipped (`Disabled`, `-O0`, or absent under `Auto`).
///
/// # Arguments
///
/// * `request` - Post-link [`WasmOptRunRequest`] mode, path, optimization level, features, and debuginfo policy.
/// * `coblang_exe` - Optional running `coblang` binary path.
/// * `host_os` - Host [`TargetOsFamily`].
/// * `env_lookup` - Environment variable reader callback.
/// * `fs_probe` - Filesystem probe implementation.
///
/// # Errors
///
/// Returns [`CoblangError::WasmOptimizerInvocation`] if `request.mode == Required` and `wasm-opt` cannot be found,
/// or if `wasm-opt` exits non-zero.
pub fn maybe_run_wasm_opt(
    request: &WasmOptRunRequest<'_>,
    coblang_exe: Option<&Path>,
    host_os: TargetOsFamily,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    fs_probe: &dyn WasmFsProbe,
) -> Result<bool> {
    let WasmOptRunRequest {
        mode,
        wasm_path,
        opt_level,
        features,
        preserve_debug_info,
    } = *request;
    if mode == WasmOptMode::Disabled || opt_level == OptimizationLevel::O0 {
        return Ok(false);
    }
    let Some(wasm_opt_bin) = discover_wasm_opt(coblang_exe, host_os, env_lookup, fs_probe) else {
        if mode == WasmOptMode::Required {
            return Err(CoblangError::WasmOptimizerInvocation {
                tool_bin: PathBuf::from("wasm-opt"),
                exit_code: coblang_common::ProcessExitStatus::Unavailable,
                stderr: String::from(
                    "`-fwasm-opt` requested, but Binaryen `wasm-opt` was not found on `PATH` or `COBLANG_WASM_OPT`",
                ),
            });
        }
        return Ok(false);
    };
    let spec = WasmOptSpec {
        wasm_opt_bin,
        input_wasm: wasm_path.to_path_buf(),
        output_wasm: wasm_path.to_path_buf(),
        opt_level,
        features,
        preserve_debug_info,
        converge: matches!(opt_level, OptimizationLevel::O3 | OptimizationLevel::Oz),
    };
    invoke_wasm_opt(&spec)
}
