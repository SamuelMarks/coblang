#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
# @file scripts/precommit-test.sh
# @module Incremental pre-commit test, 100% branch-coverage, and cached 2,586-test conformance ratchet gate.
# @exit Returns 0 when all unit/doc/coverage tests and the 2,586-test ratchet pass; non-zero otherwise.

set -euo pipefail

# @fn resolve_test_repo_root
# @brief Resolves the repository root directory from scripts/precommit-test.sh.
# @arg $1 script_path - Path to scripts/precommit-test.sh.
# @return Prints the repository root path to stdout and returns 0.
resolve_test_repo_root() {
    local script_dir
    script_dir="$(cd "$(dirname "${1}")" && pwd)"
    (cd "${script_dir}/.." && pwd)
}

# @fn run_precommit_test_main
# @brief Sources precommit-env.sh and executes the incremental coverage and conformance gate via check_quality.py.
# @arg $@ cli_args - Optional CLI flags forwarded to check_quality.py --precommit-test.
# @return Exit code from scripts/check_quality.py --precommit-test.
run_precommit_test_main() {
    local root_dir
    root_dir="$(set -e; resolve_test_repo_root "${COBLANG_TEST_SCRIPT_PATH:-${BASH_SOURCE[0]}}")"
    # shellcheck source=scripts/precommit-env.sh
    source "${root_dir}/scripts/precommit-env.sh"
    python3 "${root_dir}/scripts/check_quality.py" --precommit-test "$@"
}

if [[ "${COBLANG_SH_SOURCE_ONLY:-0}" != "1" ]]; then
    run_precommit_test_main "$@"
fi
