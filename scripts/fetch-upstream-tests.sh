#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
# @file scripts/fetch-upstream-tests.sh
# @module Bash wrapper delegating to the cross-platform scripts/fetch_upstream_tests.py verifier.
# @exit Propagates the exit code of scripts/fetch_upstream_tests.py (0 on success, non-zero on error).

set -euo pipefail

# @fn resolve_fetch_repo_root
# @brief Computes the repository root directory from the location of fetch-upstream-tests.sh.
# @arg $1 script_path - Path to scripts/fetch-upstream-tests.sh.
# @return Prints the repository root path to stdout and returns 0.
resolve_fetch_repo_root() {
    local script_dir
    script_dir="$(cd "$(dirname "${1}")" && pwd)"
    (cd "${script_dir}/.." && pwd)
}

# @fn run_fetch_upstream_main
# @brief Executes scripts/fetch_upstream_tests.py with all forwarded command-line arguments.
# @arg $@ cli_args - Optional CLI flags forwarded to scripts/fetch_upstream_tests.py.
# @return Exit status returned by scripts/fetch_upstream_tests.py.
run_fetch_upstream_main() {
    local root_dir
    root_dir="$(set -e; resolve_fetch_repo_root "${COBLANG_FETCH_SCRIPT_PATH:-${BASH_SOURCE[0]}}")"
    python3 "${root_dir}/scripts/fetch_upstream_tests.py" "$@"
}

if [[ "${COBLANG_SH_SOURCE_ONLY:-0}" != "1" ]]; then
    run_fetch_upstream_main "$@"
fi
