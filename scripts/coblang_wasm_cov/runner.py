# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Toolchain discovery, 4-target WebAssembly guest runner execution, and coverage verification."""

from __future__ import annotations

import argparse
import io
import json
import os
import shutil
import struct
import sys
import tempfile
from collections.abc import Callable, Mapping, Sequence
from pathlib import Path
from typing import cast

from coblang_wasm_cov.profraw_merge import (
    RUNTIME_PACKAGES,
    WASM_TARGETS,
    CommandRunner,
    ToolchainPaths,
    append_prf_names_custom_section,
    compute_wrapped_rustc_cmd,
    default_command_runner,
    extract_profraw_names,
)
from coblang_wasm_cov.region_mapper import (
    FileCoverageMap,
    LlvmCovExportJson,
    parse_llvm_cov_export,
    verify_100_percent_coverage,
)


def discover_toolchain_paths(
    repo_root: Path,
    runner: CommandRunner,
    env: Mapping[str, str],
) -> ToolchainPaths:
    """Locates ``wasmtime``, nightly ``llvm-profdata``/``llvm-cov``, and WASI P2 sysroot/adapter.

    Args:
        repo_root: Repository root directory.
        runner: Subprocess execution callback.
        env: Base environment dictionary.

    Returns:
        Populated ``ToolchainPaths`` descriptor.

    Raises:
        RuntimeError: If any required executable or WASI P2 artifact cannot be located.
    """
    wasmtime_candidates: list[Path] = []
    env_wt = env.get("WASMTIME_BIN") or env.get("COBLANG_WASMTIME")
    if env_wt:
        wasmtime_candidates.append(Path(env_wt))
    wasmtime_candidates.append(repo_root / ".wasm-cache" / "wasmtime" / "bin" / "wasmtime")
    home_dir = Path(env["HOME"]) if "HOME" in env else Path.home()
    wasmtime_candidates.append(home_dir / ".wasmtime" / "bin" / "wasmtime")
    which_wt = shutil.which("wasmtime", path=env.get("PATH"))
    if which_wt:
        wasmtime_candidates.append(Path(which_wt))
    wasmtime_bin = next((p for p in wasmtime_candidates if p.is_file()), None)
    if wasmtime_bin is None:
        msg = "Unable to locate wasmtime binary"
        raise RuntimeError(msg)

    sysroot_out = runner(["rustc", "+nightly", "--print", "sysroot"], env, repo_root, None)
    vv_out = runner(["rustc", "+nightly", "-vV"], env, repo_root, None)
    if sysroot_out.returncode != 0 or vv_out.returncode != 0:
        msg = "Failed to query rustc +nightly sysroot / host triple"
        raise RuntimeError(msg)
    sysroot = Path(sysroot_out.stdout.decode("utf-8", errors="replace").strip())
    host_triple = ""
    for line in vv_out.stdout.decode("utf-8", errors="replace").splitlines():
        if line.startswith("host:"):
            host_triple = line.split(":", 1)[1].strip()
    llvm_bin_dir = sysroot / "lib" / "rustlib" / host_triple / "bin"
    llvm_profdata = llvm_bin_dir / "llvm-profdata"
    llvm_cov = llvm_bin_dir / "llvm-cov"
    if not llvm_profdata.is_file() or not llvm_cov.is_file():
        msg = f"Missing llvm-profdata or llvm-cov under {llvm_bin_dir}"
        raise RuntimeError(msg)

    wasi_sdk_root = repo_root / ".wasm-cache" / "wasi-sdk"
    p2_dirs = sorted(wasi_sdk_root.glob("*/share/wasi-sysroot/lib/wasm32-wasip2"))
    adapter = repo_root / ".wasm-cache" / "adapters" / "wasi_snapshot_preview1.command.wasm"
    if not p2_dirs or not adapter.is_file():
        msg = f"Missing WASI P2 sysroot or preview1 adapter under {repo_root / '.wasm-cache'}"
        raise RuntimeError(msg)
    return ToolchainPaths(
        repo_root=repo_root,
        wasmtime=wasmtime_bin,
        llvm_profdata=llvm_profdata,
        llvm_cov=llvm_cov,
        wasip2_lib_dir=p2_dirs[-1],
        wasip1_adapter=adapter,
    )


