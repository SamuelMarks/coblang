# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Incremental & clean-slate Rust `cargo +nightly llvm-cov`, C17 FFI, and WASM guest coverage gates."""

from __future__ import annotations

import contextlib
import glob
import hashlib
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
from collections.abc import Mapping, Sequence

from coblang_quality.errors import CoblangToolError, CoblangToolErrorCode
from coblang_quality.toolchain_env import (
    compute_tree_fingerprint,
    cross_platform_file_lock,
    run_checked_step,
)

_STDLIB_IGNORE_REGEX: str = r"(/|\\)rustlib(/|\\)src(/|\\)rust(/|\\)library(/|\\)"


def resolve_llvm_cov_dir(repo_root: pathlib.Path, env: dict[str, str]) -> pathlib.Path:
    """Resolves `CARGO_LLVM_COV_TARGET_DIR` and marks it with `CACHEDIR.TAG`.

    Args:
        repo_root: Repository root directory.
        env: Subprocess environment dictionary.

    Returns:
        Initialized `llvm-cov` target directory path.

    Raises:
        CoblangToolError: If `cargo metadata` fails when probing the base target directory.
    """
    existing = env.get("CARGO_LLVM_COV_TARGET_DIR")
    if existing:
        cov_dir = pathlib.Path(existing)
    elif env.get("CARGO_TARGET_DIR"):
        cov_dir = pathlib.Path(env["CARGO_TARGET_DIR"]) / "llvm-cov-coblang"
    else:
        proc = subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--no-deps"],
            cwd=repo_root,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode != 0:
            raise CoblangToolError(
                CoblangToolErrorCode.SUBPROCESS_FAILED,
                "cargo_metadata",
                f"cargo metadata failed: {proc.stderr.strip()}",
            )
        target_dir = pathlib.Path(str(json.loads(proc.stdout)["target_directory"]))
        cov_dir = target_dir / "llvm-cov-coblang"

    cov_dir.mkdir(parents=True, exist_ok=True)
    (cov_dir / "CACHEDIR.TAG").write_text("Signature: 8a477f597d28d172789f06886806bc55\n", encoding="utf-8")
    return cov_dir


def _purge_stale_profraw_files(cov_dir: pathlib.Path) -> None:
    """Removes stale `*.profraw` and `*.profdata` artifacts inside `cov_dir` for `--no-clean` runs.

    Args:
        cov_dir: Active `CARGO_LLVM_COV_TARGET_DIR` directory.
    """
    for ext in ("*.profraw", "*.profdata"):
        for prof_file in cov_dir.rglob(ext):
            with contextlib.suppress(OSError):
                prof_file.unlink()


