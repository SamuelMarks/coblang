# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""SDK release manifest specs, SHA-256 sidecars, metadata staging, and tool discovery."""

from __future__ import annotations

import dataclasses
import hashlib
import os
import pathlib
import re
import shutil
import stat
import subprocess
import tarfile
import tempfile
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


def parse_lld_major_version(version_output: str) -> int | None:
    """Extracts the major LLVM/LLD release integer from `wasm-ld --version` output.

    Args:
        version_output: Combined `stdout` / `stderr` text from `wasm-ld --version`.

    Returns:
        Parsed integer major version (e.g. `23` from `"LLD 23.1.8"`), or `None` if absent.
    """
    match = re.search(r"\b(\d+)\.\d+", version_output)
    return int(match.group(1)) if match is not None else None


def query_rustc_llvm_info(env: dict[str, str]) -> tuple[int | None, pathlib.Path | None]:
    """Queries `rustc -vV` and `rustc --print sysroot` for the active Rust LLVM major and sysroot.

    Args:
        env: Process environment dictionary passed to `rustc`.

    Returns:
        Tuple `(rustc_llvm_major, rustc_sysroot_dir)` where unavailable fields are `None`.
    """
    llvm_major: int | None = None
    sysroot_dir: pathlib.Path | None = None
    try:
        ver_proc = subprocess.run(
            ["rustc", "-vV"],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if ver_proc.returncode == 0:
            for raw_line in ver_proc.stdout.splitlines():
                if raw_line.strip().startswith("LLVM version:"):
                    llvm_major = parse_lld_major_version(raw_line)
                    break
        sys_proc = subprocess.run(
            ["rustc", "--print", "sysroot"],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        raw_sys = sys_proc.stdout.strip()
        if sys_proc.returncode == 0 and raw_sys:
            cand_sys = pathlib.Path(raw_sys)
            if cand_sys.is_dir():
                sysroot_dir = cand_sys
    except OSError:
        return None, None
    return llvm_major, sysroot_dir


def is_relocatable_wasm_ld_compatible(
    candidate: pathlib.Path,
    win_tgt: bool,
    min_llvm_major: int | None,
    env: dict[str, str],
) -> bool:
    """Verifies `candidate` executes standalone from an isolated directory and meets `min_llvm_major`.

    Prevents bundling non-self-contained Mach-O/ELF `wasm-ld` binaries that abort with missing
    `@rpath/liblld*.dylib` / `libLLVM*.dylib` dependencies once unpacked outside Homebrew/Conda,
    and prevents bundling older LLVM 20 `wasm-ld` binaries that reject newer `rustc` LLVM 23
    `libcoblang_rt_lto.a` ThinLTO bitcode (`Unknown attribute kind`).

    Args:
        candidate: Candidate `wasm-ld` or `rust-lld` executable path.
        win_tgt: Whether the packaged SDK targets Windows (`wasm-ld.exe`).
        min_llvm_major: Optional minimum LLVM/LLD major version required for `libcoblang_rt_lto.a`.
        env: Process environment dictionary.

    Returns:
        `True` when `candidate` executes cleanly in isolation and satisfies `min_llvm_major`.
    """
    exe_name = "wasm-ld.exe" if win_tgt else "wasm-ld"
    with tempfile.TemporaryDirectory(prefix="coblang_wld_probe_") as tmp_str:
        isolated = pathlib.Path(tmp_str) / "bin" / exe_name
        isolated.parent.mkdir(parents=True, exist_ok=True)
        try:
            shutil.copy2(candidate, isolated)
            if not win_tgt:
                isolated.chmod(isolated.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
            probe_env = {k: v for k, v in env.items() if k.upper() in ("SYSTEMROOT", "WINDIR", "TEMP", "TMP")}
            proc = subprocess.run(
                [str(isolated), "--version"],
                env=probe_env,
                capture_output=True,
                text=True,
                check=False,
            )
        except OSError:
            return False
    if proc.returncode != 0:
        return False
    if min_llvm_major is not None:
        detected_major = parse_lld_major_version(f"{proc.stdout}\n{proc.stderr}")
        if detected_major is None or detected_major < min_llvm_major:
            return False
    return True


DEFAULT_WASM_LD_DIRS: tuple[str, ...] = (
    "C:/llvm-mlir-23-x64/bin",
    "C:/llvm-mlir-23-arm64/bin",
    "C:/llvm-mlir-20-x64/bin",
    "C:/llvm-mlir-20-arm64/bin",
    "/opt/homebrew/opt/lld@20/bin",
    "/opt/homebrew/opt/llvm@20/bin",
    "/usr/local/opt/lld@20/bin",
    "/usr/local/opt/llvm@20/bin",
    "/usr/lib/llvm-23/bin",
    "/usr/lib/llvm-20/bin",
)


def discover_host_wasm_ld(
    explicit: pathlib.Path | None,
    win_tgt: bool,
    env: dict[str, str],
    *,
    verify_standalone: bool = True,
    std_dirs: Sequence[str] = DEFAULT_WASM_LD_DIRS,
) -> pathlib.Path | None:
    """Locates a standalone, bitcode-compatible `wasm-ld[.exe]` for bundling into a host SDK.

    Args:
        explicit: Optional caller-supplied `--wasm-ld` path (trusted directly when existing).
        win_tgt: `True` when packaging a Windows MSVC host SDK.
        env: Process environment dictionary inspected for `rustc`, LLVM prefixes, and `PATH`.
        verify_standalone: When `True`, probes auto-discovered candidates on matching host OSes
            via `is_relocatable_wasm_ld_compatible` so broken `@rpath` or older-LLVM linkers are skipped.
        std_dirs: Standard fallback LLVM/LLD `bin` directories searched before `PATH`.

    Returns:
        Resolved `pathlib.Path` to `wasm-ld[.exe]`, or `None` when no standalone match exists.
    """
    if explicit is not None and explicit.is_file():
        return explicit
    exe_name = "wasm-ld.exe" if win_tgt else "wasm-ld"
    rust_lld_name = "rust-lld.exe" if win_tgt else "rust-lld"
    can_probe_host = verify_standalone and ((os.name == "nt") == win_tgt)
    rustc_major, rustc_sysroot = query_rustc_llvm_info(env) if can_probe_host else (None, None)

    candidates: list[pathlib.Path] = []
    if rustc_sysroot is not None:
        rustlib = rustc_sysroot / "lib" / "rustlib"
        if rustlib.is_dir():
            candidates.extend(sorted(rustlib.glob(f"*/bin/{rust_lld_name}")))
    for var in ("LLVM_SYS_231_PREFIX", "MLIR_SYS_230_PREFIX", "LLVM_SYS_201_PREFIX", "MLIR_SYS_200_PREFIX"):
        val = env.get(var, "").strip()
        if val:
            candidates.append(pathlib.Path(val) / "bin" / exe_name)
    for std_dir in std_dirs:
        candidates.append(pathlib.Path(std_dir) / exe_name)
    which_hit = shutil.which(exe_name, path=env.get("PATH"))
    if which_hit:
        candidates.append(pathlib.Path(which_hit))

    for cand in candidates:
        if cand.is_file() and (
            not can_probe_host or is_relocatable_wasm_ld_compatible(cand, win_tgt, rustc_major, env)
        ):
            return cand
    return None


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
            dst_ld.chmod(dst_ld.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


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
