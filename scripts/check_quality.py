#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Cross-platform 7-gate workspace quality, pre-commit acceleration, and coverage CLI.

Delegates to `scripts/coblang_quality/` across Windows PowerShell / MSVC, Linux, and macOS:
1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo doc --workspace --no-deps --document-private-items` with `-D warnings -D missing_docs`
4. `scripts/update-readme-shields.py --metric doc --verify-strict-100 --trust-prior-clippy`
5. Workspace member parity, unified `CoblangError` (`derive_more`), file-size & zero-suppression
   ratchets, 100% 5-way Rust/C/Python/Shell docs, `mypy`/`ruff`/`shellcheck`, & 100% Py/Sh/TS coverage
6. `cargo +nightly llvm-cov --workspace --branch` (`--no-clean` in pre-commit, clean in CI)
7. Full 2,586-test conformance ratchet (`coblang-test run ... --ratchet --require-all-pass`)
"""

from __future__ import annotations

import argparse
import os
import pathlib
import subprocess
import sys
from collections.abc import Sequence

_SCRIPTS_DIR = str(pathlib.Path(__file__).resolve().parent)
sys.path = [_SCRIPTS_DIR, *[p for p in sys.path if p != _SCRIPTS_DIR]]

import coblang_quality
from coblang_quality.tests import run_all_quality_self_tests


def run_self_test(repo_root: pathlib.Path) -> int:
    """Runs the branch-complete `coblang_quality` unit self-test suite.

    Args:
        repo_root: Repository root directory.

    Returns:
        Exit code `0` on success, `1` on failure.
    """
    return run_all_quality_self_tests(repo_root, main)


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point executing 7-gate CI or accelerated pre-commit lint/test pipelines.

    Args:
        argv: Optional CLI argument sequence excluding `sys.argv[0]`.

    Returns:
        Process exit status (`0` when all selected gates pass, `1` on failure).
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--policy-only",
        action="store_true",
        help="Run Gate 5 (policies, file-size/suppression ratchets, 5-way docs, linters, & Py/Sh/TS 100%% coverage).",
    )
    parser.add_argument(
        "--precommit-lint",
        action="store_true",
        help="Run accelerated pre-commit static lint gate with staged-diff routing & cached doc summary JSON.",
    )
    parser.add_argument(
        "--precommit-test",
        action="store_true",
        help="Run accelerated pre-commit single-pass incremental llvm-cov + 2,586-test ratchet gate.",
    )
    parser.add_argument(
        "--full",
        action="store_true",
        help="Force full workspace execution inside --precommit-lint / --precommit-test.",
    )
    parser.add_argument(
        "--clean-cov",
        action="store_true",
        help="Force a clean-slate `cargo +nightly llvm-cov clean --workspace` coverage build.",
    )
    parser.add_argument(
        "--incremental-cov",
        action="store_true",
        help="Use incremental `--no-clean` during Gate 6 of a full 7-gate run.",
    )
    parser.add_argument(
        "--no-cache",
        action="store_true",
        help="Disable doc-audit, policy-scan, and `coblang-test` caches for clean-slate verification.",
    )
    parser.add_argument(
        "--jobs",
        type=int,
        default=coblang_quality.default_conformance_jobs(),
        help="Worker concurrency passed to `coblang-test run -j`.",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run lock, policy, shell-coverage, and orchestrator self-tests without invoking Cargo.",
    )
    parser.add_argument(
        "--repo-root",
        default=None,
        help="Optional repository root override.",
    )
    parser.add_argument(
        "--pycov-driver",
        nargs="+",
        default=None,
        help="Internal single-pass in-process Python coverage harness runner.",
    )
    args = parser.parse_args(argv)

    if args.pycov_driver:
        try:
            coblang_quality.execute_python_self_test_harness([pathlib.Path(p) for p in args.pycov_driver])
        except RuntimeError as exc:
            print(f"check_quality.py: {exc}", file=sys.stderr)
            return 1
        return 0

    repo_root = (
        pathlib.Path(args.repo_root).resolve() if args.repo_root else pathlib.Path(__file__).resolve().parent.parent
    )
    if args.self_test:
        return run_self_test(repo_root)

    if args.no_cache:
        os.environ["COBLANG_NO_QUALITY_CACHE"] = "1"

    if args.policy_only:
        violations = coblang_quality.verify_workspace_and_cleanroom_policies(repo_root)
        if violations:
            for violation in violations:
                print(violation, file=sys.stderr)
            return 1
        return 0

    env = coblang_quality.configure_quality_env(repo_root)
    if args.no_cache:
        env["COBLANG_NO_QUALITY_CACHE"] = "1"
    try:
        if args.precommit_lint:
            return coblang_quality.run_precommit_lint_pipeline(
                repo_root,
                env,
                force_full=bool(args.full or args.no_cache),
            )
        if args.precommit_test:
            return coblang_quality.run_precommit_test_pipeline(
                repo_root,
                env,
                jobs=int(args.jobs),
                force_full=bool(args.full),
                clean_cov=bool(args.clean_cov),
                no_cache=bool(args.no_cache),
            )
        return coblang_quality.run_full_7_gate_pipeline(
            repo_root,
            env,
            jobs=int(args.jobs),
            clean_cov=bool(args.clean_cov) or not bool(args.incremental_cov),
            no_cache=True,
        )
    except (RuntimeError, subprocess.CalledProcessError) as exc:
        print(f"check_quality.py: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
