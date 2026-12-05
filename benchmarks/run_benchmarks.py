#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Cross-platform benchmark launcher for `coblang` (`-O2`, `-O3`) vs `cobc` and `gcobol`.

Works identically across Windows PowerShell / MSVC (`x86_64-pc-windows-msvc`,
`aarch64-pc-windows-msvc`), Linux, and macOS. Builds release-optimized `coblang`,
`coblang_rt`, and `coblang-bench`, then invokes `coblang-bench` with `--shell=none`
`hyperfine` orchestration.
"""

from __future__ import annotations

import json
import os
import pathlib
import shutil
import subprocess
import sys
from collections.abc import Sequence


def configure_benchmark_env() -> dict[str, str]:
    """Builds a cross-platform Cargo/LLVM environment dictionary using `os.pathsep`.

    Returns:
        Environment dictionary ready for `cargo` and `coblang-bench`.
    """
    env = dict(os.environ)
    cargo_bin = str(pathlib.Path.home() / ".cargo" / "bin")
    path_parts = [p for p in env.get("PATH", "").split(os.pathsep) if p]
    if pathlib.Path(cargo_bin).is_dir() and cargo_bin not in path_parts:
        path_parts.insert(0, cargo_bin)
        env["PATH"] = os.pathsep.join(path_parts)

    if not env.get("MLIR_SYS_200_PREFIX") and not env.get("MLIR_SYS_230_PREFIX"):
        for cand20 in (
            "C:/llvm-mlir-20",
            "C:/llvm-mlir-20-x64",
            "C:/llvm-mlir-20-arm64",
            "C:/Program Files/LLVM",
            "/opt/homebrew/opt/llvm@20",
            "/usr/local/opt/llvm@20",
            "/usr/lib/llvm-20",
        ):
            if pathlib.Path(cand20).is_dir():
                env["MLIR_SYS_200_PREFIX"] = cand20
                env.setdefault("LLVM_SYS_201_PREFIX", cand20)
                env.setdefault("TABLEGEN_200_PREFIX", cand20)
                break

    if not env.get("MLIR_SYS_200_PREFIX") and not env.get("MLIR_SYS_230_PREFIX"):
        for cand23 in (
            "C:/llvm-mlir-23",
            "C:/llvm-mlir-23-x64",
            "C:/llvm-mlir-23-arm64",
            "/opt/homebrew/opt/llvm@23",
            "/opt/homebrew/opt/llvm",
            "/usr/local/opt/llvm@23",
            "/usr/local/opt/llvm",
            "/usr/lib/llvm-23",
        ):
            if pathlib.Path(cand23).is_dir():
                env["MLIR_SYS_230_PREFIX"] = cand23
                env.setdefault("LLVM_SYS_231_PREFIX", cand23)
                env.setdefault("TABLEGEN_230_PREFIX", cand23)
                break

    if os.name != "nt":
        lib_parts = [p for p in env.get("LIBRARY_PATH", "").split(os.pathsep) if p]
        for brew_lib in ("/opt/homebrew/lib", "/usr/local/lib"):
            if pathlib.Path(brew_lib).is_dir() and brew_lib not in lib_parts:
                lib_parts.insert(0, brew_lib)
        if lib_parts:
            env["LIBRARY_PATH"] = os.pathsep.join(lib_parts)

    return env


def oracles_explicitly_optional_or_disabled(argv: Sequence[str]) -> bool:
    """Checks whether CLI flags allow running without an installed GNU oracle (`auto` or `disabled`).

    Args:
        argv: Forwarded CLI arguments passed to `run_benchmarks.py`.

    Returns:
        `True` when `--cobc-mode` or `--gcobol-mode` is explicitly supplied by the caller.
    """
    return any(tok in ("--cobc-mode", "--gcobol-mode") for tok in argv)


def resolve_cargo_target_dir(
    repo_root: pathlib.Path, env: dict[str, str]
) -> pathlib.Path:
    """Queries `cargo metadata` for the active Cargo `target_directory`.

    Args:
        repo_root: Repository root path.
        env: Subprocess environment dictionary.

    Returns:
        Resolved `pathlib.Path` to Cargo's target directory.

    Raises:
        RuntimeError: If `cargo metadata` exits with a non-zero code.
    """
    if env.get("CARGO_TARGET_DIR"):
        return pathlib.Path(env["CARGO_TARGET_DIR"]).resolve()
    proc = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=repo_root,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"cargo metadata failed: {proc.stderr.strip()}")
    payload = json.loads(proc.stdout)
    return pathlib.Path(str(payload["target_directory"])).resolve()


def run_self_test() -> int:
    """Executes deterministic unit checks on environment and argument helpers.

    Returns:
        Exit code `0` on success.
    """
    env = configure_benchmark_env()
    assert "PATH" in env
    assert not oracles_explicitly_optional_or_disabled(["--warmup", "1"])
    assert oracles_explicitly_optional_or_disabled(["--cobc-mode", "auto"])
    print("run_benchmarks.py: self-test passed.")
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    """Builds release binaries and launches `coblang-bench` across Unix and Windows MSVC.

    Args:
        argv: Optional CLI argument sequence excluding `sys.argv[0]`.

    Returns:
        Process exit status (`0` on success, non-zero on failure).
    """
    raw_args = list(sys.argv[1:] if argv is None else argv)
    if "--self-test" in raw_args:
        return run_self_test()

    repo_root = pathlib.Path(__file__).resolve().parent.parent
    env = configure_benchmark_env()
    search_path = env.get("PATH")

    if not oracles_explicitly_optional_or_disabled(raw_args):
        has_cobc = shutil.which("cobc", path=search_path) is not None
        has_gcobol = shutil.which("gcobol", path=search_path) is not None
        if not has_cobc and not has_gcobol:
            print(
                "error: at least one GNU COBOL compiler ('cobc' GnuCOBOL or 'gcobol' GCC COBOL) "
                "is required on PATH (or pass '--cobc-mode disabled --gcobol-mode disabled').",
                file=sys.stderr,
            )
            return 1

    if shutil.which("hyperfine", path=search_path) is None:
        print(
            "error: 'hyperfine' is required on PATH (e.g. 'cargo install hyperfine', "
            "'choco install hyperfine', or 'brew install hyperfine').",
            file=sys.stderr,
        )
        return 1

    print("==> Building release-optimized coblang, coblang_rt, and coblang-bench...")
    build_proc = subprocess.run(
        [
            "cargo",
            "build",
            "--release",
            "--locked",
            "-p",
            "coblang-scaffold-driver",
            "-p",
            "coblang-rt-abi",
            "-p",
            "coblang-bench-runner",
        ],
        cwd=repo_root,
        env=env,
        check=False,
    )
    if build_proc.returncode != 0:
        return build_proc.returncode

    target_dir = resolve_cargo_target_dir(repo_root, env)
    release_dir = target_dir / "release"
    exe_ext = ".exe" if os.name == "nt" else ""
    env["COBLANG_RT_LIB_DIR"] = str(release_dir)
    if os.name == "nt":
        env["PATH"] = f"{release_dir}{os.pathsep}{env.get('PATH', '')}"

    work_dir = target_dir / "benchmarks-work"
    work_dir.mkdir(parents=True, exist_ok=True)
    (work_dir / ".metadata_never_index").write_bytes(b"")

    bench_bin = release_dir / f"coblang-bench{exe_ext}"
    coblang_bin = release_dir / f"coblang{exe_ext}"
    print("==> Running benchmark suite and updating table in BENCHMARKS.md...")
    run_proc = subprocess.run(
        [
            str(bench_bin),
            "--suite-dir",
            str(repo_root / "benchmarks" / "suite"),
            "--markdown-out",
            str(repo_root / "BENCHMARKS.md"),
            "--work-dir",
            str(work_dir),
            "--coblang-bin",
            str(coblang_bin),
            "--rt-lib-dir",
            str(release_dir),
            *raw_args,
        ],
        cwd=repo_root,
        env=env,
        check=False,
    )
    return run_proc.returncode


if __name__ == "__main__":
    sys.exit(main())
