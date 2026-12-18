//! Clean-room Rust benchmarking tool comparing `coblang` (`-O2`, `-O3`) against `GnuCOBOL` (`cobc`) and GCC COBOL (`gcobol`).

#![forbid(
    unsafe_code,
    missing_docs,
    clippy::unwrap_used,
    clippy::unwrap_in_result,
    clippy::expect_used,
    clippy::panic,
    clippy::panic_in_result_fn,
    clippy::todo,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::dbg_macro,
    clippy::indexing_slicing,
    clippy::string_slice,
    clippy::fn_params_excessive_bools,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::wildcard_enum_match_arm
)]

use std::path::PathBuf;
use std::process::ExitCode;

/// Command-line argument parser and exit-code dispatcher for `coblang-bench`.
pub mod cli;
/// Strongly-typed benchmark domain newtypes, compiler slot enums, and telemetry records.
pub mod domain;
/// Enterprise-scale (`250k`-LOC copybook, 4-process `ISAM` WAL,
///
/// external `SORT` spill) stress suite (`--tier=enterprise`).
pub mod enterprise;
/// Pure-Rust RFC 1952 `gzip` (`DEFLATE` fixed-Huffman LZ77) `.wasm.gz` size measurement
///
/// engine.
pub mod gzip_size;
/// Exact-integer `hyperfine --export-json` v1/v2 parser built atop `coblang-xml-json`.
pub mod hyperfine_json;
/// GitHub-Flavored Markdown comparison table renderer, surgical marker splicer, and JSON exporter.
pub mod markdown;
/// Hexagonal filesystem, subprocess, and binary-discovery ports.
pub mod ports;
/// Lossless RFC 8259 JSON report deserializer and multi-platform release aggregation engine.
pub mod report_io;
/// Differential behavioral parity gate and `hyperfine` orchestration engine.
pub mod runner;
/// WebAssembly (`wasm32-wasip1`) JIT, Cranelift `.cwasm` AOT,
///
/// and `.wasm`/`.wasm.gz` size benchmark engine.
pub mod wasm_bench;

/// Compile-time [`coblang_common::TargetOsFamily`] of the active benchmark runner host.
#[cfg(windows)]
pub(crate) const HOST_OS_FAMILY: coblang_common::TargetOsFamily =
    coblang_common::TargetOsFamily::Windows;
/// Compile-time [`coblang_common::TargetOsFamily`] of the active benchmark runner host.
#[cfg(not(windows))]
pub(crate) const HOST_OS_FAMILY: coblang_common::TargetOsFamily =
    coblang_common::TargetOsFamily::Linux;

/// Process entry point invoked by the `coblang-bench` CLI binary.
pub fn cli_main_env() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dot = PathBuf::from(".");
    let cwd = std::env::current_dir().unwrap_or(dot);
    let env = ports::ToolSearchEnv::from_process_env();
    let fs = ports::StdBenchmarkFs;
    let runner = ports::StdBenchmarkProcessRunner;
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    let code = cli::run_bench_cli(&args, &cwd, &env, &fs, &runner, &mut stdout, &mut stderr);
    ExitCode::from(code)
}
