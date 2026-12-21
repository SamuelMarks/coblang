#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Cross-compiled WebAssembly `libcoblang_rt` & `libcoblang_rt_lto.a` sysroot builder.

Builds `coblang-rt-abi` across all supported WebAssembly runtime targets
(`wasm32-wasip1`, `wasm32-wasip1-threads`, `wasm32-wasip2`, and `wasm32-unknown-unknown`)
in two complementary archive flavors:
1. Standard static archive `libcoblang_rt.a` (plus `coblang_rt.wasm` where supported)
   compiled with `-C opt-level=3` and WebAssembly `simd128` / `bulk-memory` / `tail-call`
   target features for instant non-LTO `-O0`/`-O2` links.
2. LLVM bitcode LTO archive `libcoblang_rt_lto.a` compiled with
   `-C linker-plugin-lto -C opt-level=3 -C codegen-units=1` so `coblang -x --target=wasm32-wasip1
   -O3 -flto=thin` and `-Oz -flto` perform whole-program cross-language ThinLTO / FatLTO across
   compiled COBOL LLVM IR and the pure-Rust runtime.

Stages a redistributable `wasm-sysroot/` directory tree (`lib/coblang/<wasm-triple>/...`)
ready for local cross-compilation and GitHub Release SDK bundling.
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
import unittest
from collections.abc import Callable, Sequence


def _ensure_scripts_dir_on_path(path_entries: list[str], scripts_dir: str) -> None:
    """Prepends `scripts_dir` to `path_entries` when not already present.

    Args:
        path_entries: Mutable `sys.path`-style directory list.
        scripts_dir: Directory containing `freestanding_c_sysroot.py`.
    """
    if scripts_dir not in path_entries:
        path_entries.insert(0, scripts_dir)


_SCRIPTS_DIR = str(pathlib.Path(__file__).resolve().parent)
_ensure_scripts_dir_on_path(sys.path, _SCRIPTS_DIR)

import freestanding_c_sysroot

DEFAULT_WASM_TARGETS: tuple[str, ...] = (
    "wasm32-wasip1",
    "wasm32-wasip1-threads",
    "wasm32-wasip2",
    "wasm32-unknown-unknown",
    "wasm64-unknown-unknown",
)

BASE_WASM_TARGET_FEATURES: tuple[str, ...] = (
    "+bulk-memory",
    "+sign-ext",
    "+mutable-globals",
    "+nontrapping-fptoint",
    "+simd128",
    "+tail-call",
)

LLVM_BITCODE_MAGICS: tuple[bytes, ...] = (
    b"BC\xc0\xde",
    b"\xde\xc0\x17\x0b",
)


@dataclasses.dataclass(frozen=True)
class WasmSysrootBuildConfig:
    """Configuration governing a multi-target WebAssembly runtime sysroot build.

    Attributes:
        repo_root: Workspace root directory containing `Cargo.toml`.
        output_dir: Destination `wasm-sysroot` directory where `lib/coblang/<triple>/` is staged.
        cargo_target_dir: Base Cargo `target/` directory for standard and LTO builds.
        targets: Tuple of WebAssembly Rust target triples to build.
        wasi_sdk_dir: Optional `wasi-sdk` root directory providing `share/wasi-sysroot` and builtins.
        adapters_dir: Optional directory containing `wasi_snapshot_preview1.{command,reactor}.wasm`.
        build_lto: Whether to also build LLVM bitcode `libcoblang_rt_lto.a` archives.
        locked: Whether to pass `--locked` to `cargo build`.
        dry_run: When `True`, logs planned commands without invoking subprocesses.
    """

    repo_root: pathlib.Path
    output_dir: pathlib.Path
    cargo_target_dir: pathlib.Path
    targets: tuple[str, ...]
    wasi_sdk_dir: pathlib.Path | None
    adapters_dir: pathlib.Path | None
    build_lto: bool
    locked: bool
    dry_run: bool


def rustflags_for_wasm_target(
    target_triple: str, lto_bitcode: bool, ambient_rustflags: str = ""
) -> str:
    """Computes `RUSTFLAGS` for `target_triple` in standard or `-C linker-plugin-lto` mode.

    Args:
        target_triple: Target WebAssembly Rust triple.
        lto_bitcode: `True` when building `libcoblang_rt_lto.a` with embedded LLVM bitcode.
        ambient_rustflags: Existing `RUSTFLAGS` string from the caller's environment.

    Returns:
        Space-joined `RUSTFLAGS` string.
    """
    features = list(BASE_WASM_TARGET_FEATURES)
    if target_triple == "wasm32-wasip1-threads":
        features.append("+atomics")
    if target_triple == "wasm64-unknown-unknown":
        features.append("+memory64")
    tokens = [t for t in ambient_rustflags.split() if t]
    tokens.extend(
        [
            "-C",
            "opt-level=3",
            "-C",
            "debuginfo=0",
            "-C",
            f"target-feature={','.join(features)}",
        ]
    )
    if lto_bitcode:
        tokens.extend(
            [
                "-C",
                "linker-plugin-lto",
                "-C",
                "codegen-units=1",
            ]
        )
    return " ".join(tokens)


def archive_contains_llvm_bitcode(archive_path: pathlib.Path) -> bool:
    """Checks whether an `!<arch>` static archive embeds LLVM bitcode members or bitcode sections.

    Args:
        archive_path: Path to `libcoblang_rt_lto.a`.

    Returns:
        `True` if `archive_path` starts with `!<arch>\\n` (or `!<thin>\\n`) and contains LLVM bitcode magic bytes.
    """
    if not archive_path.is_file():
        return False
    data = archive_path.read_bytes()
    if not data.startswith((b"!<arch>\n", b"!<thin>\n")):
        return False
    return any(magic in data for magic in LLVM_BITCODE_MAGICS)


