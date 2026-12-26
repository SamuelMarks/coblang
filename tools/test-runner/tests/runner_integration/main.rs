//! Unified integration and 100% branch-coverage test harness for `coblang-test-runner`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

/// Diagnostic matcher, capability probing, PTY/pipe subprocess, and Windows `.exe` fallback tests.
pub mod canary_prov_and_subprocesses;
/// Ratchet policies, CLI subcommands, benchmark dispatch, Windows MSVC helpers, and cache tests.
mod cli_dispatch_and_windows_mock;
/// End-to-end canary bundle generator, driver CLI builder, and compiled/in-process backend tests.
pub mod driver_cli_and_bundle_writer;
/// Unit and integration branch-closure tests for `coblang_test_runner::engine`.
mod engine_branch_100;
/// Unit and integration tests for `shell_driver` and embedded shim dispatch.
mod m10b_shell_driver;
/// Gap-closure tests for `matcher`, `ratchet`, `process`, `shell_driver`, and `cli`.
mod runner_full_gap_closure;
/// Targeted branch-closure tests for `coblang_test_runner::shell_driver`.
mod shell_driver_gap_closure_11;
/// Cross-target WebAssembly compilation and `wasmtime` runner integration tests.
mod wasm_runner_suite;
