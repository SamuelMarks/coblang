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


def exe_suffix_for_target(
    target_triple: str | None, is_windows: bool = os.name == "nt"
) -> str:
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


def build_cargo_release_cmd(cfg: PgoBuildConfig) -> list[str]:
    """Constructs the `cargo build --release` command vector for all release SDK binaries and runtime.

    Args:
        cfg: Active `PgoBuildConfig`.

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
    if cfg.target_triple:
        cmd.extend(["--target", cfg.target_triple])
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


def run_step(
    cmd: list[str], cwd: pathlib.Path, env: dict[str, str], dry_run: bool
) -> None:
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
) -> None:
    """Compiles and executes all 8 benchmark workloads at `-O2` and `-O3` to record `.profraw` traces.

    Args:
        cfg: Active `PgoBuildConfig`.
        release_dir: Directory containing instrumented `coblang` and `coblang_rt`.
        profraw_dir: Output directory receiving `LLVM_PROFILE_FILE` `.profraw` files.
        env: Base environment dictionary.
        is_windows: Whether dynamic loader Unix variables (`LD_LIBRARY_PATH`, `DYLD_LIBRARY_PATH`) are skipped.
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
    train_env["LLVM_PROFILE_FILE"] = str(profraw_dir / "coblang-%p-%m.profraw")
    train_env["COBLANG_RT_LIB_DIR"] = str(release_dir)
    prev_path = train_env.get("PATH", "")
    train_env["PATH"] = (
        f"{release_dir}{os.pathsep}{prev_path}" if prev_path else str(release_dir)
    )
    if not is_windows:
        for dyn_var in ("LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH"):
            prev_dyn = train_env.get(dyn_var, "")
            train_env[dyn_var] = (
                f"{release_dir}{os.pathsep}{prev_dyn}" if prev_dyn else str(release_dir)
            )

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
        elif norm == "/usr/bin" or norm.endswith(
            ("/git/usr/bin", "/msys64/usr/bin", "/msys32/usr/bin")
        ):
            coreutils_bins.append(entry)
        else:
            normal_bins.append(entry)
    env["PATH"] = sep.join([*msvc_bins, *normal_bins, *coreutils_bins])


def run_pgo_pipeline(cfg: PgoBuildConfig, base_env: dict[str, str]) -> int:
    """Runs all 3 stages of the PGO build pipeline.

    Args:
        cfg: Validated `PgoBuildConfig`.
        base_env: Ambient environment dictionary.

    Returns:
        Zero exit status on completion.
    """
    base_env = dict(base_env)
    prioritize_windows_msvc_path(base_env)
    profraw_dir = cfg.work_dir / "profraw"
    profraw_dir.mkdir(parents=True, exist_ok=True)
    merged_profdata = cfg.work_dir / "merged.profdata"

    print("==> [PGO 1/3] Building instrumented compiler and runtime...")
    gen_env = dict(base_env)
    gen_env["RUSTFLAGS"] = compose_pgo_rustflags(
        base_env.get("RUSTFLAGS", ""),
        [f"-Cprofile-generate={profraw_dir}"],
    )
    cargo_cmd = build_cargo_release_cmd(cfg)
    run_step(cargo_cmd, cfg.repo_root, gen_env, cfg.dry_run)

    print("==> [PGO 2/3] Running COBOL training workloads across -O2 and -O3...")
    release_dir = (
        cfg.repo_root / "target" / "release"
        if cfg.dry_run
        else resolve_release_dir(cfg, base_env)
    )
    execute_training_workloads(cfg, release_dir, profraw_dir, base_env)

    print(
        "==> [PGO 3/3] Merging profiles and building PGO-optimized release binaries..."
    )
    profdata_bin = (
        pathlib.Path("llvm-profdata")
        if cfg.dry_run
        else discover_llvm_profdata(base_env)
    )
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

    use_env = dict(base_env)
    use_env["RUSTFLAGS"] = compose_pgo_rustflags(
        base_env.get("RUSTFLAGS", ""),
        [
            f"-Cprofile-use={merged_profdata}",
            "-Cllvm-args=-pgo-warn-missing-function=false",
        ],
    )
    run_step(cargo_cmd, cfg.repo_root, use_env, cfg.dry_run)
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
        assert (
            "--locked" not in min_cmd
            and "--target" not in min_cmd
            and "--features" not in min_cmd
        )

        # `discover_llvm_profdata` across override, rustlib, env prefix, std_prefixes, PATH, and FileNotFoundError:
        fake_pd = tmp_p / "override" / "llvm-profdata"
        fake_pd.parent.mkdir(parents=True)
        fake_pd.write_text("#!/bin/sh\n", encoding="utf-8")
        fake_pd.chmod(0o755)
        assert (
            discover_llvm_profdata(
                {"LLVM_PROFDATA": str(fake_pd)}, is_windows=False, std_prefixes=()
            )
            == fake_pd
        )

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
            assert (
                discover_llvm_profdata({}, is_windows=False, std_prefixes=()) == rl_pd
            )

        empty_sys = tmp_p / "empty_sys"
        (empty_sys / "lib" / "rustlib" / "host" / "bin").mkdir(parents=True)
        (empty_sys / "lib" / "rustlib" / "host" / "bin" / "llvm-profdata").mkdir()
        pref_dir = tmp_p / "mlir_pref"
        (pref_dir / "bin").mkdir(parents=True)
        pref_pd = pref_dir / "bin" / "llvm-profdata"
        pref_pd.write_text("#!/bin/sh\n", encoding="utf-8")
        with unittest.mock.patch(
            "subprocess.run",
            return_value=subprocess.CompletedProcess(
                ["rustc"], 0, f"{empty_sys}\n", ""
            ),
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
            return_value=subprocess.CompletedProcess(
                ["rustc"], 0, f"{tmp_p / 'no_rl'}\n", ""
            ),
        ):
            assert (
                discover_llvm_profdata({}, is_windows=False, std_prefixes=(pref_dir,))
                == pref_pd
            )

        fake_pd_win = tmp_p / "override_win" / "llvm-profdata.exe"
        fake_pd_win.parent.mkdir(parents=True)
        fake_pd_win.write_text("#!/bin/sh\n", encoding="utf-8")
        fake_pd_win.chmod(0o755)

        with unittest.mock.patch(
            "subprocess.run",
            return_value=subprocess.CompletedProcess(["rustc"], 1, "", ""),
        ):
            assert (
                discover_llvm_profdata({}, is_windows=False, std_prefixes=(pref_dir,))
                == pref_pd
            )
            assert (
                discover_llvm_profdata(
                    {"PATH": str(fake_pd_win.parent)},
                    is_windows=True,
                    std_prefixes=(),
                ).resolve()
                == fake_pd_win.resolve()
            )
            with tc.assertRaises(FileNotFoundError):
                discover_llvm_profdata(
                    {"PATH": ""}, is_windows=False, std_prefixes=(tmp_p / "none",)
                )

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
            execute_training_workloads(
                cfg,
                tmp_p / "rel",
                tmp_p / "prof",
                {"LD_LIBRARY_PATH": "/lib"},
                is_windows=False,
            )
            execute_training_workloads(
                cfg, tmp_p / "rel", tmp_p / "prof", {}, is_windows=True
            )
            with unittest.mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["cmd"], 0, "", ""),
            ):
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
            assert main(["--dry-run", "--work-dir", str(tmp_p / "cli_w")]) == 0
            assert main(["--dry-run"]) == 0
    ns_locked = parse_args(
        ["--target", "x86_64-unknown-linux-gnu", "--locked", "--dry-run"]
    )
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