def detect_profraw_version(
    work_dir: Path,
    env: Mapping[str, str],
    runner: CommandRunner,
) -> int:
    """Detects the active nightly ``instrprof`` raw header version via a 1-line native probe.

    Args:
        work_dir: Scratch directory for probe binary and ``.profraw``.
        env: Base environment dictionary.
        runner: Subprocess execution callback.

    Returns:
        64-bit integer ``.profraw`` version word (e.g. ``11``).

    Raises:
        RuntimeError: If compiling or running the native probe fails.
    """
    probe_dir = work_dir / "profraw_probe"
    probe_dir.mkdir(parents=True, exist_ok=True)
    probe_rs = probe_dir / "probe.rs"
    probe_bin = probe_dir / "probe_bin"
    probe_raw = probe_dir / "probe.profraw"
    probe_rs.write_text("fn main() {}\n", encoding="utf-8")
    comp = runner(
        [
            "rustc",
            "+nightly",
            "-C",
            "instrument-coverage",
            str(probe_rs),
            "-o",
            str(probe_bin),
        ],
        env,
        probe_dir,
        None,
    )
    if comp.returncode != 0:
        msg = f"Native profraw probe compile failed: {comp.stderr.decode('utf-8', 'replace')}"
        raise RuntimeError(msg)
    run_env = dict(env)
    run_env["LLVM_PROFILE_FILE"] = str(probe_raw)
    exec_out = runner([str(probe_bin)], run_env, probe_dir, None)
    if exec_out.returncode != 0 or not probe_raw.is_file():
        msg = "Native profraw probe execution failed to emit probe.profraw"
        raise RuntimeError(msg)
    raw_bytes = probe_raw.read_bytes()
    return int(struct.unpack_from("<Q", raw_bytes, 8)[0])


def write_rustc_wrapper_script(work_dir: Path, script_path: Path) -> Path:
    """Creates an executable ``RUSTC_WORKSPACE_WRAPPER`` trampoline invoking this script.

    Preserves the existing file and modification timestamp when the contents already match so
    Cargo incremental fingerprints are not invalidated across runs.

    Args:
        work_dir: Directory where ``rustc_wrapper.sh`` is written.
        script_path: Absolute path to ``wasm_guest_coverage.py``.

    Returns:
        Path to the executable wrapper script.
    """
    work_dir.mkdir(parents=True, exist_ok=True)
    wrapper = work_dir / "rustc_wrapper.sh"
    content = f'#!/bin/sh\nexec "{sys.executable}" "{script_path}" --internal-rustc-wrapper "$@"\n'
    if not wrapper.is_file() or wrapper.read_text(encoding="utf-8") != content:
        wrapper.write_text(content, encoding="utf-8")
        wrapper.chmod(0o755)
    return wrapper


