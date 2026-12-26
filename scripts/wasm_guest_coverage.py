#!/usr/bin/env python3
"""WebAssembly guest runtime unit-test coverage orchestrator and 100% union verifier.

Builds and executes ``coblang-rt-abi``'s ``wasm_guest_cov_runner`` across all four
supported WebAssembly targets (``wasm32-wasip1``, ``wasm32-wasip2``,
``wasm32-unknown-unknown``, and ``wasm64-unknown-unknown``) under Wasmtime, converts
in-guest ``.profraw`` dumps into ``llvm-cov export`` JSON reports, and verifies both:

1. 100.00% source-coordinate union coverage (``functions``, ``lines``, ``regions``,
   and ``branches``) across ``(native host + 4 WebAssembly targets)`` for all five
   runtime crates (``coblang-common``, ``coblang-fileio``, ``coblang-sort``,
   ``coblang-dynload``, and ``coblang-rt-abi``, including ``wasi_pal.rs``).
2. 100.00% pure-WebAssembly coverage of every active ``#[cfg(wasm)]`` / ``#[cfg(wasi)]``
   function, line, region, and branch absent from native host coverage.
"""

from __future__ import annotations

import io
import os
import sys
from collections.abc import Callable, Sequence
from pathlib import Path

_SCRIPTS_DIR = str(Path(__file__).resolve().parent)
sys.path = [_SCRIPTS_DIR, *[p for p in sys.path if p != _SCRIPTS_DIR]]

from coblang_wasm_cov import (
    REPO_ROOT,
    CommandRunner,
    build_arg_parser,
    default_command_runner,
    run_coverage_verification,
    run_internal_rustc_wrapper,
)


def run_self_test() -> int:
    """Runs the built-in unit self-test suite verifying 100% statement and branch coverage.

    Returns:
        Exit code ``0`` when all self-tests succeed.
    """
    from coblang_wasm_cov.tests_self import run_self_test as _run_tests

    return _run_tests()


def main(
    argv: Sequence[str] | None = None,
    runner: CommandRunner = default_command_runner,
    exec_fn: Callable[[str, list[str]], object] = os.execvp,
    repo_root: Path = REPO_ROOT,
    out_stream: io.TextIOBase | None = None,
) -> int:
    """CLI entrypoint for ``scripts/wasm_guest_coverage.py``.

    Args:
        argv: Optional CLI argument list (defaults to ``sys.argv[1:]``).
        runner: Subprocess execution callback.
        exec_fn: Process replacement callback for ``--internal-rustc-wrapper``.
        repo_root: Repository root directory.
        out_stream: Optional status output stream.

    Returns:
        Exit status code (``0`` on success, non-zero on failure).
    """
    args_list = list(sys.argv[1:] if argv is None else argv)
    if args_list and args_list[0] == "--internal-rustc-wrapper":
        return run_internal_rustc_wrapper(args_list[1:], exec_fn=exec_fn)
    parsed = build_arg_parser().parse_args(args_list)
    if parsed.self_test:
        return run_self_test()
    return run_coverage_verification(
        repo_root=repo_root,
        host_cov_json=parsed.host_cov_json,
        work_dir=parsed.work_dir,
        cargo_target_dir=parsed.cargo_target_dir,
        keep_work_dir=bool(parsed.keep_work_dir),
        runner=runner,
        out_stream=out_stream,
    )


if __name__ == "__main__":
    raise SystemExit(main())
