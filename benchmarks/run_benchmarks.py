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
import platform
import shutil
import subprocess
import sys
from collections.abc import Mapping, Sequence


def prioritize_windows_msvc_path(
    env: dict[str, str], sep: str = os.pathsep, is_windows: bool = os.name == "nt"
) -> None:
    """Places MSVC `VC\\Tools\\MSVC\\*\\bin\\Host*` ahead of Git/MSYS2 `/usr/bin` on Windows.

    Args:
        env: Mutable subprocess environment dictionary updated in place.
        sep: Path list separator (`';'` on Windows).
        is_windows: Whether Windows `PATH` sanitization is active.
    """
    if not is_windows:
        return
    parts = [p for p in env.get("PATH", "").split(sep) if p]
    msvc_bins: list[str] = []
    normal_bins: list[str] = []
    coreutils_bins: list[str] = []
    for entry in parts:
        norm = entry.replace("\\", "/").rstrip("/").lower()
        if "/vc/tools/msvc/" in norm and "/bin/host" in norm:
            msvc_bins.append(entry)
        elif norm == "/usr/bin" or norm.endswith(
            ("/git/usr/bin", "/msys64/usr/bin", "/msys32/usr/bin")
        ):
            coreutils_bins.append(entry)
        else:
            normal_bins.append(entry)
    env["PATH"] = sep.join([*msvc_bins, *normal_bins, *coreutils_bins])


def configure_benchmark_env() -> dict[str, str]:
    """Builds a cross-platform Cargo/LLVM/WASM environment dictionary using `os.pathsep`.

    Returns:
        Environment dictionary ready for `cargo` and `coblang-bench`.
    """
    env = dict(os.environ)
    repo_root = pathlib.Path(__file__).resolve().parent.parent
    extra_bins = (
        pathlib.Path.home() / ".cargo" / "bin",
        pathlib.Path.home() / ".wasmtime" / "bin",
        repo_root / ".wasm-cache" / "bin",
        repo_root / "target" / "wasm-cache" / "bin",
    )
    path_parts = [p for p in env.get("PATH", "").split(os.pathsep) if p]
    for cand_bin in reversed(extra_bins):
        cand_s = str(cand_bin)
        if cand_bin.is_dir() and cand_s not in path_parts:
            path_parts.insert(0, cand_s)
    env["PATH"] = os.pathsep.join(path_parts)
    prioritize_windows_msvc_path(env)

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


def is_non_suite_subcommand(argv: Sequence[str]) -> bool:
    """Checks whether `argv` invokes `merge-reports` or `--help` rather than `run-suite`.

    Args:
        argv: Forwarded CLI arguments passed to `run_benchmarks.py`.

    Returns:
        `True` when `argv` requests `merge-reports` or CLI help.
    """
    if not argv:
        return False
    return argv[0] == "merge-reports" or any(
        tok in ("-h", "--help", "help") for tok in argv
    )


def oracles_explicitly_optional_or_disabled(
    argv: Sequence[str], env: Mapping[str, str]
) -> bool:
    """Checks whether CLI flags or `COBC_BIN`/`GCOBOL_BIN` env vars satisfy GNU oracle resolution.

    Args:
        argv: Forwarded CLI arguments passed to `run_benchmarks.py`.
        env: Process environment mapping inspected for `COBC_BIN` and `GCOBOL_BIN`.

    Returns:
        `True` when oracle mode/path flags or isolated `COBC_BIN`/`GCOBOL_BIN` env vars are set.
    """
    if is_non_suite_subcommand(argv):
        return True
    if env.get("COBC_BIN", "").strip() or env.get("GCOBOL_BIN", "").strip():
        return True
    return any(
        tok in ("--cobc-mode", "--gcobol-mode", "--cobc-bin", "--gcobol-bin")
        for tok in argv
    )


def populate_hardware_telemetry_env(env: dict[str, str], hf_bin: str | None) -> None:
    """Populates `COBLANG_BENCH_*` host metadata variables for `RunnerHardwareMetadata`.

    Args:
        env: Mutable subprocess environment dictionary updated in place.
        hf_bin: Optional resolved `hyperfine` binary path queried for `--version`.
    """
    os_ver = f"{platform.system()} {platform.release()}".strip() or "unknown"
    cpu_desc = (
        platform.processor() or platform.machine() or "unknown"
    ).strip() or "unknown"
    env.setdefault("COBLANG_BENCH_OS_VERSION", os_ver)
    env.setdefault("COBLANG_BENCH_CPU_MODEL", cpu_desc)
    env.setdefault("COBLANG_BENCH_LOGICAL_CORES", str(max(1, os.cpu_count() or 1)))
    if hf_bin and "COBLANG_BENCH_HYPERFINE_VERSION" not in env:
        hf_proc = subprocess.run(
            [hf_bin, "--version"],
            capture_output=True,
            text=True,
            check=False,
        )
        first_line = next(
            (ln.strip() for ln in hf_proc.stdout.splitlines() if ln.strip()),
            "hyperfine",
        )
        env["COBLANG_BENCH_HYPERFINE_VERSION"] = first_line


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


