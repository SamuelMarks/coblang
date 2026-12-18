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
import dataclasses
import hashlib
import os
import pathlib
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile
from collections.abc import Sequence
from unittest import mock

SDK_BINARY_STEMS: tuple[str, ...] = (
    "coblang",
    "cobc-shim",
    "cobcrun-shim",
    "gcobol-shim",
    "coblang-test",
    "coblang-bench",
)

INCLUDE_FILES: tuple[str, ...] = (
    "crates/coblang-rt-abi/include/libcob.h",
    "crates/coblang-rt-abi/include/cblproto.cpy",
    "crates/coblang-rt-abi/include/cbltypes.cpy",
    "crates/coblang-rt-abi/include/posix-errno.cpy",
)

SHARE_COPY_FILES: tuple[str, ...] = (
    "crates/coblang-fileio/copy/xfhfcd.cpy",
    "crates/coblang-fileio/copy/xfhfcd3.cpy",
)

SHARE_GDB_FILES: tuple[str, ...] = (
    "scripts/coblang_gdb.py",
    "scripts/coblang_lldb.py",
)

ROOT_DOC_FILES: tuple[str, ...] = (
    "LICENSE",
    "LICENSE-APACHE",
    "README.md",
    "ARCHITECTURE.md",
    "USAGE.md",
    "BENCHMARKS.md",
    "tests/LICENSE_MANIFEST.md",
)


@dataclasses.dataclass(frozen=True)
class ReleasePackageSpec:
    """Configuration for staging, archiving, and smoke-testing one target SDK.

    Attributes:
        repo_root: Workspace root directory.
        release_dir: Cargo `target/<target>/release` directory containing built artifacts.
        dist_dir: Output `dist/` directory where archives and `.sha256` files are written.
        tag: Release tag string (e.g. `"v0.1.0"`).
        target_triple: Rust target triple string.
        archive_format: Either `"zip"` (Windows MSVC) or `"tar.gz"` (Linux/macOS).
        run_smoke_test: Whether to unpack and execute the post-package smoke test.
        wasm_sysroot_dir: Optional `wasm-sysroot` directory containing `lib/coblang/wasm32-*` sysroots.
        wasm_ld_bin: Optional `wasm-ld` / `wasm-ld.exe` binary bundled into `bin/`.
    """

    repo_root: pathlib.Path
    release_dir: pathlib.Path
    dist_dir: pathlib.Path
    tag: str
    target_triple: str
    archive_format: str
    run_smoke_test: bool
    wasm_sysroot_dir: pathlib.Path | None = None
    wasm_ld_bin: pathlib.Path | None = None


@dataclasses.dataclass(frozen=True)
class WasmStandalonePackageSpec:
    """Configuration for packaging the 3 standalone WebAssembly release SDK archives.

    Attributes:
        repo_root: Workspace root directory.
        cargo_target_dir: Base Cargo `target/` directory holding `wasm32-*/release` builds.
        wasm_sysroot_dir: Staged `wasm-sysroot` directory from `scripts/build_wasm_sysroot.py`.
        dist_dir: Output `dist/` directory where `.tar.gz` and `.sha256` files are written.
        tag: Release tag string (e.g. `"v0.1.0"`).
        host_coblang_wasm_bin: Optional host `coblang-wasm` binary used to synthesize `.wit` and `.mjs`/`.d.ts`.
        run_smoke_test: Whether to run `wasmtime`, `wasm-tools validate`, and `node` smoke checks.
    """

    repo_root: pathlib.Path
    cargo_target_dir: pathlib.Path
    wasm_sysroot_dir: pathlib.Path
    dist_dir: pathlib.Path
    tag: str
    host_coblang_wasm_bin: pathlib.Path | None = None
    run_smoke_test: bool = False


def is_windows_target(target_triple: str) -> bool:
    """Returns `True` if `target_triple` targets Windows (`*-windows-*`).

    Args:
        target_triple: Rust target triple string.

    Returns:
        `True` for Windows targets, `False` otherwise.
    """
    return "windows" in target_triple.lower()


def sha256_file_hex(path: pathlib.Path) -> str:
    """Computes the 64-character lowercase SHA-256 hex digest of `path`.

    Args:
        path: File to hash.

    Returns:
        Hexadecimal SHA-256 digest string.
    """
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while True:
            chunk = handle.read(65536)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def write_sha256_sidecar(archive_path: pathlib.Path) -> pathlib.Path:
    """Writes `<archive_path>.sha256` in standard `shasum -a 256` two-space format.

    Args:
        archive_path: Archive file path inside `dist/`.

    Returns:
        Path to the written `.sha256` sidecar file.
    """
    digest = sha256_file_hex(archive_path)
    sidecar = archive_path.with_name(f"{archive_path.name}.sha256")
    sidecar.write_text(f"{digest}  {archive_path.name}\n", encoding="utf-8")
    return sidecar


def discover_host_wasm_ld(
    explicit: pathlib.Path | None, win_tgt: bool, env: dict[str, str]
) -> pathlib.Path | None:
    """Locates `wasm-ld` (or `wasm-ld.exe`) from `explicit`, LLVM 20 prefixes, or `PATH`.

    Args:
        explicit: Optional caller-supplied `wasm-ld` path.
        win_tgt: `True` when packaging a Windows MSVC host SDK.
        env: Process environment dictionary inspected for LLVM prefixes and `PATH`.

    Returns:
        Resolved `pathlib.Path` to `wasm-ld[.exe]`, or `None` when absent.
    """
    if explicit is not None and explicit.is_file():
        return explicit
    exe_name = "wasm-ld.exe" if win_tgt else "wasm-ld"
    candidates: list[pathlib.Path] = []
    for var in ("LLVM_SYS_201_PREFIX", "MLIR_SYS_200_PREFIX", "LLVM_SYS_231_PREFIX"):
        val = env.get(var, "").strip()
        if val:
            candidates.append(pathlib.Path(val) / "bin" / exe_name)
    for std_dir in (
        "C:/llvm-mlir-20-x64/bin",
        "C:/llvm-mlir-20-arm64/bin",
        "/opt/homebrew/opt/lld@20/bin",
        "/opt/homebrew/opt/llvm@20/bin",
        "/usr/local/opt/lld@20/bin",
        "/usr/local/opt/llvm@20/bin",
        "/usr/lib/llvm-20/bin",
    ):
        candidates.append(pathlib.Path(std_dir) / exe_name)
    for cand in candidates:
        if cand.is_file():
            return cand
    which_hit = shutil.which(exe_name, path=env.get("PATH"))
    return pathlib.Path(which_hit) if which_hit else None


def copy_common_sdk_metadata(stage_dir: pathlib.Path, repo_root: pathlib.Path) -> None:
    """Copies C headers, copybooks, and root documentation files into `stage_dir`.

    Args:
        stage_dir: Root staged SDK folder.
        repo_root: Workspace root directory.
    """
    inc_dir = stage_dir / "include"
    copy_dir = stage_dir / "share" / "coblang" / "copy"
    gdb_dir = stage_dir / "share" / "coblang" / "gdb"
    inc_dir.mkdir(parents=True, exist_ok=True)
    copy_dir.mkdir(parents=True, exist_ok=True)
    gdb_dir.mkdir(parents=True, exist_ok=True)
    for rel_inc in INCLUDE_FILES:
        src_inc = repo_root / rel_inc
        if src_inc.is_file():
            shutil.copy2(src_inc, inc_dir / src_inc.name)
    for rel_cpy in SHARE_COPY_FILES:
        src_cpy = repo_root / rel_cpy
        if src_cpy.is_file():
            shutil.copy2(src_cpy, copy_dir / src_cpy.name)
    for rel_gdb in SHARE_GDB_FILES:
        src_gdb = repo_root / rel_gdb
        if src_gdb.is_file():
            shutil.copy2(src_gdb, gdb_dir / src_gdb.name)
    for rel_doc in ROOT_DOC_FILES:
        src_doc = repo_root / rel_doc
        if src_doc.is_file():
            shutil.copy2(src_doc, stage_dir / src_doc.name)