def ensure_host_cov_json(
    host_cov_arg: Path | None,
    work_dir: Path,
    cargo_target_dir: Path,
    repo_root: Path,
    env: Mapping[str, str],
    runner: CommandRunner,
) -> LlvmCovExportJson:
    """Loads ``--host-cov-json`` if supplied, or runs ``cargo +nightly llvm-cov`` for the 5 crates.

    Args:
        host_cov_arg: Optional path to precomputed native ``llvm-cov export`` JSON.
        work_dir: Scratch directory for generated ``host_cov.json``.
        cargo_target_dir: Cargo target directory root.
        repo_root: Repository root directory.
        env: Base environment dictionary.
        runner: Subprocess execution callback.

    Returns:
        Parsed ``llvm-cov export`` JSON dictionary for the native host.

    Raises:
        RuntimeError: If ``cargo +nightly llvm-cov`` fails.
    """
    if host_cov_arg is not None:
        return cast("LlvmCovExportJson", json.loads(host_cov_arg.read_text(encoding="utf-8")))
    out_json = work_dir / "host_cov.json"
    host_env = dict(env)
    host_cov_dir = str(cargo_target_dir / "host_cov")
    host_env["CARGO_TARGET_DIR"] = host_cov_dir
    host_env["CARGO_LLVM_COV_TARGET_DIR"] = host_cov_dir
    cmd: list[str] = ["cargo", "+nightly", "llvm-cov"]
    for pkg in RUNTIME_PACKAGES:
        cmd.extend(["-p", pkg])
    cmd.extend(
        [
            "--all-targets",
            "--branch",
            "--include-build-script",
            "--json",
            "--output-path",
            str(out_json),
        ]
    )
    res = runner(cmd, host_env, repo_root, None)
    if res.returncode != 0 or not out_json.is_file():
        msg = f"Native cargo llvm-cov failed: {res.stderr.decode('utf-8', 'replace')}"
        raise RuntimeError(msg)
    return cast("LlvmCovExportJson", json.loads(out_json.read_text(encoding="utf-8")))


def build_wasm_target_runner(
    target: str,
    tools: ToolchainPaths,
    cargo_target_dir: Path,
    wrapper_path: Path,
    env: Mapping[str, str],
    runner: CommandRunner,
) -> Path:
    """Builds ``wasm_guest_cov_runner`` for ``target`` with workspace-only branch coverage.

    Args:
        target: Target triple (one of ``WASM_TARGETS``).
        tools: Discovered toolchain paths.
        cargo_target_dir: Cargo target directory for WASM builds.
        wrapper_path: Path to executable ``RUSTC_WORKSPACE_WRAPPER`` script.
        env: Base environment dictionary.
        runner: Subprocess execution callback.

    Returns:
        Path to compiled ``wasm_guest_cov_runner.wasm`` artifact.

    Raises:
        RuntimeError: If ``cargo +nightly build`` fails.
    """
    b_env = dict(env)
    b_env["CARGO_TARGET_DIR"] = str(cargo_target_dir)
    b_env["RUSTC_WORKSPACE_WRAPPER"] = str(wrapper_path)
    env_key = f"CARGO_TARGET_{target.upper().replace('-', '_')}_RUSTFLAGS"
    rustflags = [
        "-C",
        "opt-level=0",
        "-C",
        "strip=none",
        "-C",
        "link-arg=--no-gc-sections",
        "-C",
        "link-arg=--max-memory=134217728",
    ]
    if target == "wasm32-wasip2":
        rustflags.extend(
            [
                "-L",
                f"native={tools.wasip2_lib_dir}",
                "-C",
                f"link-arg=--adapt=wasi_snapshot_preview1={tools.wasip1_adapter}",
            ]
        )
    b_env[env_key] = " ".join(rustflags)
    cmd: list[str] = ["cargo", "+nightly", "build"]
    if target != "wasm32-wasip1":
        cmd.extend(["-Z", "build-std=std,panic_abort"])
    cmd.extend(
        [
            "-p",
            "coblang-rt-abi",
            "--example",
            "wasm_guest_cov_runner",
            "--target",
            target,
        ]
    )
    out = runner(cmd, b_env, tools.repo_root, None)
    wasm_path = cargo_target_dir / target / "debug" / "examples" / "wasm_guest_cov_runner.wasm"
    if out.returncode != 0 or not wasm_path.is_file():
        msg = f"Failed building {target}: {out.stderr.decode('utf-8', 'replace')}"
        raise RuntimeError(msg)
    return wasm_path


