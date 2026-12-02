//! Binary entry point for the `coblang-bench` compiler benchmarking CLI.

use std::process::ExitCode;

/// Launches `coblang-bench` using process arguments and host environment ports.
fn main() -> ExitCode {
    coblang_bench_runner::cli_main_env()
}
