#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""CLI entrypoint and compatibility facade for `coblang_doc_audit` (Rust, C/C++, and Shell)."""

from __future__ import annotations

import argparse
import pathlib
import sys
from collections.abc import Sequence

_SCRIPTS_DIR = str(pathlib.Path(__file__).resolve().parent)
sys.path = [_SCRIPTS_DIR, *[p for p in sys.path if p != _SCRIPTS_DIR]]

from coblang_doc_audit import (
    EXCLUDED_REPO_DIRS,
    ITEM_QUALIFIERS,
    DocAuditCache,
    FileAuditOutcome,
    RustToken,
    audit_c_cpp_doc_coverage,
    audit_c_cpp_file_text,
    audit_rust_doc_coverage,
    audit_rust_file_text,
    audit_shell_doc_coverage,
    audit_shell_file_text,
    discover_c_cpp_files,
    discover_rust_files,
    discover_shell_files,
    tokenize_rust,
    verify_cmake_cpp_layout,
)
from coblang_doc_audit.tests_self import run_cli_self_tests

__all__ = [
    "EXCLUDED_REPO_DIRS",
    "ITEM_QUALIFIERS",
    "DocAuditCache",
    "FileAuditOutcome",
    "RustToken",
    "audit_c_cpp_doc_coverage",
    "audit_c_cpp_file_text",
    "audit_rust_doc_coverage",
    "audit_rust_file_text",
    "audit_shell_doc_coverage",
    "audit_shell_file_text",
    "discover_c_cpp_files",
    "discover_rust_files",
    "discover_shell_files",
    "main",
    "run_self_tests",
    "tokenize_rust",
    "verify_cmake_cpp_layout",
]


def run_self_tests() -> int:
    """Runs the branch-complete `coblang_doc_audit` unit test suite.

    Returns:
        Exit status `0` on success, `1` on failure.
    """
    return run_cli_self_tests(main)


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entrypoint running `--self-test` or workspace Rust + C/C++ + Shell doc coverage audit.

    Args:
        argv: Optional CLI argument sequence excluding `sys.argv[0]`.

    Returns:
        Exit code (`0` when 100% covered or self-tests pass, `1` on violations).
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true", help="Run unit self-tests.")
    parser.add_argument("--rust-only", action="store_true", help="Audit only Rust `.rs` files.")
    parser.add_argument("--c-only", action="store_true", help="Audit only C/C++ files and CMake layout.")
    parser.add_argument("--shell-only", action="store_true", help="Audit only POSIX/Bash `.sh` scripts.")
    parser.add_argument(
        "--no-cache",
        action="store_true",
        help="Disable SHA-256 content-digest cache lookup and persistence.",
    )
    parser.add_argument(
        "--repo-root",
        default=None,
        help="Optional repository root override (defaults to parent of `scripts/`).",
    )
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)
    if args.self_test:
        return run_self_tests()

    repo_root = (
        pathlib.Path(args.repo_root).resolve() if args.repo_root else pathlib.Path(__file__).resolve().parent.parent
    )
    use_cache = not bool(args.no_cache)
    selective = bool(args.rust_only or args.c_only or args.shell_only)
    run_rust = bool(args.rust_only) if selective else True
    run_c = bool(args.c_only) if selective else True
    run_sh = bool(args.shell_only) if selective else True

    errors: list[str] = []
    if run_rust:
        r_doc, r_tot, r_errs = audit_rust_doc_coverage(repo_root, use_cache=use_cache)
        print(f"Rust doc coverage: {r_doc}/{r_tot} ({len(r_errs)} violation(s))")
        errors.extend(r_errs)
    if run_c:
        c_doc, c_tot, c_errs = audit_c_cpp_doc_coverage(repo_root, use_cache=use_cache)
        print(f"C/C++ Doxygen coverage: {c_doc}/{c_tot} ({len(c_errs)} violation(s))")
        errors.extend(c_errs)
    if run_sh:
        s_doc, s_tot, s_errs = audit_shell_doc_coverage(repo_root, use_cache=use_cache)
        print(f"Shell doc coverage: {s_doc}/{s_tot} ({len(s_errs)} violation(s))")
        errors.extend(s_errs)

    for err in errors[:50]:
        print(err, file=sys.stderr)
    if len(errors) > 50:
        print(f"... and {len(errors) - 50} more violation(s)", file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