def wasmtime_flags_for_target(target: str) -> list[str]:
    """Returns target-specific Wasmtime engine flags required under ``--no-gc-sections``.

    Args:
        target: WebAssembly target triple.

    Returns:
        List of ``-W`` / ``-S`` CLI flags for ``wasmtime run``.
    """
    if target == "wasm64-unknown-unknown":
        return ["-W", "memory64=y"]
    if target == "wasm32-wasip2":
        return [
            "-W",
            "component-model-async=y",
            "-W",
            "component-model-async-builtins=y",
            "-W",
            "component-model-error-context=y",
            "-S",
            "http=y",
            "-S",
            "cli-exit-with-code=y",
            "-S",
            "network-error-code=y",
            "-S",
            "config=y",
            "-S",
            "keyvalue=y",
            "-S",
            "tls=y",
        ]
    return []


def run_wasm_target_modes(
    target: str,
    wasm_path: Path,
    profraw_version: int,
    tools: ToolchainPaths,
    work_dir: Path,
    env: Mapping[str, str],
    runner: CommandRunner,
) -> LlvmCovExportJson:
    """Executes all guest test modes for ``target`` under Wasmtime and exports ``llvm-cov`` JSON.

    Args:
        target: WebAssembly target triple.
        wasm_path: Path to instrumented ``wasm_guest_cov_runner.wasm``.
        profraw_version: Detected 64-bit ``.profraw`` version word.
        tools: Discovered toolchain paths.
        work_dir: Scratch directory for sandboxes, ``.profraw``, and ``.profdata``.
        env: Base environment dictionary.
        runner: Subprocess execution callback.

    Returns:
        Parsed ``llvm-cov export`` JSON dictionary for ``target``.

    Raises:
        RuntimeError: If any guest invocation, ``llvm-profdata``, or ``llvm-cov`` fails.
    """
    t_dir = work_dir / target
    sandbox = t_dir / "sandbox"
    tmp_box = t_dir / "tmp_box"
    sandbox.mkdir(parents=True, exist_ok=True)
    tmp_box.mkdir(parents=True, exist_ok=True)

    modes: list[tuple[str, int, bool]] = [
        ("main", 0, True),
        ("no-preopen", 0, False),
        ("exit-sigterm", 15, True),
        ("exit-sighandler", 11, True),
    ]
    if target.endswith("unknown-unknown"):
        modes.append(("exit-freestanding", 0, True))

    wt_flags = wasmtime_flags_for_target(target)
    profraw_paths: list[Path] = []
    for mode_name, expected_rc, with_preopen in modes:
        raw_out = t_dir / f"{mode_name}.profraw"
        cmd: list[str] = [str(tools.wasmtime), "run", "-O", "opt-level=0", *wt_flags]
        if with_preopen:
            guest_out = f"_{mode_name}.profraw"
            raw_out = sandbox / guest_out
            cmd.extend(
                [
                    f"--dir={sandbox}::.",
                    f"--dir={tmp_box}::/tmp",
                    "--env",
                    f"COBLANG_PROFRAW_OUT={guest_out}",
                ]
            )
        else:
            cmd.extend(["--env", "COBLANG_PROFRAW_OUT=-"])
        cmd.extend(
            [
                "--env",
                f"COBLANG_PROFRAW_VERSION={profraw_version}",
                "--env",
                f"COBLANG_COV_MODE={mode_name}",
                str(wasm_path),
            ]
        )
        stdin_seed = b"STDIN1\nSTDIN2\nSTDIN3\n" if mode_name == "main" else b""
        res = runner(cmd, env, sandbox, stdin_seed)
        allowed_rcs = (expected_rc, 1) if target == "wasm32-wasip2" and expected_rc != 0 else (expected_rc,)
        if res.returncode not in allowed_rcs:
            msg = (
                f"Wasmtime {target} ({mode_name}) exited {res.returncode} "
                f"(expected {allowed_rcs}): {res.stderr.decode('utf-8', 'replace')}"
            )
            raise RuntimeError(msg)
        if not with_preopen:
            raw_out.write_bytes(res.stdout)
        if not raw_out.is_file() or raw_out.stat().st_size == 0:
            msg = f"Missing or empty .profraw for {target} ({mode_name})"
            raise RuntimeError(msg)
        profraw_paths.append(raw_out)

    names_bytes = extract_profraw_names(profraw_paths[0].read_bytes())
    cov_wasm = t_dir / "wasm_guest_cov_runner.cov.wasm"
    cov_wasm.write_bytes(append_prf_names_custom_section(wasm_path.read_bytes(), names_bytes))

    profdata = t_dir / f"{target}.profdata"
    merge_res = runner(
        [
            str(tools.llvm_profdata),
            "merge",
            "-sparse",
            *[str(p) for p in profraw_paths],
            "-o",
            str(profdata),
        ],
        env,
        t_dir,
        None,
    )
    if merge_res.returncode != 0:
        msg = f"llvm-profdata merge failed for {target}: {merge_res.stderr.decode('utf-8', 'replace')}"
        raise RuntimeError(msg)

    export_res = runner(
        [str(tools.llvm_cov), "export", str(cov_wasm), f"-instr-profile={profdata}"],
        env,
        tools.repo_root,
        None,
    )
    if export_res.returncode != 0:
        msg = f"llvm-cov export failed for {target}: {export_res.stderr.decode('utf-8', 'replace')}"
        raise RuntimeError(msg)
    return cast("LlvmCovExportJson", json.loads(export_res.stdout.decode("utf-8")))