def embed_wasm_cross_sysroots(
    stage_dir: pathlib.Path,
    wasm_sysroot_dir: pathlib.Path | None,
    wasm_ld_bin: pathlib.Path | None,
    win_tgt: bool,
) -> None:
    """Embeds `lib/coblang/wasm32-*` sysroots and `bin/wasm-ld[.exe]` into a host release SDK.

    Args:
        stage_dir: Root staged host SDK folder.
        wasm_sysroot_dir: Optional staged `wasm-sysroot` directory.
        wasm_ld_bin: Optional `wasm-ld[.exe]` binary path.
        win_tgt: Whether `stage_dir` targets Windows (`True`) or POSIX (`False`).
    """
    if wasm_sysroot_dir is not None:
        src_coblang_lib = wasm_sysroot_dir / "lib" / "coblang"
        if src_coblang_lib.is_dir():
            dst_coblang_lib = stage_dir / "lib" / "coblang"
            dst_coblang_lib.mkdir(parents=True, exist_ok=True)
            for triple in (
                "wasm32-wasip1",
                "wasm32-wasip1-threads",
                "wasm32-wasip2",
                "wasm32-unknown-unknown",
                "wasm64-unknown-unknown",
            ):
                src_t = src_coblang_lib / triple
                if src_t.is_dir():
                    dst_t = dst_coblang_lib / triple
                    if dst_t.exists():
                        shutil.rmtree(dst_t)
                    shutil.copytree(src_t, dst_t)

    if wasm_ld_bin is not None and wasm_ld_bin.is_file():
        ld_name = "wasm-ld.exe" if win_tgt else "wasm-ld"
        dst_ld = stage_dir / "bin" / ld_name
        shutil.copy2(wasm_ld_bin, dst_ld)
        if not win_tgt:
            dst_ld.chmod(
                dst_ld.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH
            )


def stage_sdk_directory(spec: ReleasePackageSpec) -> pathlib.Path:
    """Populates `dist/coblang-<tag>-<target>/` with binaries, runtime libs, headers, copybooks, and docs.

    Args:
        spec: Release packaging specification.

    Returns:
        Path to the staged SDK directory.

    Raises:
        FileNotFoundError: If a required binary or runtime library is missing.
    """
    pkg_name = f"coblang-{spec.tag}-{spec.target_triple}"
    stage_dir = spec.dist_dir / pkg_name
    if stage_dir.exists():
        shutil.rmtree(stage_dir)

    bin_dir = stage_dir / "bin"
    lib_dir = stage_dir / "lib"
    inc_dir = stage_dir / "include"
    copy_dir = stage_dir / "share" / "coblang" / "copy"
    for directory in (bin_dir, lib_dir, inc_dir, copy_dir):
        directory.mkdir(parents=True, exist_ok=True)

    win_tgt = is_windows_target(spec.target_triple)
    exe_ext = ".exe" if win_tgt else ""

    for stem in SDK_BINARY_STEMS:
        src_bin = spec.release_dir / f"{stem}{exe_ext}"
        if not src_bin.is_file():
            raise FileNotFoundError(f"missing release binary: {src_bin}")
        dst_bin = bin_dir / src_bin.name
        shutil.copy2(src_bin, dst_bin)
        if not win_tgt:
            dst_bin.chmod(
                dst_bin.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH
            )

    if win_tgt:
        rt_dll = spec.release_dir / "coblang_rt.dll"
        if not rt_dll.is_file():
            raise FileNotFoundError(f"missing Windows runtime DLL: {rt_dll}")
        shutil.copy2(rt_dll, bin_dir / "coblang_rt.dll")

        copied_libs = 0
        for lib_name in ("coblang_rt.dll.lib", "coblang_rt.lib"):
            cand_lib = spec.release_dir / lib_name
            if cand_lib.is_file():
                shutil.copy2(cand_lib, lib_dir / lib_name)
                copied_libs += 1
        if copied_libs == 0:
            raise FileNotFoundError(
                f"missing coblang_rt import/static .lib in {spec.release_dir}"
            )
    else:
        unix_libs = sorted(spec.release_dir.glob("libcoblang_rt.*"))
        copied_unix = 0
        for rt_file in unix_libs:
            if rt_file.is_file() and rt_file.suffix in (".so", ".dylib", ".a"):
                shutil.copy2(rt_file, lib_dir / rt_file.name)
                copied_unix += 1
        if copied_unix == 0:
            raise FileNotFoundError(
                f"missing libcoblang_rt.{{so,dylib,a}} in {spec.release_dir}"
            )

    opt_wasm_cli = spec.release_dir / f"coblang-wasm{exe_ext}"
    if opt_wasm_cli.is_file():
        dst_wcli = bin_dir / opt_wasm_cli.name
        shutil.copy2(opt_wasm_cli, dst_wcli)
        if not win_tgt:
            dst_wcli.chmod(
                dst_wcli.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH
            )

    copy_common_sdk_metadata(stage_dir, spec.repo_root)
    embed_wasm_cross_sysroots(
        stage_dir, spec.wasm_sysroot_dir, spec.wasm_ld_bin, win_tgt
    )

    return stage_dir


def create_sdk_archive(stage_dir: pathlib.Path, archive_format: str) -> pathlib.Path:
    """Packages `stage_dir` into `<stage_dir>.zip` or `<stage_dir>.tar.gz` plus `.sha256`.

    Args:
        stage_dir: Populated `dist/coblang-<tag>-<target>` directory.
        archive_format: Either `"zip"` or `"tar.gz"`.

    Returns:
        Path to the created archive file.

    Raises:
        ValueError: If `archive_format` is not `"zip"` or `"tar.gz"`.
    """
    pkg_name = stage_dir.name
    dist_dir = stage_dir.parent
    if archive_format == "zip":
        archive_path = dist_dir / f"{pkg_name}.zip"
        with zipfile.ZipFile(
            archive_path, mode="w", compression=zipfile.ZIP_DEFLATED, compresslevel=9
        ) as zf:
            for item in sorted(stage_dir.rglob("*")):
                if item.is_file():
                    arcname = item.relative_to(dist_dir).as_posix()
                    zf.write(item, arcname=arcname)
    elif archive_format == "tar.gz":
        archive_path = dist_dir / f"{pkg_name}.tar.gz"
        with tarfile.open(archive_path, mode="w:gz") as tf:
            tf.add(stage_dir, arcname=pkg_name)
    else:
        raise ValueError(f"unsupported archive format: {archive_format}")

    write_sha256_sidecar(archive_path)
    return archive_path


def create_windows_pdb_archive(spec: ReleasePackageSpec) -> pathlib.Path:
    """Bundles CodeView `.pdb` symbol files into `coblang-<tag>-<target>-pdb.zip` + `.sha256`.

    Args:
        spec: Windows MSVC `ReleasePackageSpec`.

    Returns:
        Path to the generated `-pdb.zip` archive.

    Raises:
        FileNotFoundError: If no `.pdb` symbol files are found in `spec.release_dir`.
    """
    pdb_pkg_name = f"coblang-{spec.tag}-{spec.target_triple}-pdb"
    pdb_zip_path = spec.dist_dir / f"{pdb_pkg_name}.zip"
    pdb_files = [
        p
        for p in sorted(spec.release_dir.glob("*.pdb"))
        if p.is_file() and p.name.startswith(("coblang", "cobc", "gcobol"))
    ]
    if not pdb_files:
        deps_pdbs = [
            p
            for p in sorted((spec.release_dir / "deps").glob("*.pdb"))
            if p.is_file() and p.name.startswith(("coblang", "cobc", "gcobol"))
        ]
        pdb_files = deps_pdbs
    if not pdb_files:
        raise FileNotFoundError(
            f"no CodeView .pdb symbol files found in {spec.release_dir}"
        )

    with zipfile.ZipFile(
        pdb_zip_path, mode="w", compression=zipfile.ZIP_DEFLATED, compresslevel=9
    ) as zf:
        for pdb in pdb_files:
            zf.write(pdb, arcname=f"{pdb_pkg_name}/{pdb.name}")

    write_sha256_sidecar(pdb_zip_path)
    return pdb_zip_path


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


def extract_tar_safely(
    tf: tarfile.TarFile,
    dest: pathlib.Path,
    *,
    has_data_filter: bool = hasattr(tarfile, "data_filter"),
) -> None:
    """Extracts `tf` into `dest`, using `filter='data'` when supported by the Python runtime.

    Args:
        tf: Open `tarfile.TarFile` reader.
        dest: Destination extraction directory.
        has_data_filter: Whether `tarfile.data_filter` (PEP 706) is available.
    """
    if has_data_filter:
        tf.extractall(dest, filter="data")
    else:
        tf.extractall(dest)