def resolve_effective_wasm_mode(argv: Sequence[str]) -> str:
    """Resolves the requested `--wasm-mode` (`auto`, `required`, or `disabled`) from `argv`.

    Promotes `--platform wasm32-wasip1` to `"required"` unless `--wasm-mode` was explicitly set.

    Args:
        argv: Forwarded CLI arguments passed to `run_benchmarks.py`.

    Returns:
        Effective WASM availability mode token (`"auto"`, `"required"`, or `"disabled"`).

    Raises:
        ValueError: If `--wasm-mode` is missing its operand or specifies an invalid mode.
    """
    explicit_mode: str | None = None
    platform_slug: str | None = None
    idx = 0
    while idx < len(argv):
        tok = argv[idx]
        if tok == "--wasm-mode":
            if idx + 1 >= len(argv):
                raise ValueError("missing value after `--wasm-mode`")
            explicit_mode = argv[idx + 1]
            idx += 2
            continue
        if tok.startswith("--wasm-mode="):
            explicit_mode = tok.split("=", 1)[1]
        elif tok == "--platform" and idx + 1 < len(argv):
            platform_slug = argv[idx + 1]
            idx += 2
            continue
        elif tok.startswith("--platform="):
            platform_slug = tok.split("=", 1)[1]
        idx += 1

    if explicit_mode is not None:
        if explicit_mode not in ("auto", "required", "disabled"):
            raise ValueError(
                f"invalid --wasm-mode `{explicit_mode}` (expected auto|required|disabled)"
            )
        return explicit_mode
    if platform_slug == "wasm32-wasip1":
        return "required"
    return "disabled"


def normalize_wasm_mode_args(argv: Sequence[str]) -> list[str]:
    """Normalizes `--wasm-mode=<val>` into two-token `['--wasm-mode', '<val>']` for `coblang-bench`.

    Args:
        argv: Forwarded CLI arguments passed to `run_benchmarks.py`.

    Returns:
        Normalized argument list ready for `coblang-bench`.
    """
    out: list[str] = []
    for tok in argv:
        if tok.startswith("--wasm-mode="):
            out.extend(["--wasm-mode", tok.split("=", 1)[1]])
        else:
            out.append(tok)
    return out


def strip_launcher_flags(argv: Sequence[str]) -> tuple[bool, list[str]]:
    """Extracts launcher-only flags (`--skip-build`) before forwarding arguments to `coblang-bench`.

    Args:
        argv: Raw CLI argument sequence excluding `sys.argv[0]`.

    Returns:
        Tuple of `(skip_build, forwarded_args)`.
    """
    skip_build = False
    forwarded: list[str] = []
    for tok in argv:
        if tok == "--skip-build":
            skip_build = True
        else:
            forwarded.append(tok)
    return skip_build, forwarded


def build_default_bench_flags(
    repo_root: pathlib.Path,
    work_dir: pathlib.Path,
    coblang_bin: pathlib.Path,
    release_dir: pathlib.Path,
    forwarded_args: Sequence[str],
) -> list[str]:
    """Supplies default `coblang-bench` path flags only when not explicitly overridden in `forwarded_args`.

    Args:
        repo_root: Repository root directory.
        work_dir: Clean scratch directory for benchmark sandboxes.
        coblang_bin: Built `coblang` compiler binary path.
        release_dir: Directory containing `libcoblang_rt` / `coblang_rt.dll`.
        forwarded_args: Caller-supplied CLI flags forwarded to `coblang-bench`.

    Returns:
        Combined argument list ready to pass after `coblang-bench`.
    """
    if is_non_suite_subcommand(forwarded_args):
        return list(forwarded_args)
    defaults = (
        ("--suite-dir", str(repo_root / "benchmarks" / "suite")),
        ("--markdown-out", str(repo_root / "BENCHMARKS.md")),
        ("--work-dir", str(work_dir)),
        ("--coblang-bin", str(coblang_bin)),
        ("--rt-lib-dir", str(release_dir)),
    )
    prefix: list[str] = []
    for flag, default_val in defaults:
        if flag not in forwarded_args:
            prefix.extend([flag, default_val])
    return [*prefix, *forwarded_args]