def default_work_root() -> Path:
    """Selects ``tempfile.gettempdir()``, falling back to ``/Volumes/SharedCargoTarget`` if `/tmp` has `< 4 GiB` free.

    Returns:
        Base directory path for temporary WebAssembly coverage workspaces.
    """
    tmp_base = Path(tempfile.gettempdir())
    shared = Path("/Volumes/SharedCargoTarget")
    base = shared if shared.is_dir() and shutil.disk_usage(tmp_base).free < 4 * 1024 * 1024 * 1024 else tmp_base
    return base / "wasm_cov_work"


def run_coverage_verification(
    repo_root: Path,
    host_cov_json: Path | None,
    work_dir: Path | None,
    cargo_target_dir: Path | None,
    keep_work_dir: bool,
    runner: CommandRunner = default_command_runner,
    out_stream: io.TextIOBase | None = None,
) -> int:
    """Executes the full 4-target WebAssembly guest coverage build, run, and 100% audit.

    Args:
        repo_root: Repository root directory.
        host_cov_json: Optional precomputed native ``llvm-cov export`` JSON file path.
        work_dir: Optional scratch workspace directory (auto-created and cleaned when ``None``).
        cargo_target_dir: Optional Cargo target directory for WASM builds.
        keep_work_dir: Preserve ``work_dir`` on completion when ``True``.
        runner: Subprocess execution callback.
        out_stream: Output text stream for status/error summaries (defaults to ``sys.stdout``).

    Returns:
        Process exit status (``0`` when 100.00% verified, ``1`` on coverage gaps).
    """
    stream = out_stream if out_stream is not None else sys.stdout
    owns_work_dir = work_dir is None
    active_work = work_dir if work_dir is not None else default_work_root() / f"run_{os.getpid()}"
    active_work.mkdir(parents=True, exist_ok=True)
    tmp_dir = active_work / "tmp"
    tmp_dir.mkdir(parents=True, exist_ok=True)
    active_target = cargo_target_dir if cargo_target_dir is not None else (active_work / "target")

    env = dict(os.environ)
    env["TMPDIR"] = str(tmp_dir)

    try:
        tools = discover_toolchain_paths(repo_root, runner, env)
        prof_ver = detect_profraw_version(active_work, env, runner)
        wrapper = write_rustc_wrapper_script(
            active_target, Path(__file__).resolve().parent.parent / "wasm_guest_coverage.py"
        )
        host_raw = ensure_host_cov_json(
            host_cov_json,
            active_work,
            active_target,
            repo_root,
            env,
            runner,
        )
        host_map = parse_llvm_cov_export(host_raw, repo_root)

        wasm_maps: dict[str, dict[str, FileCoverageMap]] = {}
        for target in WASM_TARGETS:
            wasm_bin = build_wasm_target_runner(
                target,
                tools,
                active_target,
                wrapper,
                env,
                runner,
            )
            wasm_raw = run_wasm_target_modes(
                target,
                wasm_bin,
                prof_ver,
                tools,
                active_work,
                env,
                runner,
            )
            wasm_maps[target] = parse_llvm_cov_export(wasm_raw, repo_root)

        violations = verify_100_percent_coverage(host_map, wasm_maps)
        if violations:
            stream.write(f"WebAssembly guest coverage verification FAILED ({len(violations)} gaps):\n")
            for item in violations:
                stream.write(f"  - {item}\n")
            return 1

        wasi_pal_maps = [
            fm
            for rel, fm in wasm_maps["wasm32-unknown-unknown"].items()
            if rel == "crates/coblang-rt-abi/src/wasi_pal.rs" or rel.startswith("crates/coblang-rt-abi/src/wasi_pal/")
        ]
        stream.write(
            "WebAssembly guest runtime coverage 100.00% VERIFIED across "
            f"{', '.join(WASM_TARGETS)} "
            f"(wasi_pal: {sum(len(m.functions) for m in wasi_pal_maps)} fns, "
            f"{sum(len(m.lines) for m in wasi_pal_maps)} lines, "
            f"{sum(len(m.regions) for m in wasi_pal_maps)} regions, "
            f"{sum(len(m.branches) * 2 for m in wasi_pal_maps)} branch outcomes).\n"
        )
        return 0
    finally:
        if owns_work_dir and not keep_work_dir and active_work.exists():
            shutil.rmtree(active_work, ignore_errors=True)