def build_cargo_command(
    target_triple: str,
    target_dir: pathlib.Path,
    locked: bool,
    staticlib_only: bool = False,
) -> list[str]:
    """Constructs the `cargo build` or `cargo rustc --crate-type staticlib` argv for `coblang-rt-abi`.

    Args:
        target_triple: Target WebAssembly Rust triple.
        target_dir: Cargo `--target-dir` path.
        locked: Whether to append `--locked`.
        staticlib_only: When `True` (LTO bitcode pass), invokes `cargo rustc --lib --crate-type staticlib`
            so `wasm-component-ld` is not invoked on `cdylib` (`wasm32-wasip2`).

    Returns:
        Command argument list suitable for `subprocess.run`.
    """
    subcmd = "rustc" if staticlib_only else "build"
    cmd = ["cargo"]
    if target_triple == "wasm64-unknown-unknown":
        cmd.extend(["+nightly", subcmd, "-Z", "build-std=std,panic_abort"])
    else:
        cmd.append(subcmd)
    cmd.extend(
        [
            "--release",
            "--target",
            target_triple,
            "--target-dir",
            str(target_dir),
            "-p",
            "coblang-rt-abi",
        ]
    )
    if locked:
        cmd.append("--locked")
    if staticlib_only:
        cmd.extend(["--lib", "--crate-type", "staticlib"])
    return cmd


def discover_wasi_sdk_dir(
    explicit_dir: pathlib.Path | None,
    repo_root: pathlib.Path,
    env: dict[str, str],
) -> pathlib.Path | None:
    """Resolves a `wasi-sdk` installation directory from CLI flag, environment, or `.wasm-cache`.

    Args:
        explicit_dir: Optional `--wasi-sdk` CLI path.
        repo_root: Workspace root directory (probed for `.wasm-cache/wasi-sdk`).
        env: Environment variable dictionary (`WASI_SDK_PATH`, `WASI_SYSROOT`).

    Returns:
        Resolved directory path if found, or `None`.
    """
    candidates: list[pathlib.Path] = []
    if explicit_dir is not None:
        candidates.append(explicit_dir)
    if env.get("WASI_SDK_PATH"):
        candidates.append(pathlib.Path(env["WASI_SDK_PATH"]))
    if env.get("WASI_SYSROOT"):
        candidates.append(pathlib.Path(env["WASI_SYSROOT"]))
    cache_root = repo_root / ".wasm-cache"
    if cache_root.is_dir():
        candidates.extend(sorted(cache_root.glob("wasi-sdk*")))
    for cand in candidates:
        if cand.is_dir():
            return cand
    return None


