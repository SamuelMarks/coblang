#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
# @file scripts/precommit-lint.sh
# @module Fast pre-commit static lint gate (single Clippy, Rustdoc, cached 5-way docs, and policy checks).
# @exit Returns 0 when all lint, doc, and policy checks succeed; non-zero on any diagnostic violation.

set -euo pipefail

# @fn resolve_lint_repo_root
# @brief Resolves the repository root directory from scripts/precommit-lint.sh.
# @arg $1 script_path - Path to scripts/precommit-lint.sh.
# @return Prints the repository root path to stdout and returns 0.
resolve_lint_repo_root() {
    local script_dir
    script_dir="$(cd "$(dirname "${1}")" && pwd)"
    (cd "${script_dir}/.." && pwd)
}

# @fn run_precommit_lint_main
# @brief Sources precommit-env.sh and runs the single-pass pre-commit lint pipeline via check_quality.py.
# @arg $@ cli_args - Optional CLI flags forwarded to check_quality.py --precommit-lint.
# @return Exit code from scripts/check_quality.py --precommit-lint.
run_precommit_lint_main() {
    local root_dir
    root_dir="$(set -e; resolve_lint_repo_root "${COBLANG_LINT_SCRIPT_PATH:-${BASH_SOURCE[0]}}")"
    # shellcheck source=scripts/precommit-env.sh
    source "${root_dir}/scripts/precommit-env.sh"
    python3 "${root_dir}/scripts/check_quality.py" --precommit-lint "$@"
}

if [[ "${COBLANG_SH_SOURCE_ONLY:-0}" != "1" ]]; then
    run_precommit_lint_main "$@"
fi