def run_internal_rustc_wrapper(
    wrapper_args: Sequence[str],
    exec_fn: Callable[[str, list[str]], object] = os.execvp,
) -> int:
    """Executes the transformed ``rustc`` invocation when called via ``--internal-rustc-wrapper``.

    Args:
        wrapper_args: Arguments following ``--internal-rustc-wrapper``.
        exec_fn: Process replacement callback (defaults to ``os.execvp``).

    Returns:
        Zero on completion when ``exec_fn`` returns in unit tests.
    """
    cmd = compute_wrapped_rustc_cmd(wrapper_args)
    exec_fn(cmd[0], cmd)
    return 0


def build_arg_parser() -> argparse.ArgumentParser:
    """Constructs the command-line argument parser for ``wasm_guest_coverage.py``.

    Returns:
        Configured ``argparse.ArgumentParser`` instance.
    """
    parser = argparse.ArgumentParser(
        description="Verify 100.00% WebAssembly guest runtime unit-test coverage across all 4 targets."
    )
    parser.add_argument(
        "--host-cov-json",
        type=Path,
        default=None,
        help="Optional path to precomputed native llvm-cov export JSON.",
    )
    parser.add_argument(
        "--work-dir",
        type=Path,
        default=None,
        help="Optional scratch directory (defaults to /Volumes/SharedCargoTarget/wasm_cov_work/run_<pid>).",
    )
    parser.add_argument(
        "--cargo-target-dir",
        type=Path,
        default=None,
        help="Optional Cargo target directory for WASM guest builds.",
    )
    parser.add_argument(
        "--keep-work-dir",
        action="store_true",
        help="Preserve temporary work directory after completion.",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run deterministic unit self-tests for 100%% script coverage.",
    )
    return parser