def query_rustc_sysroot(env: dict[str, str]) -> pathlib.Path | None:
    """Queries `rustc --print sysroot` to locate Rust's `self-contained` WASI CRT/libc archives.

    Args:
        env: Process environment dictionary.

    Returns:
        Resolved `rustc` sysroot directory path, or `None` if `rustc` is unavailable.
    """
    try:
        proc = subprocess.run(
            ["rustc", "--print", "sysroot"],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
    except OSError:
        return None
    raw = proc.stdout.strip()
    if proc.returncode == 0 and raw:
        cand = pathlib.Path(raw)
        if cand.is_dir():
            return cand
    return None


def overlay_rustc_self_contained_wasi_libs(
    rustc_sysroot: pathlib.Path | None,
    target_triple: str,
    dst_sys_lib: pathlib.Path,
) -> int:
    """Overlays Rust's `rustlib/<triple>/lib/self-contained` CRT/libc archives onto `dst_sys_lib`.

    Overlaying Rust's exact `crt1-command.o`, `crt1-reactor.o`, `libc.a`, and `libunwind.a`
    ensures C companion objects and `libcoblang_rt.a` share one unified `wasi-libc` / `dlmalloc` ABI.

    Args:
        rustc_sysroot: Optional `rustc --print sysroot` directory.
        target_triple: Target WebAssembly triple (e.g. `"wasm32-wasip1"`).
        dst_sys_lib: Destination `sysroot/lib/<target_triple>` directory.

    Returns:
        Number of files overlaid from `self-contained`.
    """
    if rustc_sysroot is None:
        return 0
    sc_candidates = (
        rustc_sysroot / "lib" / "rustlib" / target_triple / "lib" / "self-contained",
        rustc_sysroot / "lib" / "rustlib" / "wasm32-wasip1" / "lib" / "self-contained",
    )
    sc_dir = next((d for d in sc_candidates if d.is_dir()), None)
    if sc_dir is None:
        return 0
    dst_sys_lib.mkdir(parents=True, exist_ok=True)
    overlaid = 0
    for entry in sorted(sc_dir.iterdir()):
        if entry.is_file() and entry.suffix in (".a", ".o"):
            shutil.copy2(entry, dst_sys_lib / entry.name)
            overlaid += 1
    return overlaid


def stage_wasi_libc_and_builtins(
    wasi_sdk_dir: pathlib.Path,
    target_triple: str,
    triple_out_dir: pathlib.Path,
    rustc_sysroot: pathlib.Path | None = None,
) -> int:
    """Copies minimal Apache-2.0/MIT `wasi-sysroot` CRT/libc objects and `clang` builtins for `target_triple`.

    Args:
        wasi_sdk_dir: Root `wasi-sdk` or standalone `wasi-sysroot` directory.
        target_triple: Target WebAssembly triple (e.g. `"wasm32-wasip1"`).
        triple_out_dir: Destination `lib/coblang/<target_triple>` directory.
        rustc_sysroot: Optional `rustc --print sysroot` directory used to align `crt1-*.o` and `libc.a`.

    Returns:
        Number of sysroot/builtin files staged.
    """
    if "wasi" not in target_triple:
        return 0
    sysroot_base = (
        wasi_sdk_dir / "share" / "wasi-sysroot"
        if (wasi_sdk_dir / "share" / "wasi-sysroot").is_dir()
        else wasi_sdk_dir
    )
    lib_candidates = (
        sysroot_base / "lib" / target_triple,
        sysroot_base / "lib" / "wasm32-wasip1",
        sysroot_base / "lib" / "wasm32-wasi",
    )
    src_lib_dir = next((d for d in lib_candidates if d.is_dir()), None)
    copied = 0
    dst_sys_lib = triple_out_dir / "sysroot" / "lib" / target_triple
    if src_lib_dir is not None:
        dst_sys_lib.mkdir(parents=True, exist_ok=True)
        for entry in sorted(src_lib_dir.iterdir()):
            if entry.is_file() and entry.suffix in (".a", ".o", ".so"):
                shutil.copy2(entry, dst_sys_lib / entry.name)
                copied += 1
    copied += overlay_rustc_self_contained_wasi_libs(
        rustc_sysroot, target_triple, dst_sys_lib
    )
    inc_src = sysroot_base / "include"
    if inc_src.is_dir():
        dst_inc = triple_out_dir / "sysroot" / "include"
        if dst_inc.exists():
            shutil.rmtree(dst_inc)
        shutil.copytree(inc_src, dst_inc)
        copied += 1

    for builtin in sorted(wasi_sdk_dir.rglob("libclang_rt.builtins-wasm32*.a")):
        if builtin.is_file():
            shutil.copy2(builtin, triple_out_dir / "libclang_rt.builtins-wasm32.a")
            copied += 1
            break
    return copied


def stage_wasip2_adapters(
    search_dirs: Sequence[pathlib.Path],
    triple_out_dir: pathlib.Path,
) -> int:
    """Stages WASI Preview 2 component adapter modules (`wasi_snapshot_preview1.*.wasm`) when available.

    Args:
        search_dirs: Candidate directories searched for adapter `.wasm` modules.
        triple_out_dir: Destination `lib/coblang/wasm32-wasip2` directory.

    Returns:
        Number of adapter `.wasm` modules copied.
    """
    copied = 0
    adapters_out = triple_out_dir / "adapters"
    for adapter_name in (
        "wasi_snapshot_preview1.command.wasm",
        "wasi_snapshot_preview1.reactor.wasm",
    ):
        for base in search_dirs:
            if not base.is_dir():
                continue
            direct = base / adapter_name
            hit = direct if direct.is_file() else next(base.rglob(adapter_name), None)
            if hit is not None and hit.is_file():
                adapters_out.mkdir(parents=True, exist_ok=True)
                shutil.copy2(hit, adapters_out / adapter_name)
                copied += 1
                break
    return copied


def prioritize_windows_msvc_path(
    env: dict[str, str], sep: str = os.pathsep, is_windows: bool = os.name == "nt"
) -> None:
    """Places MSVC `VC\\Tools\\MSVC\\*\\bin\\Host*` ahead of Git/MSYS2 `/usr/bin` on Windows.

    Git for Windows (`C:\\Program Files\\Git\\bin\\bash.exe`) prepends `/usr/bin`
    (`C:\\Program Files\\Git\\usr\\bin`) to `PATH`, shadowing Microsoft's PE/COFF `link.exe`
    with GNU coreutils `/usr/bin/link.exe`. Reordering `PATH` ensures `rustc` always invokes
    MSVC `link.exe` when linking host `build.rs` and `proc-macro` crates.

    Args:
        env: Mutable subprocess environment dictionary updated in place.
        sep: Path list separator (`';'` on Windows).
        is_windows: Whether Windows `PATH` sanitization is active.
    """
    if not is_windows:
        return
    parts = [p for p in env.get("PATH", "").split(sep) if p]
    vc_tools = env.get("VCToolsInstallDir", "").strip().rstrip("/\\")
    if vc_tools:
        host_arch = env.get("VSCMD_ARG_HOST_ARCH", "x64").strip() or "x64"
        tgt_arch = env.get("VSCMD_ARG_TGT_ARCH", host_arch).strip() or host_arch
        synthesized = f"{vc_tools}\\bin\\Host{host_arch}\\{tgt_arch}"
        norm_existing = {p.replace("/", "\\").rstrip("\\").lower() for p in parts}
        if synthesized.replace("/", "\\").lower() not in norm_existing and (
            pathlib.Path(synthesized).is_dir() or sep == ";"
        ):
            parts.insert(0, synthesized)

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


def build_and_stage_wasm_sysroot(
    config: WasmSysrootBuildConfig,
    base_env: dict[str, str],
    runner: Callable[[Sequence[str], dict[str, str], pathlib.Path], None] | None = None,
) -> list[pathlib.Path]:
    """Builds standard and LTO `coblang-rt-abi` archives across `config.targets` and stages `config.output_dir`.

    Args:
        config: Strongly-typed sysroot build configuration.
        base_env: Base subprocess environment dictionary.
        runner: Optional command runner callback `(cmd, env, cwd) -> None` for testing.

    Returns:
        List of staged per-target sysroot directories (`lib/coblang/<triple>`).

    Raises:
        FileNotFoundError: If an expected `libcoblang_rt.a` archive is missing after build.
        RuntimeError: If `libcoblang_rt_lto.a` lacks embedded LLVM bitcode.
    """
    sanitized_base = dict(base_env)
    prioritize_windows_msvc_path(sanitized_base)
    base_env = sanitized_base
    exec_cmd = runner or _default_command_runner
    std_target_dir = config.cargo_target_dir
    lto_target_dir = config.cargo_target_dir / "wasm-lto"
    ambient_flags = base_env.get("RUSTFLAGS", "")
    wasi_sdk = discover_wasi_sdk_dir(config.wasi_sdk_dir, config.repo_root, base_env)
    rustc_sys = None if runner is not None else query_rustc_sysroot(base_env)

    staged_dirs: list[pathlib.Path] = []
    for triple in config.targets:
        triple_out = config.output_dir / "lib" / "coblang" / triple
        triple_out.mkdir(parents=True, exist_ok=True)

        std_env = dict(base_env)
        std_env["RUSTFLAGS"] = rustflags_for_wasm_target(
            triple, lto_bitcode=False, ambient_rustflags=ambient_flags
        )
        std_cmd = build_cargo_command(triple, std_target_dir, config.locked)
        if config.dry_run:
            print(f"[dry-run] RUSTFLAGS='{std_env['RUSTFLAGS']}' {' '.join(std_cmd)}")
        else:
            exec_cmd(std_cmd, std_env, config.repo_root)
            rel_dir = std_target_dir / triple / "release"
            std_a = rel_dir / "libcoblang_rt.a"
            if not std_a.is_file():
                raise FileNotFoundError(f"missing built WASM archive: {std_a}")
            shutil.copy2(std_a, triple_out / "libcoblang_rt.a")
            rt_wasm = rel_dir / "coblang_rt.wasm"
            if rt_wasm.is_file():
                shutil.copy2(rt_wasm, triple_out / "coblang_rt.wasm")

        if config.build_lto:
            lto_env = dict(base_env)
            lto_env["RUSTFLAGS"] = rustflags_for_wasm_target(
                triple, lto_bitcode=True, ambient_rustflags=ambient_flags
            )
            lto_cmd = build_cargo_command(
                triple, lto_target_dir, config.locked, staticlib_only=True
            )
            if config.dry_run:
                print(
                    f"[dry-run] RUSTFLAGS='{lto_env['RUSTFLAGS']}' {' '.join(lto_cmd)}"
                )
            else:
                exec_cmd(lto_cmd, lto_env, config.repo_root)
                lto_a = lto_target_dir / triple / "release" / "libcoblang_rt.a"
                if not lto_a.is_file():
                    raise FileNotFoundError(f"missing built WASM LTO archive: {lto_a}")
                if not archive_contains_llvm_bitcode(lto_a):
                    raise RuntimeError(
                        f"LTO archive does not contain LLVM bitcode members: {lto_a}"
                    )
                shutil.copy2(lto_a, triple_out / "libcoblang_rt_lto.a")
                std_rel = std_target_dir / triple / "release"
                if std_rel.is_dir():
                    shutil.copy2(lto_a, std_rel / "libcoblang_rt_lto.a")

        if not config.dry_run:
            if triple in freestanding_c_sysroot.FREESTANDING_WASM_TARGETS:
                freestanding_c_sysroot.stage_freestanding_c_sysroot(
                    triple_out,
                    triple,
                    base_env,
                    wasi_sdk_dir=wasi_sdk,
                    runner=runner,
                )
            elif wasi_sdk is not None:
                stage_wasi_libc_and_builtins(wasi_sdk, triple, triple_out, rustc_sys)
            if triple == "wasm32-wasip2":
                adapter_roots: list[pathlib.Path] = []
                if config.adapters_dir is not None:
                    adapter_roots.append(config.adapters_dir)
                if wasi_sdk is not None:
                    adapter_roots.append(wasi_sdk)
                adapter_roots.append(config.repo_root / ".wasm-cache")
                stage_wasip2_adapters(adapter_roots, triple_out)

        staged_dirs.append(triple_out)
    return staged_dirs


def _default_command_runner(
    cmd: Sequence[str], env: dict[str, str], cwd: pathlib.Path
) -> None:
    """Executes `cmd` in `cwd` with `env`, raising `RuntimeError` on non-zero exit.

    Args:
        cmd: Command argv sequence.
        env: Subprocess environment dictionary.
        cwd: Working directory path.

    Raises:
        RuntimeError: If the subprocess exits with a non-zero return code.
    """
    proc = subprocess.run(list(cmd), cwd=cwd, env=env, check=False)
    if proc.returncode != 0:
        raise RuntimeError(f"command failed (exit {proc.returncode}): {' '.join(cmd)}")


def parse_cli_args(argv: Sequence[str]) -> argparse.Namespace:
    """Parses CLI arguments for `scripts/build_wasm_sysroot.py`.

    Args:
        argv: Argument vector excluding `sys.argv[0]`.

    Returns:
        Parsed `argparse.Namespace`.
    """
    parser = argparse.ArgumentParser(
        description="Build and stage coblang WebAssembly standard + LTO sysroots."
    )
    parser.add_argument(
        "--output-dir",
        type=pathlib.Path,
        default=None,
        help="Output sysroot root directory (default: <repo>/target/wasm-sysroot).",
    )
    parser.add_argument(
        "--target-dir",
        type=pathlib.Path,
        default=None,
        help="Cargo target directory (default: $CARGO_TARGET_DIR or <repo>/target).",
    )
    parser.add_argument(
        "--targets",
        type=str,
        default=",".join(DEFAULT_WASM_TARGETS),
        help="Comma-separated list of WASM Rust targets to build.",
    )
    parser.add_argument(
        "--wasi-sdk",
        type=pathlib.Path,
        default=None,
        help="Optional path to wasi-sdk or wasi-sysroot directory.",
    )
    parser.add_argument(
        "--adapters-dir",
        type=pathlib.Path,
        default=None,
        help="Optional directory containing WASI P2 adapter .wasm files.",
    )
    parser.add_argument(
        "--no-lto",
        action="store_true",
        help="Skip building LLVM bitcode libcoblang_rt_lto.a archives.",
    )
    parser.add_argument(
        "--locked",
        action="store_true",
        help="Pass --locked to cargo build.",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print planned cargo build commands without executing.",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in unit self-tests and exit.",
    )
    return parser.parse_args(list(argv))


class BuildWasmSysrootSelfTests(unittest.TestCase):
    """Branch-complete self-test suite for `scripts/build_wasm_sysroot.py`."""

    def test_rustflags_and_bitcode_detection(self) -> None:
        """Verifies target feature composition, `+atomics` on threads, and bitcode archive detection."""
        std_flags = rustflags_for_wasm_target("wasm32-wasip1", lto_bitcode=False)
        self.assertIn("debuginfo=0", std_flags)
        self.assertIn("+simd128", std_flags)
        self.assertIn("+tail-call", std_flags)
        self.assertNotIn("+atomics", std_flags)
        self.assertNotIn("linker-plugin-lto", std_flags)

        thr_lto_flags = rustflags_for_wasm_target(
            "wasm32-wasip1-threads",
            lto_bitcode=True,
            ambient_rustflags="-D warnings",
        )
        self.assertIn("-D warnings", thr_lto_flags)
        self.assertIn("+atomics", thr_lto_flags)
        self.assertIn("linker-plugin-lto", thr_lto_flags)
        self.assertIn("codegen-units=1", thr_lto_flags)
        w64_flags = rustflags_for_wasm_target(
            "wasm64-unknown-unknown", lto_bitcode=False
        )
        self.assertIn("+memory64", w64_flags)
        w64_cmd = build_cargo_command(
            "wasm64-unknown-unknown",
            pathlib.Path("target/wasm64"),
            locked=False,
        )
        self.assertIn("+nightly", w64_cmd)
        self.assertIn("build-std=std,panic_abort", w64_cmd)
        self.assertIn(
            "staticlib",
            build_cargo_command(
                "wasm32-wasip2",
                pathlib.Path("target/wasm-lto"),
                locked=True,
                staticlib_only=True,
            ),
        )

        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            self.assertFalse(archive_contains_llvm_bitcode(tmp / "missing.a"))
            bad_hdr = tmp / "bad.a"
            bad_hdr.write_bytes(b"NOT_AN_ARCHIVE" + b"BC\xc0\xde")
            self.assertFalse(archive_contains_llvm_bitcode(bad_hdr))
            no_bc = tmp / "plain.a"
            no_bc.write_bytes(b"!<arch>\n\0asm\x01\x00\x00\x00")
            self.assertFalse(archive_contains_llvm_bitcode(no_bc))
            ok_bc = tmp / "lto.a"
            ok_bc.write_bytes(b"!<arch>\nmember_header___BC\xc0\xde\x00\x00")
            self.assertTrue(archive_contains_llvm_bitcode(ok_bc))

    def test_staging_pipeline_and_error_branches(self) -> None:
        """Verifies dry-run, full multi-target staging, WASI libc/adapter copying, and missing/non-bitcode errors."""
        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            wasi_sdk = tmp / "wasi-sdk"
            sys_lib = wasi_sdk / "share" / "wasi-sysroot" / "lib" / "wasm32-wasip1"
            sys_inc = wasi_sdk / "share" / "wasi-sysroot" / "include"
            sys_lib.mkdir(parents=True)
            sys_inc.mkdir(parents=True)
            (sys_lib / "libc.a").write_bytes(b"!<arch>\n")
            (sys_lib / "crt1.o").write_bytes(b"\0asm\x01\x00\x00\x00")
            (sys_inc / "stdlib.h").write_text("/* stub */\n", encoding="utf-8")
            (wasi_sdk / "libclang_rt.builtins-wasm32.a").write_bytes(b"!<arch>\n")
            adapters = tmp / "adapters"
            adapters.mkdir()
            (adapters / "wasi_snapshot_preview1.command.wasm").write_bytes(
                b"\0asm\x01\x00\x00\x00"
            )
            (adapters / "wasi_snapshot_preview1.reactor.wasm").write_bytes(
                b"\0asm\x01\x00\x00\x00"
            )

            self.assertEqual(
                discover_wasi_sdk_dir(None, tmp, {"WASI_SDK_PATH": str(wasi_sdk)}),
                wasi_sdk,
            )
            self.assertIsNone(discover_wasi_sdk_dir(None, tmp, {}))

            dry_cfg = WasmSysrootBuildConfig(
                repo_root=tmp,
                output_dir=tmp / "dry-out",
                cargo_target_dir=tmp / "target",
                targets=("wasm32-wasip1", "wasm32-unknown-unknown"),
                wasi_sdk_dir=wasi_sdk,
                adapters_dir=adapters,
                build_lto=True,
                locked=True,
                dry_run=True,
            )
            dry_staged = build_and_stage_wasm_sysroot(dry_cfg, {})
            self.assertEqual(len(dry_staged), 2)

            def fake_runner(
                cmd: Sequence[str], _env: dict[str, str], _cwd: pathlib.Path
            ) -> None:
                """Synthesizes `libcoblang_rt.a` and `coblang_rt.wasm` in `--target-dir`.

                Args:
                    cmd: Command token sequence.
                    _env: Subprocess environment dictionary.
                    _cwd: Working directory path.
                """
                cmd_list = list(cmd)
                if "--target-dir" not in cmd_list:
                    if "-o" in cmd_list:
                        out_p = pathlib.Path(cmd_list[cmd_list.index("-o") + 1])
                        out_p.parent.mkdir(parents=True, exist_ok=True)
                        out_p.write_bytes(b"\0asm\x01\x00\x00\x00")
                    else:
                        arc_p = pathlib.Path(cmd_list[cmd_list.index("crs") + 1])
                        arc_p.parent.mkdir(parents=True, exist_ok=True)
                        arc_p.write_bytes(b"!<arch>\n\0asm\x01\x00\x00\x00")
                    return
                triple = cmd_list[cmd_list.index("--target") + 1]
                tdir = pathlib.Path(cmd_list[cmd_list.index("--target-dir") + 1])
                rel = tdir / triple / "release"
                rel.mkdir(parents=True, exist_ok=True)
                payload = (
                    b"!<arch>\nBC\xc0\xde"
                    if tdir.name == "wasm-lto"
                    else b"!<arch>\n\0asm\x01\x00\x00\x00"
                )
                (rel / "libcoblang_rt.a").write_bytes(payload)
                (rel / "coblang_rt.wasm").write_bytes(b"\0asm\x01\x00\x00\x00")

            live_cfg = dataclasses.replace(
                dry_cfg,
                output_dir=tmp / "sysroot-out",
                targets=("wasm32-wasip1", "wasm32-wasip2", "wasm32-unknown-unknown"),
                dry_run=False,
            )
            staged = build_and_stage_wasm_sysroot(live_cfg, {}, runner=fake_runner)
            self.assertEqual(len(staged), 3)
            p1_out = live_cfg.output_dir / "lib" / "coblang" / "wasm32-wasip1"
            p2_out = live_cfg.output_dir / "lib" / "coblang" / "wasm32-wasip2"
            unk_out = live_cfg.output_dir / "lib" / "coblang" / "wasm32-unknown-unknown"
            self.assertTrue((p1_out / "libcoblang_rt.a").is_file())
            self.assertTrue((p1_out / "libcoblang_rt_lto.a").is_file())
            self.assertTrue((p1_out / "coblang_rt.wasm").is_file())
            self.assertTrue((p1_out / "libclang_rt.builtins-wasm32.a").is_file())
            self.assertTrue(
                (p1_out / "sysroot" / "lib" / "wasm32-wasip1" / "libc.a").is_file()
            )
            self.assertTrue(
                (p2_out / "adapters" / "wasi_snapshot_preview1.command.wasm").is_file()
            )
            self.assertTrue((unk_out / "libcoblang_rt_lto.a").is_file())
            self.assertTrue(
                (
                    unk_out / "sysroot" / "lib" / "wasm32-unknown-unknown" / "libc.a"
                ).is_file()
            )
            self.assertTrue(
                (
                    unk_out
                    / "sysroot"
                    / "include"
                    / "wasm32-unknown-unknown"
                    / "stdio.h"
                ).is_file()
            )

            fake_rustc_sys = tmp / "fake-rustc-sysroot"
            sc_dir = (
                fake_rustc_sys
                / "lib"
                / "rustlib"
                / "wasm32-wasip1"
                / "lib"
                / "self-contained"
            )
            sc_dir.mkdir(parents=True)
            (sc_dir / "libc.a").write_bytes(b"!<arch>\nRUSTC_LIBC")
            overlaid = overlay_rustc_self_contained_wasi_libs(
                fake_rustc_sys,
                "wasm32-wasip1",
                p1_out / "sysroot" / "lib" / "wasm32-wasip1",
            )
            self.assertEqual(overlaid, 1)
            self.assertEqual(
                (p1_out / "sysroot" / "lib" / "wasm32-wasip1" / "libc.a").read_bytes(),
                b"!<arch>\nRUSTC_LIBC",
            )

            def bad_lto_runner(
                cmd: Sequence[str], _env: dict[str, str], _cwd: pathlib.Path
            ) -> None:
                """Writes non-bitcode bytes into the LTO target dir to verify bitcode check failure.

                Args:
                    cmd: Command token sequence.
                    _env: Subprocess environment dictionary.
                    _cwd: Working directory path.
                """
                cmd_list = list(cmd)
                triple = cmd_list[cmd_list.index("--target") + 1]
                tdir = pathlib.Path(cmd_list[cmd_list.index("--target-dir") + 1])
                rel = tdir / triple / "release"
                rel.mkdir(parents=True, exist_ok=True)
                (rel / "libcoblang_rt.a").write_bytes(b"!<arch>\nNO_BITCODE")

            with self.assertRaises(RuntimeError):
                build_and_stage_wasm_sysroot(
                    dataclasses.replace(
                        live_cfg,
                        output_dir=tmp / "bad-out",
                        targets=("wasm32-wasip1",),
                        wasi_sdk_dir=None,
                    ),
                    {},
                    runner=bad_lto_runner,
                )

            import contextlib
            import io
            import unittest.mock

            sample_paths: list[str] = []
            _ensure_scripts_dir_on_path(sample_paths, "/tmp/scripts")
            _ensure_scripts_dir_on_path(sample_paths, "/tmp/scripts")
            self.assertEqual(sample_paths, ["/tmp/scripts"])

            cache_sdk = tmp / ".wasm-cache" / "wasi-sdk-cached"
            cache_sdk.mkdir(parents=True)
            self.assertEqual(
                discover_wasi_sdk_dir(
                    None, tmp, {"WASI_SYSROOT": str(tmp / "nonexistent-sysroot")}
                ),
                cache_sdk,
            )

            with unittest.mock.patch("subprocess.run", side_effect=OSError("no rustc")):
                self.assertIsNone(query_rustc_sysroot({}))
            with unittest.mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["rustc"], 1, "", ""),
            ):
                self.assertIsNone(query_rustc_sysroot({}))
            with unittest.mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(
                    ["rustc"], 0, f"{tmp / 'missing_sysroot'}\n", ""
                ),
            ):
                self.assertIsNone(query_rustc_sysroot({}))
            with unittest.mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["rustc"], 0, f"{tmp}\n", ""),
            ):
                self.assertEqual(query_rustc_sysroot({}), tmp)

            self.assertEqual(
                overlay_rustc_self_contained_wasi_libs(
                    tmp / "no_sc", "wasm32-wasip1", tmp / "dst"
                ),
                0,
            )
            (sc_dir / "NOTES.txt").write_text("ignore", encoding="utf-8")
            self.assertEqual(
                overlay_rustc_self_contained_wasi_libs(
                    fake_rustc_sys,
                    "wasm32-wasip1",
                    p1_out / "sysroot" / "lib" / "wasm32-wasip1",
                ),
                1,
            )

            self.assertEqual(
                stage_wasi_libc_and_builtins(
                    wasi_sdk, "wasm32-unknown-unknown", unk_out
                ),
                0,
            )
            (sys_lib / "README.txt").write_text("skip", encoding="utf-8")
            self.assertGreater(
                stage_wasi_libc_and_builtins(wasi_sdk, "wasm32-wasip1", p1_out), 0
            )
            empty_sdk = tmp / "empty-sdk"
            (empty_sdk / "libclang_rt.builtins-wasm32-dir.a").mkdir(parents=True)
            self.assertEqual(
                stage_wasi_libc_and_builtins(
                    empty_sdk, "wasm32-wasip1", tmp / "empty-sdk-out"
                ),
                0,
            )

            dir_adapter_root = tmp / "dir-adapter-root"
            (dir_adapter_root / "wasi_snapshot_preview1.command.wasm").mkdir(
                parents=True
            )
            self.assertEqual(
                stage_wasip2_adapters(
                    (tmp / "no-such-dir", dir_adapter_root), tmp / "no-adapters-out"
                ),
                0,
            )

            def minimal_std_runner(
                cmd: Sequence[str], _env: dict[str, str], _cwd: pathlib.Path
            ) -> None:
                """Writes only `libcoblang_rt.a` (without `coblang_rt.wasm`).

                Args:
                    cmd: Command token sequence.
                    _env: Subprocess environment dictionary.
                    _cwd: Working directory path.
                """
                cmd_list = list(cmd)
                triple = cmd_list[cmd_list.index("--target") + 1]
                tdir = pathlib.Path(cmd_list[cmd_list.index("--target-dir") + 1])
                rel = tdir / triple / "release"
                rel.mkdir(parents=True, exist_ok=True)
                (rel / "libcoblang_rt.a").write_bytes(b"!<arch>\n\0asm\x01\x00\x00\x00")

            no_sdk_repo = tmp / "no-sdk-repo"
            no_sdk_repo.mkdir()
            build_and_stage_wasm_sysroot(
                WasmSysrootBuildConfig(
                    repo_root=no_sdk_repo,
                    output_dir=tmp / "min-out",
                    cargo_target_dir=tmp / "min-target",
                    targets=("wasm32-wasip2",),
                    wasi_sdk_dir=None,
                    adapters_dir=None,
                    build_lto=False,
                    locked=False,
                    dry_run=False,
                ),
                {},
                runner=minimal_std_runner,
            )

            with self.assertRaises(FileNotFoundError):
                build_and_stage_wasm_sysroot(
                    dataclasses.replace(
                        live_cfg,
                        cargo_target_dir=tmp / "missing-std-t",
                        targets=("wasm32-wasip1",),
                        wasi_sdk_dir=None,
                    ),
                    {},
                    runner=lambda _c, _e, _d: None,
                )

            def missing_lto_runner(
                cmd: Sequence[str], _env: dict[str, str], _cwd: pathlib.Path
            ) -> None:
                """Creates std archive only, omitting LTO archive.

                Args:
                    cmd: Command token sequence.
                    _env: Subprocess environment dictionary.
                    _cwd: Working directory path.
                """
                cmd_list = list(cmd)
                tdir = pathlib.Path(cmd_list[cmd_list.index("--target-dir") + 1])
                if tdir.name != "wasm-lto":
                    minimal_std_runner(cmd, _env, _cwd)

            with self.assertRaises(FileNotFoundError):
                build_and_stage_wasm_sysroot(
                    dataclasses.replace(
                        live_cfg,
                        cargo_target_dir=tmp / "missing-lto-t",
                        targets=("wasm32-wasip1",),
                        wasi_sdk_dir=None,
                    ),
                    {},
                    runner=missing_lto_runner,
                )

            vanishing_t = tmp / "vanishing-std-t"

            def vanishing_std_rel_runner(
                cmd: Sequence[str], _env: dict[str, str], _cwd: pathlib.Path
            ) -> None:
                """Removes `std_rel` during LTO pass to exercise `if std_rel.is_dir():` False branch.

                Args:
                    cmd: Command token sequence.
                    _env: Subprocess environment dictionary.
                    _cwd: Working directory path.
                """
                cmd_list = list(cmd)
                triple = cmd_list[cmd_list.index("--target") + 1]
                tdir = pathlib.Path(cmd_list[cmd_list.index("--target-dir") + 1])
                rel = tdir / triple / "release"
                rel.mkdir(parents=True, exist_ok=True)
                if tdir.name == "wasm-lto":
                    (rel / "libcoblang_rt.a").write_bytes(b"!<arch>\nBC\xc0\xde")
                    shutil.rmtree(vanishing_t / triple / "release")
                else:
                    (rel / "libcoblang_rt.a").write_bytes(b"!<arch>\nSTD")

            build_and_stage_wasm_sysroot(
                dataclasses.replace(
                    live_cfg,
                    repo_root=no_sdk_repo,
                    output_dir=tmp / "vanish-out",
                    cargo_target_dir=vanishing_t,
                    targets=("wasm32-wasip1",),
                    wasi_sdk_dir=None,
                ),
                {},
                runner=vanishing_std_rel_runner,
            )

            _default_command_runner(
                [sys.executable, "-c", "pass"], dict(os.environ), tmp
            )
            with self.assertRaises(RuntimeError):
                _default_command_runner(
                    [sys.executable, "-c", "import sys; sys.exit(2)"],
                    dict(os.environ),
                    tmp,
                )

            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(
                    main(
                        [
                            "--dry-run",
                            "--target-dir",
                            str(tmp / "cli-t"),
                            "--output-dir",
                            str(tmp / "cli-o"),
                            "--wasi-sdk",
                            str(wasi_sdk),
                            "--adapters-dir",
                            str(adapters),
                            "--targets",
                            "wasm32-wasip1",
                        ]
                    ),
                    0,
                )
                self.assertEqual(
                    main(["--dry-run", "--targets", "wasm32-wasip1"]),
                    0,
                )

            parsed = parse_cli_args(
                ["--dry-run", "--locked", "--targets", "wasm32-wasip1"]
            )
            self.assertTrue(parsed.dry_run)
            self.assertTrue(parsed.locked)

            noop_env = {"PATH": "/usr/bin:/bin"}
            prioritize_windows_msvc_path(noop_env, sep=":", is_windows=False)
            self.assertEqual(noop_env["PATH"], "/usr/bin:/bin")

            no_vc_env = {"PATH": r"C:\Git\usr\bin;C:\Windows\System32"}
            prioritize_windows_msvc_path(no_vc_env, sep=";", is_windows=True)
            self.assertTrue(no_vc_env["PATH"].endswith(r"C:\Git\usr\bin"))

            win_env = {
                "PATH": r"C:\Program Files\Git\usr\bin;C:\Tools",
                "VCToolsInstallDir": r"C:\VS\VC\Tools\MSVC\14.44\\",
            }
            prioritize_windows_msvc_path(win_env, sep=";", is_windows=True)
            self.assertTrue(
                win_env["PATH"].startswith(r"C:\VS\VC\Tools\MSVC\14.44\bin\Hostx64\x64")
            )
            prioritize_windows_msvc_path(win_env, sep=";", is_windows=True)
            self.assertTrue(win_env["PATH"].endswith(r"C:\Program Files\Git\usr\bin"))


