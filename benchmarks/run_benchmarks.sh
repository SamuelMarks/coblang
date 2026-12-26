#!/bin/sh
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
# @file benchmarks/run_benchmarks.sh
# @module POSIX /bin/sh launcher delegating to cross-platform benchmarks/run_benchmarks.py.
# @exit Propagates the exact exit status of benchmarks/run_benchmarks.py (0 on pass, non-zero on error).

set -eu

# @fn resolve_benchmark_dir
# @brief Resolves the absolute directory containing the benchmark launcher script.
# @arg $1 script_path - Invoked script path ($0 or override).
# @return Prints the canonical directory path to stdout and returns 0.
resolve_benchmark_dir() {
    CDPATH='' cd -- "$(dirname -- "${1}")" && pwd
}

# @fn run_benchmarks_main
# @brief Invokes benchmarks/run_benchmarks.py with all forwarded CLI arguments.
# @arg $@ cli_args - Command-line arguments forwarded verbatim to run_benchmarks.py.
# @return Exit code from python3 benchmarks/run_benchmarks.py.
run_benchmarks_main() {
    bench_dir="$(resolve_benchmark_dir "${COBLANG_BENCH_SCRIPT_PATH:-$0}")"
    python3 "${bench_dir}/run_benchmarks.py" "$@"
}

if [ "${COBLANG_SH_SOURCE_ONLY:-0}" != "1" ]; then
    run_benchmarks_main "$@"
fi
