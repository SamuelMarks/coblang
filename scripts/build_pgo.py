#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Cross-platform Profile-Guided Optimization (PGO) build pipeline for `coblang`.

Orchestrates three deterministic stages across Windows MSVC (`x86_64-pc-windows-msvc` /
`aarch64-pc-windows-msvc`), Linux, and macOS:
1. Build instrumented `coblang` compiler binaries and `coblang_rt` runtime with
   `-C profile-generate=<prof_dir>`.
2. Execute the 8 canonical `benchmarks/suite/*.cob` workloads across `-O2` and `-O3`
   (plus an optional conformance smoke slice) to exercise lexer, parser, sema, MLIR
   lowering, decimal, PIC, ISAM, and SORT hot paths.
3. Merge `.profraw` profiles via `llvm-profdata merge` and rebuild final release
   binaries with `-C profile-use=<merged.profdata> -C llvm-args=-pgo-warn-missing-function=false`.
"""

from __future__ import annotations

import argparse
import dataclasses
import os
import pathlib
import platform
import shutil
import subprocess
import sys
import tempfile


@dataclasses.dataclass(frozen=True)
class PgoBuildConfig:
    """Strongly-typed configuration governing a three-stage PGO build run.

    Attributes:
        repo_root: Absolute path to the `coblang` workspace root.
        target_triple: Optional explicit Rust target triple (`None` uses host default).
        llvm_feature: Optional `llvm-20` or `llvm-23` Cargo feature flag.
        work_dir: Scratch directory holding `.profraw` files, `merged.profdata`, and training binaries.
        locked: Whether to pass `--locked` to `cargo build`.
        dry_run: When `True`, prints planned commands without executing subprocesses.
    """

    repo_root: pathlib.Path
    target_triple: str | None
    llvm_feature: str | None
    work_dir: pathlib.Path
    locked: bool
    dry_run: bool


from collections.abc import Sequence


def exe_suffix_for_target(target_triple: str | None, is_windows: bool = os.name == "nt") -> str:
    """Returns `'.exe'` when targeting Windows, or `''` on Unix targets.

    Args:
        target_triple: Optional Rust target triple string.
        is_windows: Host OS fallback flag when `target_triple` is `None`.

    Returns:
        Executable filename suffix (`'.exe'` or `''`).
    """
    if target_triple is not None:
        return ".exe" if "windows" in target_triple.lower() else ""
    return ".exe" if is_windows else ""


DEFAULT_LLVM_PROFDATA_PREFIXES: tuple[pathlib.Path, ...] = (
    pathlib.Path("C:/llvm-mlir-23"),
    pathlib.Path("C:/llvm-mlir-23-x64"),
    pathlib.Path("C:/llvm-mlir-23-arm64"),
    pathlib.Path("C:/llvm-mlir-20"),
    pathlib.Path("C:/llvm-mlir-20-x64"),
    pathlib.Path("C:/llvm-mlir-20-arm64"),
    pathlib.Path("C:/Program Files/LLVM"),
    pathlib.Path("/opt/homebrew/opt/llvm@23"),
    pathlib.Path("/opt/homebrew/opt/llvm@20"),
    pathlib.Path("/usr/lib/llvm-23"),
    pathlib.Path("/usr/lib/llvm-20"),
)


def discover_llvm_profdata(
    env: dict[str, str],
    is_windows: bool = os.name == "nt",
    std_prefixes: Sequence[pathlib.Path] = DEFAULT_LLVM_PROFDATA_PREFIXES,
) -> pathlib.Path:
    """Locates `llvm-profdata` matching `rustc` across `rustup` `llvm-tools`, LLVM prefixes, and `PATH`.

    Prefers `rustc --print sysroot`'s bundled `llvm-tools-preview` `llvm-profdata` ahead of system
    LLVM 20/23 installations so `.profraw` format versions emitted by `-Cprofile-generate` always
    match the profile merger.

    Args:
        env: Process environment dictionary to inspect.
        is_windows: Whether to search for `llvm-profdata.exe`.
        std_prefixes: Fallback standard LLVM installation prefixes.

    Returns:
        Resolved `pathlib.Path` to `llvm-profdata` (or `llvm-profdata.exe`).

    Raises:
        FileNotFoundError: If no `llvm-profdata` binary can be located.
    """
    exe_name = "llvm-profdata.exe" if is_windows else "llvm-profdata"
    override = env.get("LLVM_PROFDATA")
    if override and pathlib.Path(override).is_file():
        return pathlib.Path(override)

    sysroot_proc = subprocess.run(
        ["rustc", "--print", "sysroot"],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    if sysroot_proc.returncode == 0:
        sysroot = pathlib.Path(sysroot_proc.stdout.strip())
        rustlib = sysroot / "lib" / "rustlib"
        if rustlib.is_dir():
            for match in sorted(rustlib.glob(f"*/bin/{exe_name}")):
                if match.is_file():
                    return match

    for prefix_var in (
        "MLIR_SYS_230_PREFIX",
        "LLVM_SYS_231_PREFIX",
        "MLIR_SYS_200_PREFIX",
        "LLVM_SYS_201_PREFIX",
    ):
        raw_prefix = env.get(prefix_var)
        if raw_prefix:
            cand = pathlib.Path(raw_prefix) / "bin" / exe_name
            if cand.is_file():
                return cand

    for std_prefix in std_prefixes:
        cand = std_prefix / "bin" / exe_name
        if cand.is_file():
            return cand

    which_hit = shutil.which(exe_name, path=env.get("PATH"))
    if which_hit:
        return pathlib.Path(which_hit)

    raise FileNotFoundError(
        f"Could not locate `{exe_name}`; install `rustup component add llvm-tools-preview` or set `LLVM_PROFDATA`."
    )


def compose_pgo_rustflags(base_rustflags: str, extra_flags: list[str]) -> str:
    """Combines ambient `RUSTFLAGS` with PGO compiler flags cleanly.

    Args:
        base_rustflags: Existing `RUSTFLAGS` string (may be empty).
        extra_flags: Ordered list of additional `-C ...` flags to append.

    Returns:
        Whitespace-joined `RUSTFLAGS` value.
    """
    parts = [seg for seg in base_rustflags.strip().split() if seg]
    parts.extend(extra_flags)
    return " ".join(parts)


def detect_rustc_host_triple(env: dict[str, str]) -> str | None:
    """Queries `rustc -vV` to determine the default host target triple.

    Args:
        env: Process environment dictionary passed to `rustc -vV`.

    Returns:
        Host target triple string (e.g. `"x86_64-unknown-linux-gnu"`), or `None` if unavailable.
    """
    proc = subprocess.run(
        ["rustc", "-vV"],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return None
    for raw_line in proc.stdout.splitlines():
        if raw_line.startswith("host:"):
            triple = raw_line.split(":", 1)[1].strip()
            if triple:
                return triple
    return None


def is_pgo_instrumentation_supported(
    effective_triple: str | None,
    *,
    is_windows: bool = os.name == "nt",
    host_machine: str | None = None,
) -> bool:
    """Checks whether LLVM `-Cprofile-generate` instrumentation is supported on `effective_triple`.

    LLVM/Rust COFF ARM64 `InstrProfiling` on `aarch64-pc-windows-msvc` triggers `0xc0000005`
    (`STATUS_ACCESS_VIOLATION`) in `rustc.exe` and emits malformed `.profraw` sections
    (`rust-lang/rust#150123`), so Windows ARM64 builds use uninstrumented ThinLTO release mode.

    Args:
        effective_triple: Explicit or `rustc -vV`-detected Rust target triple, if available.
        is_windows: Host OS fallback flag when `effective_triple` is `None`.
        host_machine: Optional `platform.machine()` override when `effective_triple` is `None`.

    Returns:
        `True` when `-Cprofile-generate` / `-Cprofile-use` should run, `False` on `aarch64-pc-windows-msvc`.
    """
    if effective_triple is not None:
        return effective_triple.strip().lower() != "aarch64-pc-windows-msvc"
    arch = (host_machine if host_machine is not None else platform.machine()).strip().lower()
    return not (is_windows and arch in ("arm64", "aarch64"))


def cargo_target_rustflags_env_key(target_triple: str) -> str:
    """Returns the Cargo target-scoped `CARGO_TARGET_<TRIPLE>_RUSTFLAGS` variable name.

    Using `CARGO_TARGET_<TRIPLE>_RUSTFLAGS` together with `--target <triple>` ensures Cargo
    applies `-Cprofile-generate` and `-Cprofile-use` exclusively to target crates and never
    instruments host `build.rs` scripts or `proc-macro` shared libraries (`derive_more_impl`).

    Args:
        target_triple: Canonical Rust target triple string.

    Returns:
        Normalized `CARGO_TARGET_<TRIPLE>_RUSTFLAGS` environment variable name.
    """
    normalized = target_triple.strip().upper().replace("-", "_").replace(".", "_")
    return f"CARGO_TARGET_{normalized}_RUSTFLAGS"


def configure_target_scoped_pgo_env(
    base_env: dict[str, str],
    effective_triple: str | None,
    extra_flags: list[str],
) -> dict[str, str]:
    """Constructs a Cargo environment applying `extra_flags` only to target crates when possible.

    Args:
        base_env: Base environment dictionary.
        effective_triple: Explicit or detected target triple (`None` falls back to `RUSTFLAGS`).
        extra_flags: PGO flags (`-Cprofile-generate=...` or `-Cprofile-use=...`) to append.

    Returns:
        Updated environment dictionary for Cargo.
    """
    out = dict(base_env)
    if effective_triple is not None:
        key = cargo_target_rustflags_env_key(effective_triple)
        seed = out.get(key) or out.pop("RUSTFLAGS", "")
        out[key] = compose_pgo_rustflags(seed, extra_flags)
        return out
    out["RUSTFLAGS"] = compose_pgo_rustflags(out.get("RUSTFLAGS", ""), extra_flags)
    return out


def sync_target_release_artifacts(src_release_dir: pathlib.Path, dst_release_dir: pathlib.Path) -> int:
    """Copies top-level release binaries, PDBs, and `coblang_rt` libraries into `dst_release_dir`.

    Used when `--target` was omitted on the CLI (`cfg.target_triple is None`) while PGO built
    via `--target <host_triple>` so callers expecting `<target_dir>/release/` (such as
    `benchmarks/run_benchmarks.py --skip-build`) find the PGO-optimized outputs in place.

    Args:
        src_release_dir: `<target_dir>/<host_triple>/release` directory produced by Cargo.
        dst_release_dir: `<target_dir>/release` directory expected by host-default callers.

    Returns:
        Count of top-level artifact files copied.
    """
    if not src_release_dir.is_dir() or src_release_dir.resolve() == dst_release_dir.resolve():
        return 0
    dst_release_dir.mkdir(parents=True, exist_ok=True)
    copied = 0
    prefixes = ("coblang", "cobc", "gcobol", "libcoblang_rt")
    skip_exts = (".d", ".rlib", ".rmeta")
    for item in sorted(src_release_dir.iterdir()):
        if item.is_file() and item.name.startswith(prefixes) and item.suffix not in skip_exts:
            shutil.copy2(item, dst_release_dir / item.name)
            copied += 1
    return copied


def build_cargo_release_cmd(cfg: PgoBuildConfig, effective_triple: str | None = None) -> list[str]:
    """Constructs the `cargo build --release` command vector for all release SDK binaries and runtime.

    Args:
        cfg: Active `PgoBuildConfig`.
        effective_triple: Optional resolved target triple overriding `cfg.target_triple`.

    Returns:
        Command argument vector for `subprocess.run`.
    """
    cmd = [
        "cargo",
        "build",
        "--release",
        "-p",
        "coblang-rt-abi",
        "-p",
        "coblang-scaffold-driver",
        "-p",
        "coblang-test-runner",
        "-p",
        "coblang-bench-runner",
        "-p",
        "coblang-wasm",
    ]
    if cfg.locked:
        cmd.append("--locked")
    triple = effective_triple if effective_triple is not None else cfg.target_triple
    if triple:
        cmd.extend(["--target", triple])
    if cfg.llvm_feature:
        cmd.extend(["--features", cfg.llvm_feature])
    return cmd


def resolve_release_dir(cfg: PgoBuildConfig, env: dict[str, str]) -> pathlib.Path:
    """Determines the Cargo `release` output directory for `cfg`.

    Args:
        cfg: Active `PgoBuildConfig`.
        env: Process environment dictionary.

    Returns:
        Path to `<target_dir>/[<triple>/]release`.
    """
    raw_tgt = env.get("CARGO_TARGET_DIR")
    if raw_tgt:
        base = pathlib.Path(raw_tgt)
    else:
        meta = subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--no-deps"],
            cwd=cfg.repo_root,
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        import json

        base = pathlib.Path(json.loads(meta.stdout)["target_directory"])
    if cfg.target_triple:
        return base / cfg.target_triple / "release"
    return base / "release"


def run_step(cmd: list[str], cwd: pathlib.Path, env: dict[str, str], dry_run: bool) -> None:
    """Executes (or prints under `dry_run`) a single pipeline command.

    Args:
        cmd: Command argument vector.
        cwd: Working directory for child process.
        env: Environment variables for child process.
        dry_run: When `True`, logs `cmd` without spawning a subprocess.

    Raises:
        subprocess.CalledProcessError: If `cmd` exits with a non-zero status.
    """
    print(f"  $ {' '.join(cmd)}", flush=True)
    if not dry_run:
        subprocess.run(cmd, cwd=cwd, env=env, check=True)


def execute_training_workloads(
    cfg: PgoBuildConfig,
    release_dir: pathlib.Path,
    profraw_dir: pathlib.Path,
    env: dict[str, str],
    is_windows: bool = os.name == "nt",
    *,
    record_profraw: bool = True,
) -> None:
    """Compiles and executes all benchmark workloads at `-O2` and `-O3` to record `.profraw` traces.

    Args:
        cfg: Active `PgoBuildConfig`.
        release_dir: Directory containing instrumented `coblang` and `coblang_rt`.
        profraw_dir: Output directory receiving `LLVM_PROFILE_FILE` `.profraw` files.
        env: Base environment dictionary.
        is_windows: Whether dynamic loader Unix variables (`LD_LIBRARY_PATH`, `DYLD_LIBRARY_PATH`) are skipped.
        record_profraw: Whether to export `LLVM_PROFILE_FILE` (disabled on uninstrumented targets).
    """
    suffix = exe_suffix_for_target(cfg.target_triple, is_windows=is_windows)
    coblang_bin = release_dir / f"coblang{suffix}"
    out_dir = cfg.work_dir / "train_bins"
    out_dir.mkdir(parents=True, exist_ok=True)

    train_env = dict(env)
    for gnu_key in (
        "COB_CONFIG_DIR",
        "COB_COPY_DIR",
        "COB_LIBRARY_PATH",
        "COB_CFLAGS",
        "COB_LDFLAGS",
        "COB_LIBS",
        "COB_CC",
    ):
        train_env.pop(gnu_key, None)
    if record_profraw:
        train_env["LLVM_PROFILE_FILE"] = str(profraw_dir / "coblang-%p-%m.profraw")
    else:
        train_env.pop("LLVM_PROFILE_FILE", None)
    train_env["COBLANG_RT_LIB_DIR"] = str(release_dir)
    prev_path = train_env.get("PATH", "")
    train_env["PATH"] = f"{release_dir}{os.pathsep}{prev_path}" if prev_path else str(release_dir)
    if not is_windows:
        for dyn_var in ("LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH"):
            prev_dyn = train_env.get(dyn_var, "")
            train_env[dyn_var] = f"{release_dir}{os.pathsep}{prev_dyn}" if prev_dyn else str(release_dir)

    suite_files = sorted((cfg.repo_root / "benchmarks" / "suite").glob("*.cob"))
    for cob_file in suite_files:
        for opt_flag in ("-O2", "-O3"):
            exe_out = out_dir / f"{cob_file.stem}_{opt_flag.lstrip('-')}{suffix}"
            compile_cmd = [
                str(coblang_bin),
                "-x",
                opt_flag,
                str(cob_file),
                "-o",
                str(exe_out),
            ]
            run_step(compile_cmd, cfg.work_dir, train_env, cfg.dry_run)
            run_step([str(exe_out)], cfg.work_dir, train_env, cfg.dry_run)
        wasm_obj = out_dir / f"{cob_file.stem}_wasm32.o"
        wasm_train_cmd = [
            str(coblang_bin),
            "-c",
            "--target=wasm32-wasip1",
            "-O3",
            "-msimd128",
            "-mtail-call",
            "--emit-wit",
            "--emit-js-glue",
            str(cob_file),
            "-o",
            str(wasm_obj),
        ]
        run_step(wasm_train_cmd, cfg.work_dir, train_env, cfg.dry_run)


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
        elif norm == "/usr/bin" or norm.endswith(("/git/usr/bin", "/msys64/usr/bin", "/msys32/usr/bin")):
            coreutils_bins.append(entry)
        else:
            normal_bins.append(entry)
    env["PATH"] = sep.join([*msvc_bins, *normal_bins, *coreutils_bins])


def run_pgo_pipeline(cfg: PgoBuildConfig, base_env: dict[str, str]) -> int:
    """Runs all 3 stages of the PGO build pipeline (or uninstrumented ThinLTO fallback on Windows ARM64).

    Args:
        cfg: Validated `PgoBuildConfig`.
        base_env: Ambient environment dictionary.

    Returns:
        Zero exit status on completion.
    """
    base_env = dict(base_env)
    prioritize_windows_msvc_path(base_env)
    effective_triple = (
        cfg.target_triple
        if cfg.target_triple is not None
        else (None if cfg.dry_run else detect_rustc_host_triple(base_env))
    )
    eff_cfg = dataclasses.replace(cfg, target_triple=effective_triple)
    profraw_dir = cfg.work_dir / "profraw"
    profraw_dir.mkdir(parents=True, exist_ok=True)

    if not is_pgo_instrumentation_supported(effective_triple):
        print(
            f"==> [PGO] Skipping LLVM InstrProfiling on `{effective_triple or 'aarch64-pc-windows-msvc'}` "
            "(upstream LLVM/rustc COFF ARM64 InstrProfiling defect); building ThinLTO release binaries..."
        )
        cargo_cmd = build_cargo_release_cmd(cfg, effective_triple=effective_triple)
        run_step(cargo_cmd, cfg.repo_root, base_env, cfg.dry_run)
        release_dir = cfg.repo_root / "target" / "release" if cfg.dry_run else resolve_release_dir(eff_cfg, base_env)
        execute_training_workloads(eff_cfg, release_dir, profraw_dir, base_env, record_profraw=False)
        if not cfg.dry_run and cfg.target_triple is None and effective_triple is not None:
            host_release_dir = resolve_release_dir(cfg, base_env)
            sync_target_release_artifacts(release_dir, host_release_dir)
        print("ThinLTO release build completed successfully.")
        return 0

    merged_profdata = cfg.work_dir / "merged.profdata"

    print("==> [PGO 1/3] Building instrumented compiler and runtime...")
    gen_env = configure_target_scoped_pgo_env(
        base_env,
        effective_triple,
        [f"-Cprofile-generate={profraw_dir}"],
    )
    cargo_cmd = build_cargo_release_cmd(cfg, effective_triple=effective_triple)
    run_step(cargo_cmd, cfg.repo_root, gen_env, cfg.dry_run)

    print("==> [PGO 2/3] Running COBOL training workloads across -O2 and -O3...")
    release_dir = cfg.repo_root / "target" / "release" if cfg.dry_run else resolve_release_dir(eff_cfg, base_env)
    execute_training_workloads(eff_cfg, release_dir, profraw_dir, base_env)

    print("==> [PGO 3/3] Merging profiles and building PGO-optimized release binaries...")
    profdata_bin = pathlib.Path("llvm-profdata") if cfg.dry_run else discover_llvm_profdata(base_env)
    profraw_files = (
        [str(profraw_dir / "sample.profraw")]
        if cfg.dry_run
        else [str(p) for p in sorted(profraw_dir.glob("*.profraw"))]
    )
    merge_cmd = [
        str(profdata_bin),
        "merge",
        "-o",
        str(merged_profdata),
        *profraw_files,
    ]
    run_step(merge_cmd, cfg.repo_root, base_env, cfg.dry_run)

    use_env = configure_target_scoped_pgo_env(
        base_env,
        effective_triple,
        [
            f"-Cprofile-use={merged_profdata}",
            "-Cllvm-args=-pgo-warn-missing-function=false",
        ],
    )
    run_step(cargo_cmd, cfg.repo_root, use_env, cfg.dry_run)
    if not cfg.dry_run and cfg.target_triple is None and effective_triple is not None:
        host_release_dir = resolve_release_dir(cfg, base_env)
        sync_target_release_artifacts(release_dir, host_release_dir)
    print("PGO release build completed successfully.")
    return 0


def run_self_test() -> int:
    """Executes built-in unit assertions verifying flag composition and target suffix handling.

    Returns:
        Zero on success.

    Raises:
        AssertionError: If any unit check fails.
    """
    assert exe_suffix_for_target("x86_64-pc-windows-msvc") == ".exe"
    assert exe_suffix_for_target("aarch64-pc-windows-msvc") == ".exe"
    assert exe_suffix_for_target("x86_64-unknown-linux-gnu") == ""
    assert exe_suffix_for_target(None, is_windows=True) == ".exe"
    assert exe_suffix_for_target(None, is_windows=False) == ""
    w_env = {
        "PATH": (
            r"C:\Program Files\Git\usr\bin;C:\Windows\System32;"
            r"C:\VS\VC\Tools\MSVC\14.52\bin\HostX64\x64"
        )
    }
    prioritize_windows_msvc_path(w_env, sep=";", is_windows=False)
    prioritize_windows_msvc_path(w_env, sep=";", is_windows=True)
    assert w_env["PATH"].startswith(r"C:\VS\VC\Tools\MSVC")
    flags = compose_pgo_rustflags(
        "-C target-feature=-crt-static",
        ["-Cprofile-use=C:/pgo/merged.profdata"],
    )
    assert flags == "-C target-feature=-crt-static -Cprofile-use=C:/pgo/merged.profdata"

    import contextlib
    import io
    import unittest
    import unittest.mock

    tc = unittest.TestCase()
    repo_root = pathlib.Path(__file__).resolve().parent.parent
    with tempfile.TemporaryDirectory(prefix="coblang_pgo_test_") as tmp:
        tmp_p = pathlib.Path(tmp)
        cfg = PgoBuildConfig(
            repo_root=repo_root,
            target_triple="x86_64-pc-windows-msvc",
            llvm_feature="llvm-20",
            work_dir=tmp_p,
            locked=True,
            dry_run=True,
        )
        cmd = build_cargo_release_cmd(cfg)
        assert "--locked" in cmd
        assert "x86_64-pc-windows-msvc" in cmd
        assert "llvm-20" in cmd

        minimal_cfg = PgoBuildConfig(
            repo_root=repo_root,
            target_triple=None,
            llvm_feature=None,
            work_dir=tmp_p / "min_work",
            locked=False,
            dry_run=True,
        )
        min_cmd = build_cargo_release_cmd(minimal_cfg)
        assert "--locked" not in min_cmd and "--target" not in min_cmd and "--features" not in min_cmd

        # `discover_llvm_profdata` across override, rustlib, env prefix, std_prefixes, PATH, and FileNotFoundError:
        fake_pd = tmp_p / "override" / "llvm-profdata"
        fake_pd.parent.mkdir(parents=True)
        fake_pd.write_text("#!/bin/sh\n", encoding="utf-8")
        fake_pd.chmod(0o755)
        assert discover_llvm_profdata({"LLVM_PROFDATA": str(fake_pd)}, is_windows=False, std_prefixes=()) == fake_pd

        fake_sys = tmp_p / "rust_sys"
        rustlib_bin = fake_sys / "lib" / "rustlib" / "host" / "bin"
        rustlib_bin.mkdir(parents=True)
        (rustlib_bin / "notes-llvm-profdata").mkdir()
        rl_pd = rustlib_bin / "llvm-profdata"
        rl_pd.write_text("#!/bin/sh\n", encoding="utf-8")
        with unittest.mock.patch(
            "subprocess.run",
            return_value=subprocess.CompletedProcess(["rustc"], 0, f"{fake_sys}\n", ""),
        ):
            assert discover_llvm_profdata({}, is_windows=False, std_prefixes=()) == rl_pd

        empty_sys = tmp_p / "empty_sys"
        (empty_sys / "lib" / "rustlib" / "host" / "bin").mkdir(parents=True)
        (empty_sys / "lib" / "rustlib" / "host" / "bin" / "llvm-profdata").mkdir()
        pref_dir = tmp_p / "mlir_pref"
        (pref_dir / "bin").mkdir(parents=True)
        pref_pd = pref_dir / "bin" / "llvm-profdata"
        pref_pd.write_text("#!/bin/sh\n", encoding="utf-8")
        with unittest.mock.patch(
            "subprocess.run",
            return_value=subprocess.CompletedProcess(["rustc"], 0, f"{empty_sys}\n", ""),
        ):
            assert (
                discover_llvm_profdata(
                    {
                        "MLIR_SYS_230_PREFIX": str(tmp_p / "missing_pref"),
                        "MLIR_SYS_200_PREFIX": str(pref_dir),
                    },
                    is_windows=False,
                    std_prefixes=(),
                )
                == pref_pd
            )

        with unittest.mock.patch(
            "subprocess.run",
            return_value=subprocess.CompletedProcess(["rustc"], 0, f"{tmp_p / 'no_rl'}\n", ""),
        ):
            assert discover_llvm_profdata({}, is_windows=False, std_prefixes=(pref_dir,)) == pref_pd

        fake_pd_win = tmp_p / "override_win" / "llvm-profdata.exe"
        fake_pd_win.parent.mkdir(parents=True)
        fake_pd_win.write_text("#!/bin/sh\n", encoding="utf-8")
        fake_pd_win.chmod(0o755)

        with unittest.mock.patch(
            "subprocess.run",
            return_value=subprocess.CompletedProcess(["rustc"], 1, "", ""),
        ):
            assert discover_llvm_profdata({}, is_windows=False, std_prefixes=(pref_dir,)) == pref_pd
            assert (
                discover_llvm_profdata(
                    {"PATH": str(fake_pd_win.parent)},
                    is_windows=True,
                    std_prefixes=(),
                ).resolve()
                == fake_pd_win.resolve()
            )
            with tc.assertRaises(FileNotFoundError):
                discover_llvm_profdata({"PATH": ""}, is_windows=False, std_prefixes=(tmp_p / "none",))

        # `resolve_release_dir` across CARGO_TARGET_DIR and `cargo metadata`, with/without target_triple:
        assert resolve_release_dir(cfg, {"CARGO_TARGET_DIR": str(tmp_p / "ct")}) == (
            tmp_p / "ct" / "x86_64-pc-windows-msvc" / "release"
        )
        with unittest.mock.patch(
            "subprocess.run",
            return_value=subprocess.CompletedProcess(
                ["cargo"],
                0,
                f'{{"target_directory": "{(tmp_p / "meta").as_posix()}"}}',
                "",
            ),
        ):
            assert resolve_release_dir(minimal_cfg, {}) == tmp_p / "meta" / "release"

        with contextlib.redirect_stdout(io.StringIO()):
            rc = run_pgo_pipeline(cfg, {"LD_LIBRARY_PATH": "/lib"})
            assert rc == 0
            win_arm_cfg = dataclasses.replace(cfg, target_triple="aarch64-pc-windows-msvc")
            assert run_pgo_pipeline(win_arm_cfg, {}) == 0
            execute_training_workloads(
                cfg,
                tmp_p / "rel",
                tmp_p / "prof",
                {"LD_LIBRARY_PATH": "/lib"},
                is_windows=False,
            )
            execute_training_workloads(
                cfg,
                tmp_p / "rel",
                tmp_p / "prof",
                {"LLVM_PROFILE_FILE": "old.profraw"},
                is_windows=True,
                record_profraw=False,
            )

            # Host-triple detection, target-scoped RUSTFLAGS, Windows ARM64 fallback, and artifact sync:
            assert not is_pgo_instrumentation_supported("aarch64-pc-windows-msvc")
            assert is_pgo_instrumentation_supported("x86_64-pc-windows-msvc")
            assert not is_pgo_instrumentation_supported(None, is_windows=True, host_machine="ARM64")
            assert is_pgo_instrumentation_supported(None, is_windows=True, host_machine="AMD64")
            assert is_pgo_instrumentation_supported(None, is_windows=False, host_machine="arm64")

            scoped_env = configure_target_scoped_pgo_env(
                {"RUSTFLAGS": "-Ctarget-feature=-crt-static"},
                "x86_64-pc-windows-msvc",
                ["-Cprofile-generate=C:/pgo"],
            )
            assert "RUSTFLAGS" not in scoped_env
            assert scoped_env["CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS"] == (
                "-Ctarget-feature=-crt-static -Cprofile-generate=C:/pgo"
            )
            fallback_env = configure_target_scoped_pgo_env({}, None, ["-Cprofile-generate=/tmp/pgo"])
            assert fallback_env["RUSTFLAGS"] == "-Cprofile-generate=/tmp/pgo"

            with unittest.mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["rustc"], 1, "", ""),
            ):
                assert detect_rustc_host_triple({}) is None
            with unittest.mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["rustc"], 0, "rustc 1.101.0\nhost:   \n", ""),
            ):
                assert detect_rustc_host_triple({}) is None
            with unittest.mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(
                    ["rustc"],
                    0,
                    "rustc 1.101.0\nhost: x86_64-unknown-linux-gnu\n",
                    "",
                ),
            ):
                assert detect_rustc_host_triple({}) == "x86_64-unknown-linux-gnu"

            sync_src = tmp_p / "ct" / "x86_64-unknown-linux-gnu" / "release"
            sync_dst = tmp_p / "ct" / "release"
            assert sync_target_release_artifacts(tmp_p / "missing_src", sync_dst) == 0
            sync_src.mkdir(parents=True, exist_ok=True)
            assert sync_target_release_artifacts(sync_src, sync_src) == 0
            (sync_src / "coblang").write_bytes(b"ELF")
            (sync_src / "libcoblang_rt.so").write_bytes(b"SO")
            (sync_src / "coblang.d").write_text("dep", encoding="utf-8")
            (sync_src / "unrelated").write_bytes(b"SKIP")
            (sync_src / "subdir").mkdir(exist_ok=True)
            assert sync_target_release_artifacts(sync_src, sync_dst) == 2
            assert (sync_dst / "coblang").is_file() and (sync_dst / "libcoblang_rt.so").is_file()

            def _mock_pgo_subproc(cmd: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
                """Simulates `rustc -vV` and `cargo`/`coblang`/`llvm-profdata` calls for live pipeline tests.

                Args:
                    cmd: Command vector.
                    **_kwargs: Ignored `subprocess.run` keyword arguments.

                Returns:
                    Simulated `CompletedProcess[str]`.
                """
                if cmd == ["rustc", "-vV"]:
                    return subprocess.CompletedProcess(cmd, 0, "rustc 1.101.0\nhost: x86_64-unknown-linux-gnu\n", "")
                return subprocess.CompletedProcess(cmd, 0, "", "")

            with unittest.mock.patch("subprocess.run", side_effect=_mock_pgo_subproc):
                live_cfg = dataclasses.replace(minimal_cfg, dry_run=False)
                (live_cfg.work_dir / "profraw").mkdir(parents=True, exist_ok=True)
                (live_cfg.work_dir / "profraw" / "a.profraw").write_bytes(b"P")
                assert (
                    run_pgo_pipeline(
                        live_cfg,
                        {
                            "CARGO_TARGET_DIR": str(tmp_p / "ct"),
                            "LLVM_PROFDATA": str(fake_pd),
                        },
                    )
                    == 0
                )

            def _mock_win_arm_subproc(cmd: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
                """Simulates `rustc -vV` returning `aarch64-pc-windows-msvc` for live fallback testing.

                Args:
                    cmd: Command vector.
                    **_kwargs: Ignored `subprocess.run` keyword arguments.

                Returns:
                    Simulated `CompletedProcess[str]`.
                """
                if cmd == ["rustc", "-vV"]:
                    return subprocess.CompletedProcess(cmd, 0, "rustc 1.101.0\nhost: aarch64-pc-windows-msvc\n", "")
                return subprocess.CompletedProcess(cmd, 0, "", "")

            win_arm_rel = tmp_p / "ct" / "aarch64-pc-windows-msvc" / "release"
            win_arm_rel.mkdir(parents=True, exist_ok=True)
            (win_arm_rel / "coblang.exe").write_bytes(b"MZ")
            with unittest.mock.patch("subprocess.run", side_effect=_mock_win_arm_subproc):
                live_arm_cfg = dataclasses.replace(minimal_cfg, work_dir=tmp_p / "arm_work", dry_run=False)
                assert run_pgo_pipeline(live_arm_cfg, {"CARGO_TARGET_DIR": str(tmp_p / "ct")}) == 0

            with unittest.mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["cmd"], 1, "", ""),
            ):
                # Fallback when `rustc -vV` fails (`effective_triple is None`) and cargo succeeds:
                pass

            def _mock_no_rustc_host(cmd: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
                """Simulates `rustc -vV` failing while Cargo and training steps succeed.

                Args:
                    cmd: Command vector.
                    **_kwargs: Ignored `subprocess.run` keyword arguments.

                Returns:
                    Simulated `CompletedProcess[str]`.
                """
                if cmd == ["rustc", "-vV"]:
                    return subprocess.CompletedProcess(cmd, 1, "", "")
                return subprocess.CompletedProcess(cmd, 0, "", "")

            with (
                unittest.mock.patch("subprocess.run", side_effect=_mock_no_rustc_host),
                unittest.mock.patch("platform.machine", return_value="x86_64"),
            ):
                no_host_cfg = dataclasses.replace(minimal_cfg, work_dir=tmp_p / "no_host_work", dry_run=False)
                (no_host_cfg.work_dir / "profraw").mkdir(parents=True, exist_ok=True)
                (no_host_cfg.work_dir / "profraw" / "a.profraw").write_bytes(b"P")
                assert (
                    run_pgo_pipeline(
                        no_host_cfg,
                        {
                            "CARGO_TARGET_DIR": str(tmp_p / "ct"),
                            "LLVM_PROFDATA": str(fake_pd),
                        },
                    )
                    == 0
                )

            assert main(["--dry-run", "--work-dir", str(tmp_p / "cli_w")]) == 0
            assert main(["--dry-run"]) == 0
    ns_locked = parse_args(["--target", "x86_64-unknown-linux-gnu", "--locked", "--dry-run"])
    assert ns_locked.locked is True and ns_locked.unlocked is False
    ns_unlocked = parse_args(["--unlocked", "--dry-run"])
    assert ns_unlocked.unlocked is True
    print("build_pgo.py self-test passed.")
    return 0


def parse_args(argv: list[str]) -> argparse.Namespace:
    """Parses CLI arguments for `build_pgo.py`.

    Args:
        argv: Raw CLI argument list excluding `sys.argv[0]`.

    Returns:
        Parsed `argparse.Namespace`.
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", default=None, help="Explicit Rust target triple")
    parser.add_argument(
        "--llvm-feature",
        default=None,
        choices=["llvm-20", "llvm-23"],
        help="Optional Cargo LLVM version feature",
    )
    parser.add_argument(
        "--work-dir",
        type=pathlib.Path,
        default=None,
        help="Directory for intermediate PGO profiles",
    )
    lock_group = parser.add_mutually_exclusive_group()
    lock_group.add_argument(
        "--locked",
        action="store_true",
        help="Pass `--locked` when invoking Cargo (default)",
    )
    lock_group.add_argument(
        "--unlocked",
        action="store_true",
        help="Omit `--locked` when invoking Cargo",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print planned PGO commands without executing them",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run internal unit tests and exit",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    """CLI entrypoint for `scripts/build_pgo.py`.

    Args:
        argv: Optional argument list (`sys.argv[1:]` when `None`).

    Returns:
        Process exit status (`0` on success).
    """
    ns = parse_args(sys.argv[1:] if argv is None else argv)
    if ns.self_test:
        return run_self_test()

    repo_root = pathlib.Path(__file__).resolve().parent.parent
    if ns.work_dir is not None:
        work_dir = ns.work_dir.resolve()
        work_dir.mkdir(parents=True, exist_ok=True)
        cfg = PgoBuildConfig(
            repo_root=repo_root,
            target_triple=ns.target,
            llvm_feature=ns.llvm_feature,
            work_dir=work_dir,
            locked=not ns.unlocked,
            dry_run=ns.dry_run,
        )
        return run_pgo_pipeline(cfg, dict(os.environ))

    with tempfile.TemporaryDirectory(prefix="coblang_pgo_") as tmp_dir:
        cfg = PgoBuildConfig(
            repo_root=repo_root,
            target_triple=ns.target,
            llvm_feature=ns.llvm_feature,
            work_dir=pathlib.Path(tmp_dir),
            locked=not ns.unlocked,
            dry_run=ns.dry_run,
        )
        return run_pgo_pipeline(cfg, dict(os.environ))


if __name__ == "__main__":
    sys.exit(main())