def run_self_test() -> int:
    """Executes deterministic unit checks on environment and argument helpers.

    Returns:
        Exit code `0` on success.
    """
    env = configure_benchmark_env()
    assert "PATH" in env
    w_env = {
        "PATH": r"C:\Program Files\Git\usr\bin;C:\VS\VC\Tools\MSVC\14.52\bin\HostX64\x64"
    }
    prioritize_windows_msvc_path(w_env, sep=";", is_windows=True)
    assert w_env["PATH"].startswith(r"C:\VS\VC\Tools\MSVC")
    assert not oracles_explicitly_optional_or_disabled(["--warmup", "1"], {})
    assert oracles_explicitly_optional_or_disabled(["--cobc-mode", "auto"], {})
    assert oracles_explicitly_optional_or_disabled(
        ["--warmup", "1"], {"COBC_BIN": "/opt/cobc"}
    )
    assert oracles_explicitly_optional_or_disabled(
        ["merge-reports", "--report", "a.json"], {}
    )
    t_env: dict[str, str] = {}
    populate_hardware_telemetry_env(t_env, None)
    assert (
        t_env["COBLANG_BENCH_OS_VERSION"]
        and int(t_env["COBLANG_BENCH_LOGICAL_CORES"]) >= 1
    )
    skip, rest = strip_launcher_flags(["--skip-build", "--warmup", "1"])
    assert skip and rest == ["--warmup", "1"]
    merged = build_default_bench_flags(
        pathlib.Path("/repo"),
        pathlib.Path("/work"),
        pathlib.Path("/bin/coblang"),
        pathlib.Path("/lib"),
        ["--markdown-out", "/custom/OUT.md"],
    )
    assert merged.count("--markdown-out") == 1
    assert "/custom/OUT.md" in merged
    passthrough = build_default_bench_flags(
        pathlib.Path("/repo"),
        pathlib.Path("/work"),
        pathlib.Path("/bin/coblang"),
        pathlib.Path("/lib"),
        ["merge-reports", "--report", "r.json"],
    )
    assert passthrough == ["merge-reports", "--report", "r.json"]
    assert resolve_effective_wasm_mode(["--warmup", "1"]) == "disabled"
    assert resolve_effective_wasm_mode(["--platform", "wasm32-wasip1"]) == "required"
    assert resolve_effective_wasm_mode(["--wasm-mode", "auto"]) == "auto"
    assert resolve_effective_wasm_mode(["--wasm-mode=required"]) == "required"
    assert normalize_wasm_mode_args(["--wasm-mode=auto", "--runs", "1"]) == [
        "--wasm-mode",
        "auto",
        "--runs",
        "1",
    ]
    for bad_wasm in (["--wasm-mode"], ["--wasm-mode", "bogus"]):
        try:
            resolve_effective_wasm_mode(bad_wasm)
            raise AssertionError("expected ValueError on invalid --wasm-mode")
        except ValueError:
            pass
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

    skip_build, raw_forwarded = strip_launcher_flags(raw_args)
    try:
        wasm_mode = resolve_effective_wasm_mode(raw_forwarded)
    except ValueError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    forwarded_args = normalize_wasm_mode_args(raw_forwarded)

    repo_root = pathlib.Path(__file__).resolve().parent.parent
    env = configure_benchmark_env()
    search_path = env.get("PATH")

    if (
        not is_non_suite_subcommand(forwarded_args)
        and wasm_mode == "required"
        and "--wasmtime-bin" not in forwarded_args
        and not env.get("COBLANG_WASMTIME", "").strip()
        and shutil.which("wasmtime", path=search_path) is None
    ):
        print(
            "error: 'wasmtime' is required on PATH when '--wasm-mode required' or "
            "'--platform wasm32-wasip1' is active.",
            file=sys.stderr,
        )
        return 1

    if not oracles_explicitly_optional_or_disabled(forwarded_args, env):
        has_cobc = shutil.which("cobc", path=search_path) is not None
        has_gcobol = shutil.which("gcobol", path=search_path) is not None
        if not has_cobc and not has_gcobol:
            print(
                "error: at least one GNU COBOL compiler ('cobc' GnuCOBOL or 'gcobol' GCC COBOL) "
                "is required on PATH (or pass '--cobc-mode disabled --gcobol-mode disabled').",
                file=sys.stderr,
            )
            return 1

    hf_bin = shutil.which("hyperfine", path=search_path)
    if not is_non_suite_subcommand(forwarded_args) and hf_bin is None:
        print(
            "error: 'hyperfine' is required on PATH (e.g. 'cargo install hyperfine', "
            "'choco install hyperfine', or 'brew install hyperfine').",
            file=sys.stderr,
        )
        return 1
    populate_hardware_telemetry_env(env, hf_bin)

    if not skip_build:
        print(
            "==> Building release-optimized coblang, coblang_rt, and coblang-bench..."
        )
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
    if work_dir.exists():
        shutil.rmtree(work_dir, ignore_errors=True)
    work_dir.mkdir(parents=True, exist_ok=True)
    (work_dir / ".metadata_never_index").write_bytes(b"")

    bench_bin = release_dir / f"coblang-bench{exe_ext}"
    coblang_bin = release_dir / f"coblang{exe_ext}"
    bench_flags = build_default_bench_flags(
        repo_root, work_dir, coblang_bin, release_dir, forwarded_args
    )
    print("==> Running benchmark suite and updating table in BENCHMARKS.md...")
    run_proc = subprocess.run(
        [str(bench_bin), *bench_flags],
        cwd=repo_root,
        env=env,
        check=False,
    )
    return run_proc.returncode


if __name__ == "__main__":
    sys.exit(main())
