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
import zipfile
from collections.abc import Sequence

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
    """

    repo_root: pathlib.Path
    release_dir: pathlib.Path
    dist_dir: pathlib.Path
    tag: str
    target_triple: str
    archive_format: str
    run_smoke_test: bool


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

    for rel_inc in INCLUDE_FILES:
        src_inc = spec.repo_root / rel_inc
        if src_inc.is_file():
            shutil.copy2(src_inc, inc_dir / src_inc.name)

    for rel_cpy in SHARE_COPY_FILES:
        src_cpy = spec.repo_root / rel_cpy
        if src_cpy.is_file():
            shutil.copy2(src_cpy, copy_dir / src_cpy.name)

    for rel_doc in ROOT_DOC_FILES:
        src_doc = spec.repo_root / rel_doc
        if src_doc.is_file():
            shutil.copy2(src_doc, stage_dir / src_doc.name)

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
                tf.extractall(unpack_dir, filter="data")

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

    print(f"==> Post-package release smoke test PASSED for {archive_path.name}!")


def run_self_test(repo_root: pathlib.Path) -> int:
    """Tests both Windows MSVC (`.zip` + `-pdb.zip`) and Unix (`.tar.gz`) staging & SHA-256 generation.

    Args:
        repo_root: Repository root directory (for real `libcob.h`, copybooks, and docs).

    Returns:
        Exit code `0` on success.
    """
    with tempfile.TemporaryDirectory() as tmp_str:
        w_env = {
            "PATH": r"C:\Program Files\Git\usr\bin;C:\VS\VC\Tools\MSVC\14.52\bin\HostX64\x64"
        }
        prioritize_windows_msvc_path(w_env, sep=";", is_windows=True)
        assert w_env["PATH"].startswith(r"C:\VS\VC\Tools\MSVC")
        tmp = pathlib.Path(tmp_str)
        win_rel = tmp / "win_rel"
        unix_rel = tmp / "unix_rel"
        dist_dir = tmp / "dist"
        win_rel.mkdir(parents=True)
        unix_rel.mkdir(parents=True)
        dist_dir.mkdir(parents=True)

        for stem in SDK_BINARY_STEMS:
            (win_rel / f"{stem}.exe").write_bytes(b"MZ")
            (win_rel / f"{stem.replace('-', '_')}.pdb").write_bytes(b"PDB")
            (unix_rel / stem).write_bytes(b"\x7fELF")
        (win_rel / "coblang_rt.dll").write_bytes(b"MZ")
        (win_rel / "coblang_rt.dll.lib").write_bytes(b"IMPLIB")
        (win_rel / "coblang_rt.lib").write_bytes(b"STATICLIB")
        (win_rel / "coblang_rt.pdb").write_bytes(b"RTPDB")
        (unix_rel / "libcoblang_rt.so").write_bytes(b"\x7fELF")
        (unix_rel / "libcoblang_rt.a").write_bytes(b"!<arch>\n")

        win_spec = ReleasePackageSpec(
            repo_root=repo_root,
            release_dir=win_rel,
            dist_dir=dist_dir,
            tag="v0.0.2-test",
            target_triple="x86_64-pc-windows-msvc",
            archive_format="zip",
            run_smoke_test=False,
        )
        win_stage = stage_sdk_directory(win_spec)
        assert (win_stage / "bin" / "coblang.exe").is_file()
        assert (win_stage / "bin" / "coblang_rt.dll").is_file()
        assert (win_stage / "lib" / "coblang_rt.dll.lib").is_file()
        assert (win_stage / "lib" / "coblang_rt.lib").is_file()
        assert (win_stage / "include" / "libcob.h").is_file()
        assert (win_stage / "share" / "coblang" / "copy" / "xfhfcd.cpy").is_file()
        win_zip = create_sdk_archive(win_stage, "zip")
        pdb_zip = create_windows_pdb_archive(win_spec)
        assert win_zip.is_file() and pathlib.Path(f"{win_zip}.sha256").is_file()
        assert pdb_zip.is_file() and pathlib.Path(f"{pdb_zip}.sha256").is_file()

        unix_spec = ReleasePackageSpec(
            repo_root=repo_root,
            release_dir=unix_rel,
            dist_dir=dist_dir,
            tag="v0.0.2-test",
            target_triple="x86_64-unknown-linux-gnu",
            archive_format="tar.gz",
            run_smoke_test=False,
        )
        unix_stage = stage_sdk_directory(unix_spec)
        unix_tgz = create_sdk_archive(unix_stage, "tar.gz")
        assert unix_tgz.is_file() and pathlib.Path(f"{unix_tgz}.sha256").is_file()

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

    fmt = args.archive_format or ("zip" if is_windows_target(args.target) else "tar.gz")
    release_dir = (
        pathlib.Path(args.release_dir).resolve()
        if args.release_dir
        else (repo_root / "target" / args.target / "release").resolve()
    )
    dist_dir = (repo_root / args.dist_dir).resolve()
    dist_dir.mkdir(parents=True, exist_ok=True)

    spec = ReleasePackageSpec(
        repo_root=repo_root,
        release_dir=release_dir,
        dist_dir=dist_dir,
        tag=args.tag,
        target_triple=args.target,
        archive_format=fmt,
        run_smoke_test=args.smoke_test,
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