def run_self_tests() -> int:
    """Executes `BuildWasmSysrootSelfTests` and returns exit status (`0` on pass, `1` on failure).

    Returns:
        Process exit status code.
    """
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(BuildWasmSysrootSelfTests)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entrypoint for `scripts/build_wasm_sysroot.py`.

    Args:
        argv: Optional CLI argument sequence (defaults to `sys.argv[1:]`).

    Returns:
        Exit status (`0` on success).
    """
    args = parse_cli_args(sys.argv[1:] if argv is None else argv)
    if args.self_test:
        return run_self_tests()

    repo_root = pathlib.Path(__file__).resolve().parent.parent
    env = dict(os.environ)
    cargo_target_dir = (
        args.target_dir.resolve()
        if args.target_dir is not None
        else pathlib.Path(
            env.get("CARGO_TARGET_DIR", str(repo_root / "target"))
        ).resolve()
    )
    output_dir = (
        args.output_dir.resolve()
        if args.output_dir is not None
        else (cargo_target_dir / "wasm-sysroot")
    )
    targets = tuple(t.strip() for t in str(args.targets).split(",") if t.strip())
    config = WasmSysrootBuildConfig(
        repo_root=repo_root,
        output_dir=output_dir,
        cargo_target_dir=cargo_target_dir,
        targets=targets,
        wasi_sdk_dir=args.wasi_sdk.resolve() if args.wasi_sdk is not None else None,
        adapters_dir=(
            args.adapters_dir.resolve() if args.adapters_dir is not None else None
        ),
        build_lto=not args.no_lto,
        locked=bool(args.locked),
        dry_run=bool(args.dry_run),
    )
    staged = build_and_stage_wasm_sysroot(config, env)
    for directory in staged:
        print(f"staged WASM sysroot: {directory}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