def _compute_cov_toolchain_stamp(repo_root: pathlib.Path, env: dict[str, str]) -> dict[str, str]:
    """Computes the `(rustc_nightly, cargo_lock_sha256, rustflags)` coverage cache fingerprint.

    Args:
        repo_root: Repository root directory.
        env: Subprocess environment dictionary.

    Returns:
        Deterministic dictionary written to `.cov-toolchain-stamp.json`.
    """
    rustc_proc = subprocess.run(
        ["rustc", "+nightly", "--version"],
        cwd=repo_root,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    lock_file = repo_root / "Cargo.lock"
    lock_sha = hashlib.sha256(lock_file.read_bytes()).hexdigest() if lock_file.is_file() else "absent"
    return {
        "rustc_nightly": rustc_proc.stdout.strip(),
        "cargo_lock_sha256": lock_sha,
        "rustflags": env.get("RUSTFLAGS", ""),
    }


def run_coverage_gate(
    repo_root: pathlib.Path,
    env: dict[str, str],
    *,
    clean_workspace: bool = True,
    run_doctests: bool = False,
) -> None:
    """Executes Gate 6 (`cargo +nightly llvm-cov --workspace --branch`) verifying 100.00% coverage.

    Supports both full clean-slate mode (`clean_workspace=True`, default for CI and `check-quality.sh`)
    and fast incremental mode (`clean_workspace=False` via `--no-clean`, default for `--precommit-test`).

    Args:
        repo_root: Repository root directory.
        env: Subprocess environment dictionary.
        clean_workspace: When `True`, runs `llvm-cov clean --workspace`; when `False`, preserves incremental artifacts.
        run_doctests: When `True`, runs `cargo test --workspace --doc --locked --quiet` alongside `llvm-cov`.

    Raises:
        CoblangToolError: If `llvm-cov` or any 100% function, line, branch, or region check fails.
    """
    cov_dir = resolve_llvm_cov_dir(repo_root, env)
    cov_env = dict(env)
    cov_env["CARGO_LLVM_COV_TARGET_DIR"] = str(cov_dir)
    lock_path = cov_dir / ".check-quality.lock"

    cleanup_patterns = (
        "debug/build/coblang-*",
        "debug/deps/libcoblang*",
        "debug/deps/coblang*",
        "debug/libcoblang_rt*",
        "debug/coblang_rt*",
        "debug/coblang*",
        "debug/cobc*",
        "debug/gcobol*",
    )
    with cross_platform_file_lock(lock_path):
        summary_json = cov_dir / "llvm-cov-summary.json"
        stamp_path = cov_dir / ".cov-toolchain-stamp.json"
        current_stamp = _compute_cov_toolchain_stamp(repo_root, cov_env)
        effective_clean = clean_workspace
        if not effective_clean:
            prior_stamp = json.loads(stamp_path.read_text(encoding="utf-8")) if stamp_path.is_file() else None
            if prior_stamp != current_stamp:
                effective_clean = True
        if effective_clean:
            for pattern in cleanup_patterns:
                for entry in glob.glob(str(cov_dir / pattern)):
                    entry_path = pathlib.Path(entry)
                    if entry_path.is_dir() and not entry_path.is_symlink():
                        shutil.rmtree(entry_path, ignore_errors=True)
                    else:
                        with contextlib.suppress(OSError):
                            entry_path.unlink()
            subprocess.run(
                ["cargo", "+nightly", "llvm-cov", "clean", "--workspace"],
                cwd=repo_root,
                env=cov_env,
                check=True,
            )
            cov_cmd = [
                "cargo",
                "+nightly",
                "llvm-cov",
                "--workspace",
                "--branch",
                "--include-build-script",
                "--ignore-filename-regex",
                _STDLIB_IGNORE_REGEX,
                "--json",
                "--summary-only",
                "--output-path",
                str(summary_json),
            ]
        else:
            _purge_stale_profraw_files(cov_dir)
            cov_cmd = [
                "cargo",
                "+nightly",
                "llvm-cov",
                "--no-clean",
                "--workspace",
                "--branch",
                "--ignore-filename-regex",
                _STDLIB_IGNORE_REGEX,
                "--quiet",
                "--json",
                "--summary-only",
                "--output-path",
                str(summary_json),
            ]

        subprocess.run(cov_cmd, cwd=repo_root, env=cov_env, check=True)
        stamp_path.write_text(
            json.dumps(current_stamp, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
        )
        report = json.loads(summary_json.read_text(encoding="utf-8"))

    if run_doctests:
        run_checked_step(
            ["cargo", "test", "--workspace", "--doc", "--locked", "--quiet"],
            repo_root,
            env,
        )

    totals = report["data"][0]["totals"]
    failed_metrics: list[str] = []
    for metric in ("functions", "lines", "branches", "regions"):
        info = totals[metric]
        count = int(info["count"])
        covered = int(info["covered"])
        pct = float(info["percent"])
        print(f"  {metric:10s}: {covered}/{count} ({pct:.2f}%)")
        if count > 0 and covered != count:
            failed_metrics.append(f"{metric} ({covered}/{count})")
            print(
                f"Coverage gate failed: {metric} covered {covered}/{count}",
                file=sys.stderr,
            )
            for file_entry in report["data"][0].get("files", []):
                sm = file_entry["summary"][metric]
                if int(sm["count"]) > 0 and int(sm["covered"]) != int(sm["count"]):
                    print(
                        f"  uncovered {metric} in {file_entry['filename']}: {sm['covered']}/{sm['count']}",
                        file=sys.stderr,
                    )
    if failed_metrics:
        raise CoblangToolError(
            CoblangToolErrorCode.COVERAGE_INCOMPLETE,
            "llvm_cov",
            f"coverage below 100%: {', '.join(failed_metrics)}",
        )
    verify_c_ffi_llvm_cov_harness(repo_root, cov_env)
    verify_wasm_guest_coverage_if_available(
        repo_root,
        cov_env,
        cov_dir=cov_dir,
        clean_workspace=effective_clean,
    )


def _clean_wasm_workspace_artifacts(wasm_target_dir: pathlib.Path) -> None:
    """Removes workspace `coblang*` and `wasm_guest_cov_runner*` outputs while preserving `build-std`.

    Args:
        wasm_target_dir: Persistent Cargo target directory for WASM guest coverage builds.
    """
    patterns = (
        "wasm*/debug/examples/*wasm_guest_cov_runner*",
        "wasm*/debug/deps/*coblang*",
        "wasm*/debug/build/coblang-*",
    )
    for pat in patterns:
        for raw_entry in glob.glob(str(wasm_target_dir / pat)):
            entry = pathlib.Path(raw_entry)
            if entry.is_dir() and not entry.is_symlink():
                shutil.rmtree(entry, ignore_errors=True)
            else:
                with contextlib.suppress(OSError):
                    entry.unlink()


def verify_wasm_guest_coverage_if_available(
    repo_root: pathlib.Path,
    env: dict[str, str],
    *,
    is_windows: bool = os.name == "nt",
    cov_dir: pathlib.Path | None = None,
    clean_workspace: bool = True,
) -> None:
    """Executes `scripts/wasm_guest_coverage.py` when `wasmtime` and the runner script are present.

    Args:
        repo_root: Repository root directory.
        env: Subprocess environment dictionary.
        is_windows: Whether `.exe` executable suffixes apply when probing `.wasm-cache`.
        cov_dir: Optional `CARGO_LLVM_COV_TARGET_DIR` enabling `--host-cov-json` export and incremental caching.
        clean_workspace: When `True`, cleans workspace WASM artifacts and bypasses `.wasm-guest-cov-stamp.json`.
    """
    wasm_script = repo_root / "scripts" / "wasm_guest_coverage.py"
    if is_windows or not wasm_script.is_file():
        return
    cached_wt = repo_root / ".wasm-cache" / "wasmtime" / "bin" / "wasmtime"
    cached_adapter = repo_root / ".wasm-cache" / "adapters" / "wasi_snapshot_preview1.command.wasm"
    if not cached_wt.is_file() and not (
        cached_adapter.is_file() and shutil.which("wasmtime", path=env.get("PATH")) is not None
    ):
        return
    if cov_dir is None:
        run_checked_step([sys.executable, str(wasm_script)], repo_root, env)
        return

    wasm_stamp = {
        "toolchain": _compute_cov_toolchain_stamp(repo_root, env),
        "tree": compute_tree_fingerprint(repo_root, (".rs", ".toml", ".lock", ".py")),
    }
    stamp_file = cov_dir / ".wasm-guest-cov-stamp.json"
    if (
        not clean_workspace
        and stamp_file.is_file()
        and json.loads(stamp_file.read_text(encoding="utf-8")) == wasm_stamp
    ):
        return

    host_export_json = cov_dir / "llvm-cov-host-export.json"
    run_checked_step(
        [
            "cargo",
            "+nightly",
            "llvm-cov",
            "report",
            "--workspace",
            "--branch",
            "--ignore-filename-regex",
            _STDLIB_IGNORE_REGEX,
            "--json",
            "--output-path",
            str(host_export_json),
        ],
        repo_root,
        env,
    )
    wasm_target_dir = pathlib.Path(env.get("COBLANG_WASM_COV_TARGET_DIR") or str(cov_dir / "wasm-guest-cov"))
    if clean_workspace and wasm_target_dir.is_dir():
        _clean_wasm_workspace_artifacts(wasm_target_dir)
    run_checked_step(
        [
            sys.executable,
            str(wasm_script),
            "--host-cov-json",
            str(host_export_json),
            "--cargo-target-dir",
            str(wasm_target_dir),
        ],
        repo_root,
        env,
    )
    stamp_file.write_text(
        json.dumps(wasm_stamp, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )


def run_scoped_incremental_coverage_gate(
    repo_root: pathlib.Path,
    env: dict[str, str],
    direct_pkgs: Sequence[str],
    affected_pkgs: Sequence[str],
    direct_rel_dirs: Sequence[str],
    *,
    run_doctests: bool = True,
) -> None:
    """Runs incremental `llvm-cov --no-clean` scoped to `direct_pkgs` (expanding to `affected_pkgs` if needed).

    Args:
        repo_root: Repository root directory.
        env: Subprocess environment dictionary.
        direct_pkgs: Directly modified workspace package names.
        affected_pkgs: Transitive reverse-dependent workspace package names including `direct_pkgs`.
        direct_rel_dirs: Repository-relative POSIX directories of `direct_pkgs`.
        run_doctests: Whether to execute `cargo test --doc` on `direct_pkgs`.

    Raises:
        CoblangToolError: If any file inside `direct_rel_dirs` falls below 100.00% fn/line/branch/region coverage.
    """
    cov_dir = resolve_llvm_cov_dir(repo_root, env)
    cov_env = dict(env)
    cov_env["CARGO_LLVM_COV_TARGET_DIR"] = str(cov_dir)
    root_norm = repo_root.resolve().as_posix().rstrip("/") + "/"
    prefixes = tuple(f"{d.strip('/')}/" for d in direct_rel_dirs)

    def _run_pkg_subset(pkgs: Sequence[str]) -> list[str]:
        """Executes `cargo +nightly llvm-cov --no-clean` for `pkgs` and checks `direct_rel_dirs` for 100%.

        Args:
            pkgs: Package names passed via `-p`.

        Returns:
            List of human-readable coverage gap strings (`[]` when 100.00% covered).
        """
        _purge_stale_profraw_files(cov_dir)
        scoped_json = cov_dir / "llvm-cov-scoped-summary.json"
        pkg_args = [tok for p in pkgs for tok in ("-p", p)]
        run_checked_step(
            [
                "cargo",
                "+nightly",
                "llvm-cov",
                "--no-clean",
                *pkg_args,
                "--branch",
                "--ignore-filename-regex",
                _STDLIB_IGNORE_REGEX,
                "--quiet",
                "--json",
                "--summary-only",
                "--output-path",
                str(scoped_json),
            ],
            repo_root,
            cov_env,
        )
        scoped_report = json.loads(scoped_json.read_text(encoding="utf-8"))
        matched_files = 0
        gaps: list[str] = []
        for file_entry in scoped_report["data"][0].get("files", []):
            raw_fn = str(file_entry.get("filename", "")).replace("\\", "/")
            rel_fn = raw_fn[len(root_norm) :] if raw_fn.startswith(root_norm) else raw_fn
            if not rel_fn.startswith(prefixes):
                continue
            matched_files += 1
            for metric in ("functions", "lines", "branches", "regions"):
                sm = file_entry["summary"][metric]
                cnt = int(sm["count"])
                cov = int(sm["covered"])
                if cnt > 0 and cov != cnt:
                    gaps.append(f"{rel_fn} {metric} {cov}/{cnt}")
        if matched_files == 0:
            gaps.append(f"no instrumented files matched {list(prefixes)}")
        return gaps

    with cross_platform_file_lock(cov_dir / ".check-quality.lock"):
        cov_gaps = _run_pkg_subset(direct_pkgs)
        if cov_gaps and tuple(affected_pkgs) != tuple(direct_pkgs):
            cov_gaps = _run_pkg_subset(affected_pkgs)
        if cov_gaps:
            raise CoblangToolError(
                CoblangToolErrorCode.COVERAGE_INCOMPLETE,
                "llvm_cov_scoped",
                f"scoped coverage below 100%: {', '.join(cov_gaps)}",
            )

    if run_doctests:
        doc_pkg_args = [tok for p in direct_pkgs for tok in ("-p", p)]
        run_checked_step(
            ["cargo", "test", *doc_pkg_args, "--doc", "--locked", "--quiet"],
            repo_root,
            env,
        )


def _resolve_clang_llvm_cov_tools(env: dict[str, str], *, is_windows: bool = os.name == "nt") -> tuple[str, str, str]:
    """Locates a matching `(clang, llvm-profdata, llvm-cov)` tool triple for C FFI coverage.

    Args:
        env: Subprocess environment dictionary containing optional `MLIR_SYS_*_PREFIX` variables.
        is_windows: Whether `.exe` executable suffixes and MSVC LLVM paths should be probed.

    Returns:
        Tuple of `(clang_bin, llvm_profdata_bin, llvm_cov_bin)` executable paths.

    Raises:
        CoblangToolError: If a complete `(clang, llvm-profdata, llvm-cov)` tool triple cannot be found.
    """
    ext = ".exe" if is_windows else ""
    env_prefixes = [
        env.get(key, "").strip()
        for key in (
            "MLIR_SYS_230_PREFIX",
            "MLIR_SYS_200_PREFIX",
            "LLVM_SYS_231_PREFIX",
            "LLVM_SYS_201_PREFIX",
        )
    ]
    vs_llvm_bins = [env.get(key, "").strip() for key in ("llvmX64", "llvmArm64")]
    vc_install = env.get("VCINSTALLDIR", "").strip()
    if vc_install:
        vc_root = pathlib.Path(vc_install) / "Tools" / "Llvm"
        vs_llvm_bins.extend((str(vc_root / "x64" / "bin"), str(vc_root / "ARM64" / "bin")))
    static_prefixes = (
        "/opt/homebrew/opt/llvm@23",
        "/opt/homebrew/opt/llvm",
        "/opt/homebrew/opt/llvm@20",
        "/usr/local/opt/llvm@23",
        "/usr/local/opt/llvm",
        "/usr/local/opt/llvm@20",
        "/usr/lib/llvm-23",
        "/usr/lib/llvm-20",
        "C:/llvm-mlir-23",
        "C:/llvm-mlir-23-x64",
        "C:/llvm-mlir-23-arm64",
        "C:/llvm-mlir-20",
        "C:/llvm-mlir-20-x64",
        "C:/llvm-mlir-20-arm64",
        "C:/Program Files/LLVM",
    )
    candidate_bin_dirs: list[pathlib.Path] = []
    for raw_prefix in env_prefixes:
        if raw_prefix:
            candidate_bin_dirs.append(pathlib.Path(raw_prefix) / "bin")
    for raw_bin in vs_llvm_bins:
        if raw_bin:
            candidate_bin_dirs.append(pathlib.Path(raw_bin))
    candidate_bin_dirs.extend(pathlib.Path(raw_prefix) / "bin" for raw_prefix in static_prefixes)

    valid_triples: list[tuple[str, str, str]] = []
    for bin_dir in candidate_bin_dirs:
        clang_p = bin_dir / f"clang{ext}"
        prof_p = bin_dir / f"llvm-profdata{ext}"
        cov_p = bin_dir / f"llvm-cov{ext}"
        if clang_p.is_file() and prof_p.is_file() and cov_p.is_file():
            triple = (str(clang_p), str(prof_p), str(cov_p))
            if not is_windows:
                return triple
            valid_triples.append(triple)

    if valid_triples:
        for triple in valid_triples:
            if _discover_windows_clang_profile_lib_dir(triple[0]) is not None:
                return triple
        return valid_triples[0]

    raw_path = env.get("PATH")
    if is_windows and raw_path is not None:
        sep = ";"
        filtered = [
            entry
            for entry in raw_path.split(sep)
            if entry and not any(tok in entry.lower() for tok in ("mingw", "msys", "strawberry"))
        ]
        path_arg: str | None = sep.join(filtered)
    else:
        path_arg = raw_path
    clang_w = shutil.which("clang", path=path_arg)
    prof_w = shutil.which("llvm-profdata", path=path_arg)
    cov_w = shutil.which("llvm-cov", path=path_arg)
    if clang_w and prof_w and cov_w:
        return clang_w, prof_w, cov_w
    raise CoblangToolError(
        CoblangToolErrorCode.TOOLCHAIN_MISSING,
        "c_ffi_cov",
        "C FFI coverage gate requires `clang`, `llvm-profdata`, and `llvm-cov`",
    )


def _discover_windows_clang_profile_lib_dir(
    clang_bin: str,
    env: Mapping[str, str] | None = None,
) -> str | None:
    """Locates the directory holding `clang_rt.profile*.lib` for `clang_bin` on Windows MSVC.

    Args:
        clang_bin: Resolved `clang.exe` path.
        env: Optional environment dictionary providing `VCINSTALLDIR` / `VCToolsInstallDir` fallback roots.

    Returns:
        Directory path string for `/LIBPATH:...`, or `None` if no `clang_rt.profile*.lib` is found.
    """
    clang_path = pathlib.Path(clang_bin)
    search_dirs: list[pathlib.Path] = []
    res_proc = subprocess.run(
        [clang_bin, "-print-resource-dir"],
        capture_output=True,
        text=True,
        check=False,
    )
    if res_proc.returncode == 0 and res_proc.stdout.strip():
        res_dir = pathlib.Path(res_proc.stdout.strip())
        search_dirs.extend(
            (
                res_dir / "lib" / "windows",
                res_dir / "lib" / "x86_64-pc-windows-msvc",
                res_dir / "lib" / "aarch64-pc-windows-msvc",
            )
        )
    llvm_root = clang_path.parent.parent
    extra_roots: list[pathlib.Path] = [llvm_root, llvm_root.parent]
    if env is not None:
        vc_dir = env.get("VCINSTALLDIR", "").strip()
        if vc_dir:
            vc_llvm = pathlib.Path(vc_dir) / "Tools" / "Llvm"
            extra_roots.extend((vc_llvm / "x64", vc_llvm / "ARM64"))
        vctools_dir = env.get("VCToolsInstallDir", "").strip()
        if vctools_dir:
            vct_lib = pathlib.Path(vctools_dir) / "lib"
            search_dirs.extend((vct_lib / "x64", vct_lib / "arm64"))
    for root in extra_roots:
        if root.is_dir():
            search_dirs.extend(sorted(root.glob("lib/clang/*/lib/windows"), reverse=True))
    for cand_dir in search_dirs:
        if cand_dir.is_dir() and any(cand_dir.glob("clang_rt.profile*.lib")):
            return str(cand_dir)
    return None


def verify_c_ffi_llvm_cov_harness(
    repo_root: pathlib.Path,
    env: dict[str, str],
    *,
    is_windows: bool = os.name == "nt",
) -> None:
    """Compiles and runs the C17 FFI `llvm-cov` harness verifying 100% of `libcob.h` and `sigterm_shim_core.c`.

    Args:
        repo_root: Repository root directory.
        env: Subprocess environment dictionary.
        is_windows: Whether Windows executable suffixes and compiler flags are active.

    Raises:
        CoblangToolError: If compilation, execution, profile merge, or 100% fn/line/branch verification fails.
    """
    harness_src = repo_root / "tests" / "c_ffi_coverage" / "src" / "c_ffi_coverage_harness.c"
    if not harness_src.is_file():
        raise CoblangToolError(
            CoblangToolErrorCode.POLICY_VIOLATION,
            "c_ffi_cov",
            f"missing C FFI coverage harness: {harness_src}",
        )

    clang_bin, profdata_bin, cov_bin = _resolve_clang_llvm_cov_tools(env, is_windows=is_windows)
    with tempfile.TemporaryDirectory(prefix="coblang_c_ffi_cov_") as tmp_str:
        tmp_dir = pathlib.Path(tmp_str)
        exe_path = tmp_dir / ("c_ffi_harness.exe" if is_windows else "c_ffi_harness")
        profraw_path = tmp_dir / "c_ffi_harness.profraw"
        profdata_path = tmp_dir / "c_ffi_harness.profdata"

        compile_cmd = [
            clang_bin,
            "-std=c17",
            "-Wall",
            "-Wextra",
            "-Wpedantic",
            "-Wconversion",
            "-Wstrict-prototypes",
            "-Werror",
            "-O0",
            "-fprofile-instr-generate",
            "-fcoverage-mapping",
            "-I",
            str(repo_root / "crates" / "coblang-rt-abi" / "include"),
            "-I",
            str(repo_root / "tools" / "scaffold-driver" / "src"),
            str(harness_src),
            "-o",
            str(exe_path),
        ]
        if is_windows:
            compile_cmd.insert(1, "-D_CRT_SECURE_NO_WARNINGS")
            prof_lib_dir = _discover_windows_clang_profile_lib_dir(clang_bin, env)
            if prof_lib_dir is not None:
                compile_cmd.extend(("-Xlinker", f"/LIBPATH:{prof_lib_dir}"))

        run_checked_step(compile_cmd, repo_root, env)
        run_env = {**env, "LLVM_PROFILE_FILE": str(profraw_path)}
        run_checked_step([str(exe_path)], repo_root, run_env)
        run_checked_step(
            [
                profdata_bin,
                "merge",
                "-sparse",
                str(profraw_path),
                "-o",
                str(profdata_path),
            ],
            repo_root,
            env,
        )
        cov_proc = subprocess.run(
            [
                cov_bin,
                "export",
                "--summary-only",
                str(exe_path),
                f"-instr-profile={profdata_path}",
            ],
            cwd=repo_root,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if cov_proc.returncode != 0:
            raise CoblangToolError(
                CoblangToolErrorCode.SUBPROCESS_FAILED,
                "c_ffi_cov",
                f"C FFI llvm-cov export failed: {cov_proc.stderr.strip()}",
            )
        payload = json.loads(cov_proc.stdout)

    files = payload["data"][0].get("files", [])
    required_suffixes = (
        "crates/coblang-rt-abi/include/libcob.h",
        "tools/scaffold-driver/src/sigterm_shim_core.c",
    )
    failures: list[str] = []
    for suffix in required_suffixes:
        matched = next(
            (entry for entry in files if str(entry.get("filename", "")).replace("\\", "/").endswith(suffix)),
            None,
        )
        if matched is None:
            failures.append(f"missing `{suffix}` in C FFI llvm-cov report")
            continue
        summary = matched["summary"]
        for metric in ("functions", "lines", "branches", "regions"):
            count = int(summary[metric]["count"])
            covered = int(summary[metric]["covered"])
            if count == 0 or covered != count:
                failures.append(f"{suffix} {metric} {covered}/{count}")
    if failures:
        raise CoblangToolError(
            CoblangToolErrorCode.COVERAGE_INCOMPLETE,
            "c_ffi_cov",
            f"C FFI coverage below 100%: {', '.join(failures)}",
        )
