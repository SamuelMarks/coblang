//! Build script discovering LLVM/MLIR 20 or 23, compiling C/C++ shims, and emitting link flags.

#![forbid(unsafe_code)]

/// Shared pure-safe toolchain discovery, shim-flag planning, and `llvm-config` output parsers.
#[path = "src/toolchain_config.rs"]
pub mod toolchain_config;

use std::process::ExitCode;

use toolchain_config::{ShimCompileSpec, execute_mlir_ffi_build_script};

/// Compiles one C17 or C++17 FFI shim archive using `cc::Build` according to `spec`.
///
/// # Arguments
///
/// * `spec` - Pre-computed [`ShimCompileSpec`] describing source file, CRT mode, compiler, and flags.
fn compile_ffi_shim(spec: &ShimCompileSpec) {
    let mut build = cc::Build::new();
    build
        .set_envs_snapshot(spec.sanitized_env_vars(std::env::vars_os()))
        .cpp(spec.is_cpp())
        .file(spec.source_file)
        .static_crt(spec.use_static_crt());
    let default_compiler = build.get_compiler().path().to_path_buf();
    build.compiler(spec.effective_compiler(&default_compiler));
    for flag in &spec.required_flags {
        build.flag(flag);
    }
    for flag in &spec.optional_flags {
        build.flag_if_supported(flag);
    }
    build.compile(spec.archive_name);
}

/// Entrypoint invoked by Cargo prior to compiling `coblang-mlir-ffi`.
fn main() -> ExitCode {
    let mut runner = compile_ffi_shim;
    execute_mlir_ffi_build_script(&mut runner)
}
