#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Cross-platform SDK release packager, PDB symbol archiver, and smoke-test verifier.

Stages self-contained release archives in `dist/` for all 6 supported targets:
- Windows MSVC (`x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`):
  - `coblang-<tag>-<target>.zip` + `.zip.sha256`
  - `coblang-<tag>-<target>-pdb.zip` + `-pdb.zip.sha256`
- Linux & macOS (`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`,
  `aarch64-apple-darwin`, `x86_64-apple-darwin`):
  - `coblang-<tag>-<target>.tar.gz` + `.tar.gz.sha256`

Optionally unpacks the produced archive into an isolated temporary directory outside
the repository and runs end-to-end smoke checks (`--version`, `-x -O3`, `-m -O2` +
`cobcrun-shim`, and `-x -g` `.pdb`/DWARF debug emission).
"""

from __future__ import annotations

import argparse
import os
import pathlib
import subprocess
import sys
from collections.abc import Sequence

_CI_DIR = str(pathlib.Path(__file__).resolve().parent)
sys.path = [_CI_DIR, *[p for p in sys.path if p != _CI_DIR]]

from sdk_packager import (
    ReleasePackageSpec,
    WasmStandalonePackageSpec,
    create_sdk_archive,
    create_windows_pdb_archive,
    discover_host_wasm_ld,
    is_windows_target,
    package_standalone_wasm_sdks,
    run_post_package_smoke_test,
    stage_sdk_directory,
)


def run_self_test(repo_root: pathlib.Path) -> int:
    """Runs the branch-complete `sdk_packager` unit self-test suite.

    Args:
        repo_root: Repository root directory.

    Returns:
        Exit code `0` on success, `1` on failure.
    """
    from sdk_packager.tests_self import run_self_test as _run_tests

    return _run_tests(repo_root)


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point for packaging release SDKs and running post-package smoke checks.

    Args:
        argv: Optional CLI argument sequence excluding `sys.argv[0]`.

    Returns:
        Exit code (`0` on success, `1` on failure).
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", default="v0.0.2", help="Release tag name (e.g. v0.1.0).")
    parser.add_argument(
        "--target",
        default="x86_64-unknown-linux-gnu",
        help="Rust target triple.",
    )
    parser.add_argument(
        "--archive-format",
        choices=("zip", "tar.gz"),
        default=None,
        help="Archive format (`zip` default on Windows targets, `tar.gz` on Unix targets).",
    )
    parser.add_argument(
        "--release-dir",
        default=None,
        help="Optional explicit path to `target/<target>/release`.",
    )
    parser.add_argument(
        "--dist-dir",
        default="dist",
        help="Output directory for release archives (default: `dist`).",
    )
    parser.add_argument(
        "--wasm-sysroot",
        default=None,
        help="Optional path to staged `wasm-sysroot` embedded into host release SDKs.",
    )
    parser.add_argument(
        "--wasm-ld",
        default=None,
        help="Optional explicit `wasm-ld[.exe]` binary bundled into host release SDKs.",
    )
    parser.add_argument(
        "--wasm-standalone",
        action="store_true",
        help="Package the 3 standalone WebAssembly release SDK archives (`wasip1`, `wasip2`, `unknown-unknown`).",
    )
    parser.add_argument(
        "--cargo-target-dir",
        default=None,
        help="Optional base Cargo `target/` directory for `--wasm-standalone`.",
    )
    parser.add_argument(
        "--smoke-test",
        action="store_true",
        help="Unpack the packaged archive in a temp dir and run compiler/runtime smoke checks.",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run deterministic unit self-tests and exit.",
    )
    args = parser.parse_args(argv)

    repo_root = pathlib.Path(__file__).resolve().parent.parent.parent
    if args.self_test:
        return run_self_test(repo_root)

    dist_dir = (repo_root / args.dist_dir).resolve()
    dist_dir.mkdir(parents=True, exist_ok=True)
    default_wsys = repo_root / "target" / "wasm-sysroot"
    wasm_sysroot_dir = (
        pathlib.Path(args.wasm_sysroot).resolve()
        if args.wasm_sysroot
        else (default_wsys.resolve() if default_wsys.is_dir() else None)
    )

    if args.wasm_standalone:
        if wasm_sysroot_dir is None or not wasm_sysroot_dir.is_dir():
            print(
                "package_release_sdk.py: error: `--wasm-standalone` requires `--wasm-sysroot` or `target/wasm-sysroot`",
                file=sys.stderr,
            )
            return 1
        ctarget = (
            pathlib.Path(args.cargo_target_dir).resolve() if args.cargo_target_dir else (repo_root / "target").resolve()
        )
        host_wcli = ctarget / "release" / ("coblang-wasm.exe" if os.name == "nt" else "coblang-wasm")
        try:
            built = package_standalone_wasm_sdks(
                WasmStandalonePackageSpec(
                    repo_root=repo_root,
                    cargo_target_dir=ctarget,
                    wasm_sysroot_dir=wasm_sysroot_dir,
                    dist_dir=dist_dir,
                    tag=args.tag,
                    host_coblang_wasm_bin=host_wcli if host_wcli.is_file() else None,
                    run_smoke_test=args.smoke_test,
                ),
                dict(os.environ),
            )
            for arch_path in built:
                print(f"==> Packaged standalone WASM SDK archive: {arch_path}")
        except (
            OSError,
            ValueError,
            RuntimeError,
            subprocess.CalledProcessError,
        ) as exc:
            print(f"package_release_sdk.py: error: {exc}", file=sys.stderr)
            return 1
        return 0

    fmt = args.archive_format or ("zip" if is_windows_target(args.target) else "tar.gz")
    release_dir = (
        pathlib.Path(args.release_dir).resolve()
        if args.release_dir
        else (repo_root / "target" / args.target / "release").resolve()
    )
    explicit_wld = pathlib.Path(args.wasm_ld).resolve() if args.wasm_ld else None
    wasm_ld_bin = discover_host_wasm_ld(explicit_wld, is_windows_target(args.target), dict(os.environ))

    spec = ReleasePackageSpec(
        repo_root=repo_root,
        release_dir=release_dir,
        dist_dir=dist_dir,
        tag=args.tag,
        target_triple=args.target,
        archive_format=fmt,
        run_smoke_test=args.smoke_test,
        wasm_sysroot_dir=wasm_sysroot_dir,
        wasm_ld_bin=wasm_ld_bin,
    )

    try:
        stage_dir = stage_sdk_directory(spec)
        sdk_archive = create_sdk_archive(stage_dir, spec.archive_format)
        print(f"==> Packaged SDK archive: {sdk_archive}")
        if is_windows_target(spec.target_triple):
            pdb_archive = create_windows_pdb_archive(spec)
            print(f"==> Packaged CodeView PDB archive: {pdb_archive}")
        if spec.run_smoke_test:
            run_post_package_smoke_test(sdk_archive, spec.target_triple)
    except (OSError, ValueError, RuntimeError) as exc:
        print(f"package_release_sdk.py: error: {exc}", file=sys.stderr)
        return 1

    return 0


if __name__ == "__main__":
    sys.exit(main())
