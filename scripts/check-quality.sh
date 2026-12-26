#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
# @file scripts/check-quality.sh
# @module Bash wrapper delegating to the cross-platform scripts/check_quality.py 7-gate suite.
# @exit Propagates the exit code of scripts/check_quality.py (0 when all gates pass, non-zero on violation).

set -euo pipefail

# @fn resolve_quality_repo_root
# @brief Computes the repository root directory from the location of check-quality.sh.
# @arg $1 script_path - Path to scripts/check-quality.sh.
# @return Prints the repository root path to stdout and returns 0.
resolve_quality_repo_root() {
    local script_dir
    script_dir="$(cd "$(dirname "${1}")" && pwd)"
    (cd "${script_dir}/.." && pwd)
}

# @fn run_check_quality_main
# @brief Executes scripts/check_quality.py with all forwarded command-line flags.
# @arg $@ cli_args - Optional CLI flags forwarded to scripts/check_quality.py.
# @return Exit status returned by scripts/check_quality.py.
run_check_quality_main() {
    local root_dir
    root_dir="$(set -e; resolve_quality_repo_root "${COBLANG_QUALITY_SCRIPT_PATH:-${BASH_SOURCE[0]}}")"
    python3 "${root_dir}/scripts/check_quality.py" "$@"
}

if [[ "${COBLANG_SH_SOURCE_ONLY:-0}" != "1" ]]; then
    run_check_quality_main "$@"
fi