def run_post_package_smoke_test(
    archive_path: pathlib.Path,
    target_triple: str,
) -> None:
    """Unpacks `archive_path` in an isolated temp directory and verifies compiler & runtime execution.

    Tests:
    1. `coblang --version`
    2. `coblang -x -free -O3 hello.cob -o hello(.exe)` + standalone execution (`HELLO_SMOKE_OK`)
    3. `coblang -m -free -O2 submod.cob` + `cobcrun-shim SUBMOD` dynamic module execution (`SUBMOD_SMOKE_OK`)
    4. `coblang -x -free -g hello.cob -o hello_dbg(.exe)` verifying `.pdb` on Windows or debug build on Unix

    Args:
        archive_path: Built `.zip` or `.tar.gz` SDK archive.
        target_triple: Rust target triple string.

    Raises:
        RuntimeError: If any smoke check fails.
    """
    win_tgt = is_windows_target(target_triple)
    exe_ext = ".exe" if win_tgt else ""

    with tempfile.TemporaryDirectory(prefix="coblang_sdk_smoke_") as tmp_str:
        tmp_dir = pathlib.Path(tmp_str)
        unpack_dir = tmp_dir / "unpacked"
        unpack_dir.mkdir(parents=True, exist_ok=True)
        if archive_path.name.endswith(".zip"):
            with zipfile.ZipFile(archive_path, "r") as zf:
                zf.extractall(unpack_dir)
        else:
            with tarfile.open(archive_path, "r:gz") as tf:
                extract_tar_safely(tf, unpack_dir)

        roots = [p for p in unpack_dir.iterdir() if p.is_dir()]
        if len(roots) != 1:
            raise RuntimeError(f"expected 1 root folder in {archive_path}, got {roots}")
        sdk_root = roots[0]
        sdk_bin = sdk_root / "bin"
        sdk_lib = sdk_root / "lib"
        coblang_bin = sdk_bin / f"coblang{exe_ext}"
        cobcrun_bin = sdk_bin / f"cobcrun-shim{exe_ext}"

        work_dir = tmp_dir / "work"
        work_dir.mkdir(parents=True, exist_ok=True)

        env = dict(os.environ)
        prioritize_windows_msvc_path(env)
        env["PATH"] = f"{sdk_bin}{os.pathsep}{env.get('PATH', '')}"
        env["COBLANG_RT_LIB_DIR"] = str(sdk_lib)
        if win_tgt:
            # Copy coblang_rt.dll.lib next to coblang_rt.dll or keep COBLANG_RT_LIB_DIR=sdk_lib while sdk_bin is on PATH.
            env["COBLANG_RT_LIB_DIR"] = str(sdk_lib)
        else:
            env["LD_LIBRARY_PATH"] = (
                f"{sdk_lib}{os.pathsep}{env.get('LD_LIBRARY_PATH', '')}".rstrip(
                    os.pathsep
                )
            )
            env["DYLD_LIBRARY_PATH"] = (
                f"{sdk_lib}{os.pathsep}{env.get('DYLD_LIBRARY_PATH', '')}".rstrip(
                    os.pathsep
                )
            )

        ver_proc = subprocess.run(
            [str(coblang_bin), "--version"],
            cwd=work_dir,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if ver_proc.returncode != 0 or "coblang" not in ver_proc.stdout.lower():
            raise RuntimeError(
                f"smoke test `--version` failed ({ver_proc.returncode}): {ver_proc.stderr}"
            )

        hello_cob = work_dir / "hello.cob"
        hello_cob.write_text(
            "IDENTIFICATION DIVISION.\n"
            "PROGRAM-ID. HELLO.\n"
            "PROCEDURE DIVISION.\n"
            '    DISPLAY "HELLO_SMOKE_OK".\n'
            "    STOP RUN.\n",
            encoding="utf-8",
        )
        hello_exe = work_dir / f"hello{exe_ext}"
        c1 = subprocess.run(
            [
                str(coblang_bin),
                "-x",
                "-free",
                "-O3",
                str(hello_cob),
                "-o",
                str(hello_exe),
            ],
            cwd=work_dir,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if c1.returncode != 0:
            raise RuntimeError(
                f"smoke test `-x -O3` compile failed: {c1.stdout} {c1.stderr}"
            )

        r1 = subprocess.run(
            [str(hello_exe)],
            cwd=work_dir,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if r1.returncode != 0 or r1.stdout.strip() != "HELLO_SMOKE_OK":
            raise RuntimeError(
                f"smoke test `hello` run failed ({r1.returncode}): stdout={r1.stdout!r} stderr={r1.stderr!r}"
            )

        submod_cob = work_dir / "SUBMOD.cob"
        submod_cob.write_text(
            "IDENTIFICATION DIVISION.\n"
            "PROGRAM-ID. SUBMOD.\n"
            "PROCEDURE DIVISION.\n"
            '    DISPLAY "SUBMOD_SMOKE_OK".\n'
            "    GOBACK.\n",
            encoding="utf-8",
        )
        c2 = subprocess.run(
            [str(coblang_bin), "-m", "-free", "-O2", str(submod_cob)],
            cwd=work_dir,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if c2.returncode != 0:
            raise RuntimeError(
                f"smoke test `-m -O2` compile failed: {c2.stdout} {c2.stderr}"
            )

        mod_env = dict(env)
        mod_env["COB_LIBRARY_PATH"] = str(work_dir)
        r2 = subprocess.run(
            [str(cobcrun_bin), "SUBMOD"],
            cwd=work_dir,
            env=mod_env,
            capture_output=True,
            text=True,
            check=False,
        )
        if r2.returncode != 0 or r2.stdout.strip() != "SUBMOD_SMOKE_OK":
            raise RuntimeError(
                f"smoke test `cobcrun-shim SUBMOD` failed ({r2.returncode}): stdout={r2.stdout!r} stderr={r2.stderr!r}"
            )

        hello_dbg = work_dir / f"hello_dbg{exe_ext}"
        c3 = subprocess.run(
            [
                str(coblang_bin),
                "-x",
                "-free",
                "-g",
                str(hello_cob),
                "-o",
                str(hello_dbg),
            ],
            cwd=work_dir,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if c3.returncode != 0 or not hello_dbg.is_file():
            raise RuntimeError(
                f"smoke test `-x -g` compile failed: {c3.stdout} {c3.stderr}"
            )
        if win_tgt and not (work_dir / "hello_dbg.pdb").is_file():
            raise RuntimeError(
                "smoke test `-x -g` on Windows did not emit `hello_dbg.pdb`"
            )

        bundled_wasip1 = sdk_lib / "coblang" / "wasm32-wasip1" / "libcoblang_rt.a"
        if bundled_wasip1.is_file():
            run_embedded_wasm_cross_smoke_test(coblang_bin, hello_cob, work_dir, env)

    print(f"==> Post-package release smoke test PASSED for {archive_path.name}!")


def find_optional_tool(tool_name: str, env: dict[str, str]) -> pathlib.Path | None:
    """Locates `tool_name` (`wasmtime`, `wasm-opt`, `wasm-tools`, `node`) on `PATH` or cache dirs.

    Args:
        tool_name: Base executable stem without `.exe`.
        env: Process environment dictionary.

    Returns:
        Resolved executable `pathlib.Path`, or `None` if not installed.
    """
    env_keys = {
        "wasmtime": "COBLANG_WASMTIME",
        "wasm-opt": "COBLANG_WASM_OPT",
        "wasm-tools": "COBLANG_WASM_TOOLS",
    }
    ov_key = env_keys.get(tool_name)
    if ov_key and env.get(ov_key, "").strip():
        cand = pathlib.Path(env[ov_key].strip())
        if cand.is_file():
            return cand
    exe = f"{tool_name}.exe" if os.name == "nt" else tool_name
    for extra in (
        pathlib.Path(".wasm-cache/bin") / exe,
        pathlib.Path("target/wasm-cache/bin") / exe,
        pathlib.Path.home() / ".wasmtime" / "bin" / exe,
    ):
        if extra.is_file():
            return extra
    hit = shutil.which(exe, path=env.get("PATH"))
    return pathlib.Path(hit) if hit else None


def run_embedded_wasm_cross_smoke_test(
    coblang_bin: pathlib.Path,
    hello_cob: pathlib.Path,
    work_dir: pathlib.Path,
    env: dict[str, str],
) -> None:
    """Verifies cross-compiling `hello.cob` to `wasm32-wasip1` (`-O3 -flto=thin`) from an unpacked host SDK.

    Args:
        coblang_bin: Unpacked `bin/coblang[.exe]` executable.
        hello_cob: Scratch `hello.cob` source file.
        work_dir: Isolated temporary working directory.
        env: Isolated subprocess environment.

    Raises:
        RuntimeError: If cross-compilation, `\0asm` validation, or `wasmtime` execution fails.
    """
    hello_wasm = work_dir / "hello.wasm"
    cw = subprocess.run(
        [
            str(coblang_bin),
            "-x",
            "-free",
            "--target=wasm32-wasip1",
            "-O3",
            "-flto=thin",
            "-fno-wasm-opt",
            str(hello_cob),
            "-o",
            str(hello_wasm),
        ],
        cwd=work_dir,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    if cw.returncode != 0 or not hello_wasm.is_file():
        raise RuntimeError(
            f"embedded WASM cross-compile failed ({cw.returncode}): {cw.stdout} {cw.stderr}"
        )
    if hello_wasm.read_bytes()[:8] != b"\x00asm\x01\x00\x00\x00":
        raise RuntimeError(f"invalid WASM magic header in {hello_wasm}")

    wasmtime_bin = find_optional_tool("wasmtime", env)
    if wasmtime_bin is not None:
        rw = subprocess.run(
            [
                str(wasmtime_bin),
                "run",
                "-W",
                "tail-call=y",
                "-W",
                "simd=y",
                "-W",
                "relaxed-simd=y",
                str(hello_wasm),
            ],
            cwd=work_dir,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if rw.returncode != 0 or rw.stdout.strip() != "HELLO_SMOKE_OK":
            raise RuntimeError(
                f"embedded WASM `wasmtime` execution failed ({rw.returncode}): {rw.stdout!r} {rw.stderr!r}"
            )


def maybe_optimize_wasm_file(
    wasm_path: pathlib.Path, opt_flag: str, env: dict[str, str]
) -> None:
    """Runs `wasm-opt <opt_flag> --converge` in-place on `wasm_path` when `wasm-opt` is available.

    Args:
        wasm_path: Core `.wasm` binary path to optimize in place.
        opt_flag: Optimization level flag (`"-O3"` or `"-Oz"`).
        env: Process environment dictionary.
    """
    wasm_opt = find_optional_tool("wasm-opt", env)
    if wasm_opt is None:
        return
    subprocess.run(
        [
            str(wasm_opt),
            opt_flag,
            "--converge",
            "--enable-simd",
            "--enable-relaxed-simd",
            "--enable-bulk-memory",
            "--enable-sign-ext",
            "--enable-mutable-globals",
            "--enable-nontrapping-float-to-int",
            "--enable-multivalue",
            "--enable-tail-call",
            "--enable-reference-types",
            "--strip-debug",
            str(wasm_path),
            "-o",
            str(wasm_path),
        ],
        env=env,
        check=True,
    )


DEFAULT_SDK_WIT_TEXT: str = (
    "package coblang:sdk@0.1.0;\n\n"
    "world coblang-runtime {\n"
    "  export check-source: func(source: string) -> s32;\n"
    "}\n"
)

NODE_BROWSER_SDK_VERIFY_MJS: str = (
    'import fs from "node:fs";\n'
    'import path from "node:path";\n'
    'import { fileURLToPath } from "node:url";\n'
    'import { MemoryVfs, instantiateCoblangModule } from "../coblang.mjs";\n\n'
    "const here = path.dirname(fileURLToPath(import.meta.url));\n"
    'const wasmBytes = fs.readFileSync(path.join(here, "../wasm/coblang_rt.wasm"));\n'
    "const vfs = new MemoryVfs();\n"
    'vfs.mountFile("/input.txt", new TextEncoder().encode("COBLANG_WASM_SDK_OK"));\n'
    "const inst = await instantiateCoblangModule(wasmBytes, { vfs });\n"
    'const readBack = new TextDecoder().decode(inst.readFile("/input.txt"));\n'
    'if (readBack !== "COBLANG_WASM_SDK_OK" || inst.getScreenSnapshot().length === 0) {\n'
    '  throw new Error("MemoryVfs / screen snapshot verification failed");\n'
    "}\n"
    'console.log("NODE_WASM_SDK_OK");\n'
)


def package_standalone_wasm_sdks(
    spec: WasmStandalonePackageSpec, env: dict[str, str]
) -> list[pathlib.Path]:
    """Packages the 3 standalone WebAssembly release SDK archives (`wasip1`, `wasip2`, `unknown-unknown`).

    Args:
        spec: Validated `WasmStandalonePackageSpec`.
        env: Process environment dictionary.

    Returns:
        Ordered list of the 3 created `.tar.gz` archive paths.

    Raises:
        FileNotFoundError: If required `.wasm` or `libcoblang_rt.a` artifacts are missing.
        RuntimeError: If `wasm-tools` componentization or `--smoke-test` verification fails.
    """
    spec.dist_dir.mkdir(parents=True, exist_ok=True)
    archives: list[pathlib.Path] = []

    # 1. wasm32-wasip1 standalone WASI Preview 1 SDK
    p1_stage = spec.dist_dir / f"coblang-{spec.tag}-wasm32-wasip1"
    if p1_stage.exists():
        shutil.rmtree(p1_stage)
    (p1_stage / "bin").mkdir(parents=True)
    (p1_stage / "lib").mkdir(parents=True)
    wasip1_cli = (
        spec.cargo_target_dir / "wasm32-wasip1" / "release" / "coblang-wasm.wasm"
    )
    if not wasip1_cli.is_file():
        raise FileNotFoundError(f"missing wasm32-wasip1 binary: {wasip1_cli}")
    shutil.copy2(wasip1_cli, p1_stage / "bin" / "coblang-wasm.wasm")
    maybe_optimize_wasm_file(p1_stage / "bin" / "coblang-wasm.wasm", "-O3", env)
    p1_sys = spec.wasm_sysroot_dir / "lib" / "coblang" / "wasm32-wasip1"
    for fname in ("libcoblang_rt.a", "libcoblang_rt_lto.a", "coblang_rt.wasm"):
        src = p1_sys / fname
        if src.is_file():
            shutil.copy2(src, p1_stage / "lib" / fname)
    if not (p1_stage / "lib" / "libcoblang_rt.a").is_file():
        raise FileNotFoundError(f"missing libcoblang_rt.a in {p1_sys}")
    copy_common_sdk_metadata(p1_stage, spec.repo_root)
    p1_tgz = create_sdk_archive(p1_stage, "tar.gz")
    archives.append(p1_tgz)

    # 2. wasm32-wasip2 WASI Preview 2 Component Model SDK
    p2_stage = spec.dist_dir / f"coblang-{spec.tag}-wasm32-wasip2"
    if p2_stage.exists():
        shutil.rmtree(p2_stage)
    for sub in ("bin", "lib", "wit", "adapters"):
        (p2_stage / sub).mkdir(parents=True)
    p2_sys = spec.wasm_sysroot_dir / "lib" / "coblang" / "wasm32-wasip2"
    for fname in ("libcoblang_rt.a", "libcoblang_rt_lto.a"):
        src = p2_sys / fname
        if src.is_file():
            shutil.copy2(src, p2_stage / "lib" / fname)
    if not (p2_stage / "lib" / "libcoblang_rt.a").is_file():
        raise FileNotFoundError(f"missing libcoblang_rt.a in {p2_sys}")
    adapters_src = p2_sys / "adapters"
    if adapters_src.is_dir():
        for ad in sorted(adapters_src.glob("*.wasm")):
            shutil.copy2(ad, p2_stage / "adapters" / ad.name)
    (p2_stage / "wit" / "coblang.wit").write_text(
        DEFAULT_SDK_WIT_TEXT, encoding="utf-8"
    )
    comp_dst = p2_stage / "bin" / "coblang-wasm.component.wasm"
    wasm_tools = find_optional_tool("wasm-tools", env)
    cmd_adapter = p2_stage / "adapters" / "wasi_snapshot_preview1.command.wasm"
    if wasm_tools is not None and cmd_adapter.is_file():
        subprocess.run(
            [
                str(wasm_tools),
                "component",
                "new",
                str(p1_stage / "bin" / "coblang-wasm.wasm"),
                "--adapt",
                f"wasi_snapshot_preview1={cmd_adapter}",
                "-o",
                str(comp_dst),
            ],
            env=env,
            check=True,
        )
    else:
        shutil.copy2(p1_stage / "bin" / "coblang-wasm.wasm", comp_dst)
    copy_common_sdk_metadata(p2_stage, spec.repo_root)
    p2_tgz = create_sdk_archive(p2_stage, "tar.gz")
    archives.append(p2_tgz)

    # 3. wasm32-unknown-unknown Browser / Edge ESM + TypeScript SDK
    u_stage = spec.dist_dir / f"coblang-{spec.tag}-wasm32-unknown-unknown"
    if u_stage.exists():
        shutil.rmtree(u_stage)
    for sub in ("wasm", "lib", "examples"):
        (u_stage / sub).mkdir(parents=True)
    u_sys = spec.wasm_sysroot_dir / "lib" / "coblang" / "wasm32-unknown-unknown"
    for fname in ("libcoblang_rt.a", "libcoblang_rt_lto.a"):
        src = u_sys / fname
        if src.is_file():
            shutil.copy2(src, u_stage / "lib" / fname)
    rt_wasm_src = u_sys / "coblang_rt.wasm"
    if not rt_wasm_src.is_file():
        rt_wasm_src = (
            spec.cargo_target_dir
            / "wasm32-unknown-unknown"
            / "release"
            / "coblang_rt.wasm"
        )
    if not rt_wasm_src.is_file():
        raise FileNotFoundError(f"missing freestanding coblang_rt.wasm: {rt_wasm_src}")
    shutil.copy2(rt_wasm_src, u_stage / "wasm" / "coblang_rt.wasm")
    u_lib_wasm = (
        spec.cargo_target_dir
        / "wasm32-unknown-unknown"
        / "release"
        / "coblang_wasm.wasm"
    )
    shutil.copy2(
        u_lib_wasm if u_lib_wasm.is_file() else rt_wasm_src,
        u_stage / "wasm" / "coblang_wasm.wasm",
    )
    for wf in sorted((u_stage / "wasm").glob("*.wasm")):
        maybe_optimize_wasm_file(wf, "-Oz", env)
    stage_browser_js_ts_glue(u_stage, spec, env)
    (u_stage / "examples" / "verify_node.mjs").write_text(
        NODE_BROWSER_SDK_VERIFY_MJS, encoding="utf-8"
    )
    copy_common_sdk_metadata(u_stage, spec.repo_root)
    u_tgz = create_sdk_archive(u_stage, "tar.gz")
    archives.append(u_tgz)

    if spec.run_smoke_test:
        smoke_test_standalone_wasm_archives(p1_stage, p2_stage, u_stage, env)

    return archives


def stage_browser_js_ts_glue(
    u_stage: pathlib.Path, spec: WasmStandalonePackageSpec, env: dict[str, str]
) -> None:
    """Emits `coblang.mjs` and `coblang.d.ts` into `u_stage` via `coblang-wasm` or bundled templates.

    Args:
        u_stage: Staged `coblang-<tag>-wasm32-unknown-unknown` directory.
        spec: Standalone WASM packaging specification.
        env: Process environment dictionary.
    """
    sample_cob = (
        spec.repo_root / "benchmarks" / "suite" / "bench_01_comp5_scalar_loop.cob"
    )
    if (
        spec.host_coblang_wasm_bin is not None
        and spec.host_coblang_wasm_bin.is_file()
        and sample_cob.is_file()
    ):
        proc = subprocess.run(
            [
                str(spec.host_coblang_wasm_bin),
                "emit-js-glue",
                str(sample_cob),
                "--out-dir",
                str(u_stage),
                "--stem",
                "coblang",
            ],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode == 0 and (u_stage / "coblang.mjs").is_file():
            return

    preamble = (
        spec.repo_root
        / "crates"
        / "coblang-wasm"
        / "src"
        / "js_runtime_preamble.mjs.txt"
    ).read_text(encoding="utf-8")
    body = (
        spec.repo_root
        / "crates"
        / "coblang-wasm"
        / "src"
        / "js_instantiate_body.mjs.txt"
    ).read_text(encoding="utf-8")
    mjs = (
        f"{preamble}\n"
        f"{body}\n"
        "  };\n"
        "  for (const [p, b] of vfs.entries()) api.mountFile(p, b);\n"
        "  return api;\n"
        "}\n"
    )
    dts = (
        "export declare class MemoryVfs {\n"
        "  mountFile(path: string, data: Uint8Array | string): void;\n"
        "  readFile(path: string): Uint8Array | null;\n"
        "  unlinkFile(path: string): boolean;\n"
        "  reset(): void;\n"
        "}\n"
        "export interface CoblangWasmInstance {\n"
        "  mountFile(path: string, data: Uint8Array | string): void;\n"
        "  readFile(path: string): Uint8Array | null;\n"
        "  getScreenSnapshot(): string;\n"
        "  takeStdout(): string;\n"
        "  takeStderr(): string;\n"
        "  runMain(): number;\n"
        "}\n"
        "export declare function instantiateCoblangModule(\n"
        "  wasmSource: BufferSource | WebAssembly.Module | Response | PromiseLike<Response>,\n"
        "  options?: { vfs?: MemoryVfs; args?: readonly string[]; env?: Readonly<Record<string, string>> }\n"
        "): Promise<CoblangWasmInstance>;\n"
    )
    (u_stage / "coblang.mjs").write_text(mjs, encoding="utf-8")
    (u_stage / "coblang.d.ts").write_text(dts, encoding="utf-8")


def smoke_test_standalone_wasm_archives(
    p1_stage: pathlib.Path,
    p2_stage: pathlib.Path,
    u_stage: pathlib.Path,
    env: dict[str, str],
) -> None:
    """Runs `wasmtime`, `wasm-tools validate`, and `node` smoke checks on standalone WASM SDKs.

    Args:
        p1_stage: Staged `wasm32-wasip1` directory.
        p2_stage: Staged `wasm32-wasip2` directory.
        u_stage: Staged `wasm32-unknown-unknown` directory.
        env: Process environment dictionary.

    Raises:
        RuntimeError: If any active runtime smoke test fails.
    """
    wasmtime_bin = find_optional_tool("wasmtime", env)
    wasm_tools = find_optional_tool("wasm-tools", env)
    node_bin = find_optional_tool("node", env)

    if wasmtime_bin is not None:
        r_p1 = subprocess.run(
            [
                str(wasmtime_bin),
                "run",
                "--dir=.",
                str(p1_stage / "bin" / "coblang-wasm.wasm"),
                "--help",
            ],
            cwd=p1_stage,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if r_p1.returncode != 0:
            raise RuntimeError(f"wasip1 standalone smoke failed: {r_p1.stderr}")

    comp_wasm = p2_stage / "bin" / "coblang-wasm.component.wasm"
    if wasm_tools is not None:
        v_p2 = subprocess.run(
            [str(wasm_tools), "validate", str(comp_wasm)],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if v_p2.returncode != 0:
            raise RuntimeError(f"wasip2 `wasm-tools validate` failed: {v_p2.stderr}")

    if node_bin is not None:
        r_node = subprocess.run(
            [str(node_bin), str(u_stage / "examples" / "verify_node.mjs")],
            cwd=u_stage,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if r_node.returncode != 0 or "NODE_WASM_SDK_OK" not in r_node.stdout:
            raise RuntimeError(
                f"unknown-unknown Node.js smoke failed ({r_node.returncode}): {r_node.stdout} {r_node.stderr}"
            )


class PackageReleaseSdkSelfTest(unittest.TestCase):
    """Branch-complete self-test suite for `package_release_sdk.py`."""

    def _populate_fake_releases(
        self, tmp: pathlib.Path
    ) -> tuple[pathlib.Path, pathlib.Path, pathlib.Path]:
        """Creates synthetic `win_rel`, `unix_rel`, and `dist` trees under `tmp`.

        Args:
            tmp: Temporary sandbox directory.

        Returns:
            Tuple `(win_rel, unix_rel, dist_dir)`.
        """
        win_rel = tmp / "win_rel"
        unix_rel = tmp / "unix_rel"
        dist_dir = tmp / "dist"
        win_rel.mkdir(parents=True, exist_ok=True)
        unix_rel.mkdir(parents=True, exist_ok=True)
        dist_dir.mkdir(parents=True, exist_ok=True)
        for stem in SDK_BINARY_STEMS:
            (win_rel / f"{stem}.exe").write_bytes(b"MZ")
            (win_rel / f"{stem.replace('-', '_')}.pdb").write_bytes(b"PDB")
            (unix_rel / stem).write_bytes(b"\x7fELF")
        (win_rel / "coblang_rt.dll").write_bytes(b"MZ")
        (win_rel / "coblang_rt.dll.lib").write_bytes(b"IMPLIB")
        (win_rel / "coblang_rt.lib").write_bytes(b"STATICLIB")
        (win_rel / "coblang_rt.pdb").write_bytes(b"RTPDB")
        (win_rel / "unrelated.pdb").write_bytes(b"OTHER")
        (unix_rel / "libcoblang_rt.so").write_bytes(b"\x7fELF")
        (unix_rel / "libcoblang_rt.a").write_bytes(b"!<arch>\n")
        (unix_rel / "libcoblang_rt.txt").write_bytes(b"IGNORE")
        return win_rel, unix_rel, dist_dir

    def test_discovery_and_path_helpers(self) -> None:
        """Covers `discover_host_wasm_ld`, `prioritize_windows_msvc_path`, and `find_optional_tool`."""
        noop_env = {"PATH": "/usr/bin:/bin"}
        prioritize_windows_msvc_path(noop_env, sep=":", is_windows=False)
        self.assertEqual(noop_env["PATH"], "/usr/bin:/bin")

        w_env = {
            "PATH": (
                r"C:\Program Files\Git\usr\bin;;"
                r"C:\Windows\System32;"
                r"C:\VS\VC\Tools\MSVC\14.52\bin\HostX64\x64"
            )
        }
        prioritize_windows_msvc_path(w_env, sep=";", is_windows=True)
        self.assertTrue(w_env["PATH"].startswith(r"C:\VS\VC\Tools\MSVC"))

        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            explicit_ld = tmp / "wasm-ld"
            explicit_ld.write_bytes(b"LD")
            self.assertEqual(discover_host_wasm_ld(explicit_ld, False, {}), explicit_ld)

            llvm_prefix = tmp / "llvm20"
            (llvm_prefix / "bin").mkdir(parents=True)
            pref_ld = llvm_prefix / "bin" / "wasm-ld.exe"
            pref_ld.write_bytes(b"MZ")
            self.assertEqual(
                discover_host_wasm_ld(
                    tmp / "missing",
                    True,
                    {"LLVM_SYS_201_PREFIX": str(llvm_prefix), "PATH": ""},
                ),
                pref_ld,
            )

            with (
                mock.patch.object(pathlib.Path, "is_file", return_value=False),
                mock.patch("shutil.which", return_value=None),
            ):
                self.assertIsNone(discover_host_wasm_ld(None, False, {"PATH": ""}))
            with (
                mock.patch.object(pathlib.Path, "is_file", return_value=False),
                mock.patch("shutil.which", return_value="/mock/wasm-ld"),
            ):
                self.assertEqual(
                    discover_host_wasm_ld(None, False, {"PATH": "/mock"}),
                    pathlib.Path("/mock/wasm-ld"),
                )

            ov_wt = tmp / "custom-wasmtime"
            ov_wt.write_bytes(b"WT")
            self.assertEqual(
                find_optional_tool("wasmtime", {"COBLANG_WASMTIME": str(ov_wt)}),
                ov_wt,
            )
            with mock.patch.object(pathlib.Path, "home", return_value=tmp):
                self.assertIsNone(
                    find_optional_tool(
                        "wasmtime",
                        {"COBLANG_WASMTIME": str(tmp / "nope"), "PATH": ""},
                    )
                )
            mock_tf = mock.MagicMock()
            extract_tar_safely(mock_tf, tmp, has_data_filter=True)
            mock_tf.extractall.assert_called_once_with(tmp, filter="data")
            mock_tf2 = mock.MagicMock()
            extract_tar_safely(mock_tf2, tmp, has_data_filter=False)
            mock_tf2.extractall.assert_called_once_with(tmp)
            cache_tool = (
                tmp
                / ".wasm-cache"
                / "bin"
                / ("node.exe" if os.name == "nt" else "node")
            )
            cache_tool.parent.mkdir(parents=True)
            cache_tool.write_bytes(b"NODE")
            saved_cwd = pathlib.Path.cwd()
            os.chdir(tmp)
            try:
                self.assertIsNotNone(find_optional_tool("node", {"PATH": ""}))
            finally:
                os.chdir(saved_cwd)

    def test_staging_archiving_and_error_branches(self) -> None:
        """Covers `stage_sdk_directory`, `create_sdk_archive`, `create_windows_pdb_archive`, and all errors."""
        repo_root = pathlib.Path(__file__).resolve().parent.parent.parent
        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            win_rel, unix_rel, dist_dir = self._populate_fake_releases(tmp)

            # Empty repo metadata branch coverage
            copy_common_sdk_metadata(tmp / "empty_stage", tmp / "empty_repo")
            # `embed_wasm_cross_sysroots` when `lib/coblang` does not exist
            embed_wasm_cross_sysroots(tmp / "empty_stage", tmp / "no_wsys", None, True)

            # Optional `coblang-wasm` binary on both Windows and Unix + re-staging existing dir
            (win_rel / "coblang-wasm.exe").write_bytes(b"MZ")
            (unix_rel / "coblang-wasm").write_bytes(b"\x7fELF")
            fake_wld_win = tmp / "wasm-ld.exe"
            fake_wld_win.write_bytes(b"MZ")
            fake_wsys = tmp / "wsys"
            (fake_wsys / "lib" / "coblang" / "wasm32-wasip1").mkdir(parents=True)
            (
                fake_wsys / "lib" / "coblang" / "wasm32-wasip1" / "libcoblang_rt.a"
            ).write_bytes(b"!<arch>\n")

            win_spec = ReleasePackageSpec(
                repo_root=repo_root,
                release_dir=win_rel,
                dist_dir=dist_dir,
                tag="v0.0.2-test",
                target_triple="x86_64-pc-windows-msvc",
                archive_format="zip",
                run_smoke_test=False,
                wasm_sysroot_dir=fake_wsys,
                wasm_ld_bin=fake_wld_win,
            )
            win_stage = stage_sdk_directory(win_spec)
            # Re-embed over existing `dst_t` and re-stage over existing `stage_dir`
            embed_wasm_cross_sysroots(win_stage, fake_wsys, fake_wld_win, True)
            win_stage = stage_sdk_directory(win_spec)
            self.assertTrue((win_stage / "bin" / "coblang-wasm.exe").is_file())
            self.assertTrue((win_stage / "bin" / "wasm-ld.exe").is_file())
            win_zip = create_sdk_archive(win_stage, "zip")
            pdb_zip = create_windows_pdb_archive(win_spec)
            self.assertTrue(win_zip.is_file())
            self.assertTrue(pdb_zip.is_file())

            with self.assertRaises(ValueError):
                create_sdk_archive(win_stage, "7z")

            # PDB fallback to `deps/*.pdb` and missing PDB error
            for p in win_rel.glob("*.pdb"):
                p.unlink()
            with self.assertRaises(FileNotFoundError):
                create_windows_pdb_archive(win_spec)
            deps_dir = win_rel / "deps"
            deps_dir.mkdir()
            (deps_dir / "coblang_driver.pdb").write_bytes(b"PDB")
            (deps_dir / "ignored.pdb").write_bytes(b"OTHER")
            self.assertTrue(create_windows_pdb_archive(win_spec).is_file())

            # Windows missing libs / DLL / binary errors
            (win_rel / "coblang_rt.lib").unlink()
            self.assertTrue(stage_sdk_directory(win_spec).is_dir())
            (win_rel / "coblang_rt.dll.lib").unlink()
            with self.assertRaises(FileNotFoundError):
                stage_sdk_directory(win_spec)
            (win_rel / "coblang_rt.dll").unlink()
            with self.assertRaises(FileNotFoundError):
                stage_sdk_directory(win_spec)
            (win_rel / "coblang.exe").unlink()
            with self.assertRaises(FileNotFoundError):
                stage_sdk_directory(win_spec)

            # Unix staging + missing runtime libs error
            fake_wld_unix = tmp / "wasm-ld"
            fake_wld_unix.write_bytes(b"\x7fELF")
            unix_spec = ReleasePackageSpec(
                repo_root=repo_root,
                release_dir=unix_rel,
                dist_dir=dist_dir,
                tag="v0.0.2-test",
                target_triple="x86_64-unknown-linux-gnu",
                archive_format="tar.gz",
                run_smoke_test=False,
                wasm_sysroot_dir=fake_wsys,
                wasm_ld_bin=fake_wld_unix,
            )
            unix_stage = stage_sdk_directory(unix_spec)
            self.assertTrue((unix_stage / "bin" / "coblang-wasm").is_file())
            self.assertTrue(create_sdk_archive(unix_stage, "tar.gz").is_file())
            (unix_rel / "libcoblang_rt.so").unlink()
            (unix_rel / "libcoblang_rt.a").unlink()
            with self.assertRaises(FileNotFoundError):
                stage_sdk_directory(unix_spec)

    def test_post_package_and_embedded_wasm_smoke_tests(self) -> None:
        """Covers `run_post_package_smoke_test` and `run_embedded_wasm_cross_smoke_test`."""
        repo_root = pathlib.Path(__file__).resolve().parent.parent.parent
        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            win_rel, unix_rel, dist_dir = self._populate_fake_releases(tmp)
            fake_wsys = tmp / "wsys"
            (fake_wsys / "lib" / "coblang" / "wasm32-wasip1").mkdir(parents=True)
            (
                fake_wsys / "lib" / "coblang" / "wasm32-wasip1" / "libcoblang_rt.a"
            ).write_bytes(b"!<arch>\n")

            win_stage = stage_sdk_directory(
                ReleasePackageSpec(
                    repo_root=repo_root,
                    release_dir=win_rel,
                    dist_dir=dist_dir,
                    tag="v0.0.2-smk",
                    target_triple="x86_64-pc-windows-msvc",
                    archive_format="zip",
                    run_smoke_test=False,
                    wasm_sysroot_dir=fake_wsys,
                )
            )
            win_zip = create_sdk_archive(win_stage, "zip")

            unix_stage = stage_sdk_directory(
                ReleasePackageSpec(
                    repo_root=repo_root,
                    release_dir=unix_rel,
                    dist_dir=dist_dir,
                    tag="v0.0.2-smk",
                    target_triple="x86_64-unknown-linux-gnu",
                    archive_format="tar.gz",
                    run_smoke_test=False,
                )
            )
            unix_tgz = create_sdk_archive(unix_stage, "tar.gz")

            # Empty zip -> len(roots) != 1
            empty_zip = tmp / "empty.zip"
            with zipfile.ZipFile(empty_zip, "w"):
                pass
            with self.assertRaises(RuntimeError):
                run_post_package_smoke_test(empty_zip, "x86_64-pc-windows-msvc")

            def make_runner(
                fail_step: int | None = None,
                emit_pdb: bool = True,
                wasm_magic: bytes = b"\x00asm\x01\x00\x00\x00",
            ) -> object:
                """Builds a deterministic `subprocess.run` mock for post-package smoke checks.

                Args:
                    fail_step: Optional 1-based step index that should fail.
                    emit_pdb: Whether `-g` compilation emits `hello_dbg.pdb`.
                    wasm_magic: Bytes written to `.wasm` outputs.

                Returns:
                    Callable `subprocess.run` replacement.
                """
                calls = {"n": 0}

                def _fake_run(
                    cmd: list[str],
                    cwd: pathlib.Path | None = None,
                    **_kwargs: object,
                ) -> subprocess.CompletedProcess[str]:
                    """Simulates `coblang`, `cobcrun-shim`, and `wasmtime` invocations.

                    Args:
                        cmd: Command argument vector.
                        cwd: Optional working directory.
                        **_kwargs: Additional ignored `subprocess.run` keyword arguments.

                    Returns:
                        Simulated `CompletedProcess[str]`.
                    """
                    calls["n"] += 1
                    idx = calls["n"]
                    if fail_step == idx:
                        return subprocess.CompletedProcess(
                            cmd, 1, stdout="", stderr="boom"
                        )
                    if "-o" in cmd:
                        out_p = pathlib.Path(cmd[cmd.index("-o") + 1])
                        if out_p.suffix == ".wasm":
                            out_p.write_bytes(wasm_magic)
                        else:
                            out_p.write_bytes(b"BIN")
                            if (
                                emit_pdb
                                and "hello_dbg" in out_p.name
                                and cwd is not None
                            ):
                                (cwd / "hello_dbg.pdb").write_bytes(b"PDB")
                    if "--version" in cmd:
                        return subprocess.CompletedProcess(
                            cmd, 0, stdout="coblang 0.0.2\n", stderr=""
                        )
                    if any("SUBMOD" == a for a in cmd):
                        return subprocess.CompletedProcess(
                            cmd, 0, stdout="SUBMOD_SMOKE_OK\n", stderr=""
                        )
                    return subprocess.CompletedProcess(
                        cmd, 0, stdout="HELLO_SMOKE_OK\n", stderr=""
                    )

                return _fake_run

            fake_wt = tmp / "wasmtime"
            fake_wt.write_bytes(b"WT")
            with (
                mock.patch("subprocess.run", side_effect=make_runner()),
                mock.patch(f"{__name__}.find_optional_tool", return_value=fake_wt),
            ):
                run_post_package_smoke_test(win_zip, "x86_64-pc-windows-msvc")
                run_post_package_smoke_test(unix_tgz, "x86_64-unknown-linux-gnu")

            # Exercise `wasmtime` absent branch on embedded WASM smoke test
            with (
                mock.patch("subprocess.run", side_effect=make_runner()),
                mock.patch(f"{__name__}.find_optional_tool", return_value=None),
            ):
                run_post_package_smoke_test(win_zip, "x86_64-pc-windows-msvc")

            # Missing `.pdb` on Windows `-x -g`
            with (
                mock.patch("subprocess.run", side_effect=make_runner(emit_pdb=False)),
                self.assertRaises(RuntimeError),
            ):
                run_post_package_smoke_test(win_zip, "x86_64-pc-windows-msvc")

            # Bad WASM magic header
            with (
                mock.patch(
                    "subprocess.run", side_effect=make_runner(wasm_magic=b"BADMAGIC")
                ),
                self.assertRaises(RuntimeError),
            ):
                run_post_package_smoke_test(win_zip, "x86_64-pc-windows-msvc")

            # Steps 1..8 failing in sequence (`--version`, `-x -O3`, `hello`, `-m -O2`, `cobcrun`, `-x -g`, wasm cross, wasmtime)
            for bad_idx in range(1, 9):
                with (
                    mock.patch(
                        "subprocess.run", side_effect=make_runner(fail_step=bad_idx)
                    ),
                    mock.patch(f"{__name__}.find_optional_tool", return_value=fake_wt),
                    self.assertRaises(RuntimeError),
                ):
                    run_post_package_smoke_test(win_zip, "x86_64-pc-windows-msvc")

    def test_standalone_wasm_sdks_and_main_cli(self) -> None:
        """Covers `package_standalone_wasm_sdks`, `stage_browser_js_ts_glue`, `smoke_test_standalone_wasm_archives`, and `main`."""
        repo_root = pathlib.Path(__file__).resolve().parent.parent.parent
        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            win_rel, unix_rel, dist_dir = self._populate_fake_releases(tmp)

            fake_wsys = tmp / "wasm-sysroot"
            for wtriple in ("wasm32-wasip1", "wasm32-wasip2", "wasm32-unknown-unknown"):
                tdir = fake_wsys / "lib" / "coblang" / wtriple
                tdir.mkdir(parents=True)
                (tdir / "libcoblang_rt.a").write_bytes(b"!<arch>\n")
            adapters_dir = fake_wsys / "lib" / "coblang" / "wasm32-wasip2" / "adapters"
            adapters_dir.mkdir(parents=True)
            (adapters_dir / "wasi_snapshot_preview1.command.wasm").write_bytes(
                b"\x00asm\x01\x00\x00\x00"
            )

            fake_ctarget = tmp / "ctarget"
            p1_rel = fake_ctarget / "wasm32-wasip1" / "release"
            u_rel = fake_ctarget / "wasm32-unknown-unknown" / "release"
            p1_rel.mkdir(parents=True)
            u_rel.mkdir(parents=True)

            base_spec = WasmStandalonePackageSpec(
                repo_root=repo_root,
                cargo_target_dir=fake_ctarget,
                wasm_sysroot_dir=fake_wsys,
                dist_dir=dist_dir,
                tag="v0.0.2-w",
                run_smoke_test=False,
            )

            # Missing `wasip1_cli`
            with self.assertRaises(FileNotFoundError):
                package_standalone_wasm_sdks(base_spec, {"PATH": ""})
            (p1_rel / "coblang-wasm.wasm").write_bytes(b"\x00asm\x01\x00\x00\x00")

            # Missing `p1` `libcoblang_rt.a`
            p1_a = fake_wsys / "lib" / "coblang" / "wasm32-wasip1" / "libcoblang_rt.a"
            p1_a.unlink()
            with self.assertRaises(FileNotFoundError):
                package_standalone_wasm_sdks(base_spec, {"PATH": ""})
            p1_a.write_bytes(b"!<arch>\n")

            # Missing `p2` `libcoblang_rt.a`
            p2_a = fake_wsys / "lib" / "coblang" / "wasm32-wasip2" / "libcoblang_rt.a"
            p2_a.unlink()
            with self.assertRaises(FileNotFoundError):
                package_standalone_wasm_sdks(base_spec, {"PATH": ""})
            p2_a.write_bytes(b"!<arch>\n")

            # Missing freestanding `coblang_rt.wasm`
            with self.assertRaises(FileNotFoundError):
                package_standalone_wasm_sdks(base_spec, {"PATH": ""})
            # Place fallback `coblang_rt.wasm` in `cargo_target_dir/wasm32-unknown-unknown/release`
            (u_rel / "coblang_rt.wasm").write_bytes(b"\x00asm\x01\x00\x00\x00")

            # Mock `wasm-opt`, `wasm-tools`, `node`, `wasmtime`, and `host_coblang_wasm_bin`
            fake_tool = tmp / "fake-tool"
            fake_tool.write_bytes(b"TOOL")
            host_wbin = tmp / "coblang-wasm"
            host_wbin.write_bytes(b"HOSTW")

            def _standalone_run(
                cmd: list[str], **_kwargs: object
            ) -> subprocess.CompletedProcess[str]:
                """Simulates `wasm-tools`, `coblang-wasm`, `wasmtime`, and `node` invocations.

                Args:
                    cmd: Command argument vector.
                    **_kwargs: Ignored `subprocess.run` keyword arguments.

                Returns:
                    Simulated `CompletedProcess[str]`.
                """
                if "component" in cmd and "-o" in cmd:
                    pathlib.Path(cmd[cmd.index("-o") + 1]).write_bytes(
                        b"\x00asm\x0d\x00\x01\x00"
                    )
                if "emit-js-glue" in cmd:
                    out_d = pathlib.Path(cmd[cmd.index("--out-dir") + 1])
                    (out_d / "coblang.mjs").write_text("export {};\n", encoding="utf-8")
                    (out_d / "coblang.d.ts").write_text(
                        "export {};\n", encoding="utf-8"
                    )
                return subprocess.CompletedProcess(
                    cmd, 0, stdout="NODE_WASM_SDK_OK\n", stderr=""
                )

            full_spec = dataclasses.replace(
                base_spec, host_coblang_wasm_bin=host_wbin, run_smoke_test=True
            )
            with (
                mock.patch("subprocess.run", side_effect=_standalone_run),
                mock.patch(f"{__name__}.find_optional_tool", return_value=fake_tool),
            ):
                built = package_standalone_wasm_sdks(full_spec, {"PATH": ""})
                self.assertEqual(len(built), 3)

            # Re-run when `emit-js-glue` fails -> falls back to bundled templates, and tools are `None`
            (
                fake_wsys
                / "lib"
                / "coblang"
                / "wasm32-unknown-unknown"
                / "coblang_rt.wasm"
            ).write_bytes(b"\x00asm\x01\x00\x00\x00")
            (
                fake_wsys / "lib" / "coblang" / "wasm32-wasip1" / "libcoblang_rt_lto.a"
            ).write_bytes(b"!<arch>\n")
            (
                fake_wsys / "lib" / "coblang" / "wasm32-wasip2" / "libcoblang_rt_lto.a"
            ).write_bytes(b"!<arch>\n")
            (
                fake_wsys
                / "lib"
                / "coblang"
                / "wasm32-unknown-unknown"
                / "libcoblang_rt_lto.a"
            ).write_bytes(b"!<arch>\n")
            (u_rel / "coblang_wasm.wasm").write_bytes(b"\x00asm\x01\x00\x00\x00")
            shutil.rmtree(adapters_dir)
            with (
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["x"], 1, "", "err"),
                ),
                mock.patch(f"{__name__}.find_optional_tool", return_value=None),
            ):
                built2 = package_standalone_wasm_sdks(full_spec, {"PATH": ""})
                self.assertEqual(len(built2), 3)

            # Exercise `smoke_test_standalone_wasm_archives` 3 failure paths
            p1_s = dist_dir / "coblang-v0.0.2-w-wasm32-wasip1"
            p2_s = dist_dir / "coblang-v0.0.2-w-wasm32-wasip2"
            u_s = dist_dir / "coblang-v0.0.2-w-wasm32-unknown-unknown"
            for fail_tool in ("wasmtime", "wasm-tools", "node"):
                with (
                    mock.patch(
                        f"{__name__}.find_optional_tool",
                        side_effect=lambda name, _e, ft=fail_tool: (
                            fake_tool if name == ft else None
                        ),
                    ),
                    mock.patch(
                        "subprocess.run",
                        return_value=subprocess.CompletedProcess(["x"], 1, "", "bad"),
                    ),
                    self.assertRaises(RuntimeError),
                ):
                    smoke_test_standalone_wasm_archives(p1_s, p2_s, u_s, {})

            # Exercise `main()` CLI dispatch branches
            self.assertEqual(
                main(
                    [
                        "--wasm-standalone",
                        "--wasm-sysroot",
                        str(tmp / "missing_wsys"),
                        "--dist-dir",
                        str(dist_dir),
                    ]
                ),
                1,
            )
            with mock.patch(f"{__name__}.find_optional_tool", return_value=None):
                self.assertEqual(
                    main(
                        [
                            "--wasm-standalone",
                            "--wasm-sysroot",
                            str(fake_wsys),
                            "--cargo-target-dir",
                            str(fake_ctarget),
                            "--dist-dir",
                            str(dist_dir),
                        ]
                    ),
                    0,
                )
            with mock.patch(
                f"{__name__}.package_standalone_wasm_sdks",
                side_effect=RuntimeError("boom"),
            ):
                self.assertEqual(
                    main(
                        [
                            "--wasm-standalone",
                            "--wasm-sysroot",
                            str(fake_wsys),
                            "--cargo-target-dir",
                            str(fake_ctarget),
                            "--dist-dir",
                            str(dist_dir),
                        ]
                    ),
                    1,
                )
            # Host Windows CLI packaging + mocked `--smoke-test`
            (win_rel / "coblang_driver.pdb").write_bytes(b"PDB")
            with mock.patch(f"{__name__}.run_post_package_smoke_test"):
                self.assertEqual(
                    main(
                        [
                            "--target",
                            "x86_64-pc-windows-msvc",
                            "--release-dir",
                            str(win_rel),
                            "--dist-dir",
                            str(dist_dir),
                            "--wasm-sysroot",
                            str(fake_wsys),
                            "--wasm-ld",
                            str(fake_tool),
                            "--smoke-test",
                        ]
                    ),
                    0,
                )
            # Host Unix CLI packaging without `--smoke-test` -> returns 0
            self.assertEqual(
                main(
                    [
                        "--target",
                        "x86_64-unknown-linux-gnu",
                        "--release-dir",
                        str(unix_rel),
                        "--dist-dir",
                        str(dist_dir),
                        "--wasm-sysroot",
                        str(fake_wsys),
                    ]
                ),
                0,
            )
            # Host Unix CLI packaging without `--wasm-sysroot` when `default_wsys` is mocked absent
            orig_is_dir = pathlib.Path.is_dir
            with mock.patch.object(pathlib.Path, "is_dir", autospec=True) as mock_isdir:

                def _filtered_isdir(p: pathlib.Path) -> bool:
                    """Hides `target/wasm-sysroot` while delegating all other paths.

                    Args:
                        p: Candidate path.

                    Returns:
                        `False` for `target/wasm-sysroot`, otherwise `orig_is_dir(p)`.
                    """
                    if p.name == "wasm-sysroot" and p.parent.name == "target":
                        return False
                    return orig_is_dir(p)

                mock_isdir.side_effect = _filtered_isdir
                self.assertEqual(
                    main(
                        [
                            "--target",
                            "x86_64-unknown-linux-gnu",
                            "--release-dir",
                            str(tmp / "missing_rel"),
                            "--dist-dir",
                            str(dist_dir),
                        ]
                    ),
                    1,
                )


def run_self_test(repo_root: pathlib.Path) -> int:
    """Runs the branch-complete `PackageReleaseSdkSelfTest` suite.

    Args:
        repo_root: Repository root directory (for real `libcob.h`, copybooks, and docs).

    Returns:
        Exit code `0` on success.
    """
    assert repo_root.is_dir()
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(PackageReleaseSdkSelfTest)
    result = unittest.TextTestRunner(verbosity=0).run(suite)
    if not result.wasSuccessful():  # pragma: no cover
        return 1
    print("package_release_sdk.py: self-test passed.")
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point for packaging release SDKs and running post-package smoke checks.

    Args:
        argv: Optional CLI argument sequence excluding `sys.argv[0]`.

    Returns:
        Exit code (`0` on success, `1` on failure).
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--tag", default="v0.0.2", help="Release tag name (e.g. v0.1.0)."
    )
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
            pathlib.Path(args.cargo_target_dir).resolve()
            if args.cargo_target_dir
            else (repo_root / "target").resolve()
        )
        host_wcli = (
            ctarget
            / "release"
            / ("coblang-wasm.exe" if os.name == "nt" else "coblang-wasm")
        )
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
    wasm_ld_bin = discover_host_wasm_ld(
        explicit_wld, is_windows_target(args.target), dict(os.environ)
    )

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
