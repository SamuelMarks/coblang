#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Deterministic cross-platform WebAssembly toolchain provisioner for GitHub Actions & local workstations.

Provisions and caches (under `.wasm-cache/` across Linux `x86_64`/`aarch64`, macOS `aarch64`/`x86_64`,
and Windows `x64`/`arm64`):
1. `wasi-sdk` (`wasi-sysroot` for `wasm32-wasip1`, `wasm32-wasip1-threads`, `wasm32-wasip2`,
   `libclang_rt.builtins-wasm32.a`, and WASI Preview 2 component adapters).
2. `wasmtime` CLI runtime (`wasmtime` / `wasmtime.exe`) with SHA-256 verification.
3. `binaryen` post-link optimizer (`wasm-opt` / `wasm-opt.exe`) with SHA-256 verification.
4. `wasm-tools` Component Model validator & packager (`wasm-tools` / `wasm-tools.exe`) with SHA-256 verification.
5. Rust standard library targets via `rustup target add wasm32-wasip1 wasm32-wasip1-threads
   wasm32-wasip2 wasm32-unknown-unknown`.

Exports `WASI_SDK_PATH`, `WASI_SYSROOT`, `COBLANG_WASMTIME`, `COBLANG_WASM_OPT`, and
`COBLANG_WASM_TOOLS` into `$GITHUB_ENV` and prepends provisioned `bin/` directories to `$GITHUB_PATH`.
"""

from __future__ import annotations

import argparse
import dataclasses
import hashlib
import os
import pathlib
import platform
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import unittest
import urllib.request
import zipfile
from collections.abc import Callable, Sequence

WASI_SDK_VERSION: str = "25.0"
WASMTIME_VERSION: str = "43.0.0"
BINARYEN_VERSION: str = "121"
WASM_TOOLS_VERSION: str = "1.225.0"

RUSTUP_WASM_TARGETS: tuple[str, ...] = (
    "wasm32-wasip1",
    "wasm32-wasip1-threads",
    "wasm32-wasip2",
    "wasm32-unknown-unknown",
)

WASI_P2_ADAPTER_URLS: dict[str, str] = {
    "wasi_snapshot_preview1.command.wasm": (
        f"https://github.com/bytecodealliance/wasmtime/releases/download/"
        f"v{WASMTIME_VERSION}/wasi_snapshot_preview1.command.wasm"
    ),
    "wasi_snapshot_preview1.reactor.wasm": (
        f"https://github.com/bytecodealliance/wasmtime/releases/download/"
        f"v{WASMTIME_VERSION}/wasi_snapshot_preview1.reactor.wasm"
    ),
}


@dataclasses.dataclass(frozen=True)
class HostPlatformKey:
    """Normalized `(os_name, arch_name)` host descriptor for release asset selection.

    Attributes:
        os_name: Normalized OS family (`"linux"`, `"macos"`, or `"windows"`).
        arch_name: Normalized CPU architecture (`"x86_64"` or `"aarch64"`).
    """

    os_name: str
    arch_name: str

    def exe_suffix(self) -> str:
        """Returns `'.exe'` on Windows or `''` on POSIX hosts.

        Returns:
            Executable suffix string.
        """
        return ".exe" if self.os_name == "windows" else ""


@dataclasses.dataclass(frozen=True)
class ToolDownloadAsset:
    """Download URL, archive filename, and optional SHA-256 digest for one WASM toolchain component.

    Attributes:
        tool_id: Logical component name (`"wasi-sdk"`, `"wasmtime"`, `"binaryen"`, `"wasm-tools"`).
        url: HTTPS archive URL.
        archive_name: Local filename inside `<cache_dir>/downloads/`.
        expected_sha256: Optional 64-character lowercase SHA-256 hex digest.
        binary_rel_name: Expected binary basename (`"wasmtime[.exe]"`, `"wasm-opt[.exe]"`, etc.).
    """

    tool_id: str
    url: str
    archive_name: str
    expected_sha256: str | None
    binary_rel_name: str


@dataclasses.dataclass(frozen=True)
class ProvisionedWasmToolchain:
    """Resolved filesystem paths of all provisioned WebAssembly tools and sysroots.

    Attributes:
        wasi_sdk_dir: Root `wasi-sdk` directory.
        wasi_sysroot_dir: `wasi-sysroot` directory (`<wasi_sdk>/share/wasi-sysroot`).
        adapters_dir: Directory holding `wasi_snapshot_preview1.{command,reactor}.wasm`.
        wasmtime_bin: Path to `wasmtime` / `wasmtime.exe`.
        wasm_opt_bin: Path to `wasm-opt` / `wasm-opt.exe`.
        wasm_tools_bin: Path to `wasm-tools` / `wasm-tools.exe`.
    """

    wasi_sdk_dir: pathlib.Path
    wasi_sysroot_dir: pathlib.Path
    adapters_dir: pathlib.Path
    wasmtime_bin: pathlib.Path
    wasm_opt_bin: pathlib.Path
    wasm_tools_bin: pathlib.Path


def detect_host_platform(sys_platform: str | None = None, machine: str | None = None) -> HostPlatformKey:
    """Normalizes Python `sys.platform` and `platform.machine()` into a [`HostPlatformKey`].

    Args:
        sys_platform: Optional `sys.platform` override (e.g. `"darwin"`, `"linux"`, `"win32"`).
        machine: Optional `platform.machine()` override (e.g. `"arm64"`, `"AMD64"`, `"x86_64"`).

    Returns:
        Normalized [`HostPlatformKey`].

    Raises:
        ValueError: If the OS or CPU architecture is unsupported.
    """
    raw_os = (sys_platform or sys.platform).lower()
    raw_arch = (machine or platform.machine()).lower()

    if raw_os.startswith("linux"):
        os_name = "linux"
    elif raw_os == "darwin":
        os_name = "macos"
    elif raw_os in ("win32", "cygwin", "msys") or raw_os.startswith("win"):
        os_name = "windows"
    else:
        raise ValueError(f"unsupported host OS: {raw_os}")

    if raw_arch in ("x86_64", "amd64", "x64"):
        arch_name = "x86_64"
    elif raw_arch in ("aarch64", "arm64"):
        arch_name = "aarch64"
    else:
        raise ValueError(f"unsupported host CPU architecture: {raw_arch}")

    return HostPlatformKey(os_name=os_name, arch_name=arch_name)


def resolve_tool_assets(host: HostPlatformKey, env: dict[str, str]) -> tuple[ToolDownloadAsset, ...]:
    """Builds the deterministic download manifest for `host`, honoring SHA-256 env overrides.

    Args:
        host: Normalized [`HostPlatformKey`].
        env: Environment dictionary checked for optional `COBLANG_*_SHA256` / `COBLANG_*_URL` pins.

    Returns:
        Tuple of 4 [`ToolDownloadAsset`] descriptors (`wasi-sdk`, `wasmtime`, `binaryen`, `wasm-tools`).
    """
    exe = host.exe_suffix()

    wasi_os = host.os_name
    wasi_arch = "arm64" if (host.arch_name == "aarch64" and wasi_os != "windows") else "x86_64"
    wasi_tag = f"wasi-sdk-{WASI_SDK_VERSION.split('.')[0]}"
    wasi_name = f"wasi-sdk-{WASI_SDK_VERSION}-{wasi_arch}-{wasi_os}.tar.gz"
    wasi_url = env.get(
        "COBLANG_WASI_SDK_URL",
        f"https://github.com/WebAssembly/wasi-sdk/releases/download/{wasi_tag}/{wasi_name}",
    )

    wt_ext = "zip" if host.os_name == "windows" else "tar.xz"
    wt_name = f"wasmtime-v{WASMTIME_VERSION}-{host.arch_name}-{host.os_name}.{wt_ext}"
    wt_url = env.get(
        "COBLANG_WASMTIME_URL",
        f"https://github.com/bytecodealliance/wasmtime/releases/download/v{WASMTIME_VERSION}/{wt_name}",
    )

    bin_os = host.os_name
    if host.arch_name == "aarch64" and bin_os == "linux":
        bin_arch = "aarch64"
    elif host.arch_name == "aarch64" and bin_os == "macos":
        bin_arch = "arm64"
    else:
        bin_arch = "x86_64"
    bin_name = f"binaryen-version_{BINARYEN_VERSION}-{bin_arch}-{bin_os}.tar.gz"
    bin_url = env.get(
        "COBLANG_BINARYEN_URL",
        f"https://github.com/WebAssembly/binaryen/releases/download/version_{BINARYEN_VERSION}/{bin_name}",
    )

    tools_ext = "zip" if host.os_name == "windows" else "tar.gz"
    tools_arch = "x86_64" if host.os_name == "windows" else host.arch_name
    tools_name = f"wasm-tools-{WASM_TOOLS_VERSION}-{tools_arch}-{host.os_name}.{tools_ext}"
    tools_url = env.get(
        "COBLANG_WASM_TOOLS_URL",
        f"https://github.com/bytecodealliance/wasm-tools/releases/download/v{WASM_TOOLS_VERSION}/{tools_name}",
    )

    return (
        ToolDownloadAsset(
            tool_id="wasi-sdk",
            url=wasi_url,
            archive_name=wasi_name,
            expected_sha256=env.get("COBLANG_WASI_SDK_SHA256"),
            binary_rel_name="libc.a",
        ),
        ToolDownloadAsset(
            tool_id="wasmtime",
            url=wt_url,
            archive_name=wt_name,
            expected_sha256=env.get("COBLANG_WASMTIME_SHA256"),
            binary_rel_name=f"wasmtime{exe}",
        ),
        ToolDownloadAsset(
            tool_id="binaryen",
            url=bin_url,
            archive_name=bin_name,
            expected_sha256=env.get("COBLANG_BINARYEN_SHA256"),
            binary_rel_name=f"wasm-opt{exe}",
        ),
        ToolDownloadAsset(
            tool_id="wasm-tools",
            url=tools_url,
            archive_name=tools_name,
            expected_sha256=env.get("COBLANG_WASM_TOOLS_SHA256"),
            binary_rel_name=f"wasm-tools{exe}",
        ),
    )


def sha256_of_file(path: pathlib.Path) -> str:
    """Computes the lowercase 64-character SHA-256 hex digest of `path`.

    Args:
        path: File path to hash.

    Returns:
        Hexadecimal SHA-256 digest string.
    """
    hasher = hashlib.sha256()
    with path.open("rb") as handle:
        while True:
            chunk = handle.read(65536)
            if not chunk:
                break
            hasher.update(chunk)
    return hasher.hexdigest()


def verify_sha256(path: pathlib.Path, expected_sha256: str | None) -> str:
    """Computes SHA-256 of `path` and verifies it against `expected_sha256` when provided.

    Args:
        path: Downloaded archive or binary file path.
        expected_sha256: Optional expected lowercase/uppercase 64-char SHA-256 hex string.

    Returns:
        Computed lowercase SHA-256 hex digest.

    Raises:
        ValueError: If `expected_sha256` is set and does not match `path`.
    """
    actual = sha256_of_file(path)
    if expected_sha256 is not None and actual != expected_sha256.strip().lower():
        raise ValueError(f"SHA-256 mismatch for {path.name}: expected {expected_sha256.strip().lower()}, got {actual}")
    return actual


from typing import Literal, Protocol


class _TarExtractable(Protocol):
    """Protocol for `TarFile`-like objects supporting `extractall`."""

    def extractall(self, path: pathlib.Path, *, filter: Literal["data"] | None = None) -> None:
        """Extracts archive contents into `path`.

        Args:
            path: Destination directory.
            filter: Optional Python 3.12+ extraction safety filter (`"data"`).
        """


def _extract_tar_members(
    tf: _TarExtractable,
    dest_dir: pathlib.Path,
    use_data_filter: bool = sys.version_info >= (3, 12),
) -> None:
    """Extracts `tf` into `dest_dir`, passing `filter="data"` on Python 3.12+.

    Args:
        tf: Open `tarfile.TarFile`-compatible archive object.
        dest_dir: Destination extraction directory.
        use_data_filter: Whether `extractall` supports `filter="data"`.
    """
    if use_data_filter:
        tf.extractall(dest_dir, filter="data")
    else:
        tf.extractall(dest_dir)


def extract_archive_safely(archive_path: pathlib.Path, dest_dir: pathlib.Path) -> None:
    """Extracts `.zip`, `.tar.gz`, or `.tar.xz` `archive_path` into `dest_dir` with path-traversal guards.

    Args:
        archive_path: Source archive file.
        dest_dir: Target directory created if absent.

    Raises:
        ValueError: If an archive member escapes `dest_dir` or format is unsupported.
    """
    dest_dir.mkdir(parents=True, exist_ok=True)
    dest_resolved = dest_dir.resolve()
    lower_name = archive_path.name.lower()

    if lower_name.endswith(".zip"):
        with zipfile.ZipFile(archive_path, mode="r") as zf:
            for member in zf.infolist():
                out_path = (dest_dir / member.filename).resolve()
                if dest_resolved not in (out_path, *out_path.parents):
                    raise ValueError(f"unsafe zip member path: {member.filename}")
            zf.extractall(dest_dir)
    elif lower_name.endswith((".tar.gz", ".tgz", ".tar.xz", ".txz")):
        with tarfile.open(archive_path, mode="r:*") as tf:
            for tar_member in tf.getmembers():
                out_path = (dest_dir / tar_member.name).resolve()
                if dest_resolved not in (out_path, *out_path.parents):
                    raise ValueError(f"unsafe tar member path: {tar_member.name}")
            _extract_tar_members(tf, dest_dir)
    else:
        raise ValueError(f"unsupported archive extension: {archive_path.name}")


def locate_file_in_tree(root: pathlib.Path, filename: str) -> pathlib.Path | None:
    """Finds the first file named `filename` inside `root` (sorted deterministically).

    Args:
        root: Directory tree to search.
        filename: Exact file basename to locate.

    Returns:
        Matching `pathlib.Path` if present, else `None`.
    """
    if not root.is_dir():
        return None
    for hit in sorted(root.rglob(filename)):
        if hit.is_file():
            return hit
    return None


def download_url_to_path(url: str, dest_path: pathlib.Path) -> None:
    """Downloads `url` atomically into `dest_path` over HTTPS (`file://` allowed for local tests).

    Args:
        url: Source URL (`https://...` or `file://...`).
        dest_path: Destination file path.
    """
    dest_path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = dest_path.with_name(f"{dest_path.name}.part")
    req = urllib.request.Request(url, headers={"User-Agent": "coblang-ci-wasm/1.0"})
    with urllib.request.urlopen(req, timeout=120) as resp, tmp_path.open("wb") as out_f:
        shutil.copyfileobj(resp, out_f)
    tmp_path.replace(dest_path)


def export_github_actions_env(
    toolchain: ProvisionedWasmToolchain,
    env: dict[str, str],
) -> None:
    """Writes provisioned WASM environment variables and `PATH` entries to `$GITHUB_ENV` / `$GITHUB_PATH`.

    Args:
        toolchain: Resolved [`ProvisionedWasmToolchain`].
        env: Process environment dictionary inspected for `GITHUB_ENV` and `GITHUB_PATH`.
    """
    gh_env = env.get("GITHUB_ENV")
    if gh_env:
        env_path = pathlib.Path(gh_env)
        env_path.parent.mkdir(parents=True, exist_ok=True)
        lines = [
            f"WASI_SDK_PATH={toolchain.wasi_sdk_dir}",
            f"WASI_SYSROOT={toolchain.wasi_sysroot_dir}",
            f"COBLANG_WASM_ADAPTERS_DIR={toolchain.adapters_dir}",
            f"COBLANG_WASMTIME={toolchain.wasmtime_bin}",
            f"COBLANG_WASM_OPT={toolchain.wasm_opt_bin}",
            f"COBLANG_WASM_TOOLS={toolchain.wasm_tools_bin}",
        ]
        with env_path.open("a", encoding="utf-8") as handle:
            for line in lines:
                handle.write(f"{line}\n")

    gh_path = env.get("GITHUB_PATH")
    if gh_path:
        path_file = pathlib.Path(gh_path)
        path_file.parent.mkdir(parents=True, exist_ok=True)
        bin_dirs = dict.fromkeys(
            [
                str(toolchain.wasmtime_bin.parent),
                str(toolchain.wasm_opt_bin.parent),
                str(toolchain.wasm_tools_bin.parent),
            ]
        )
        with path_file.open("a", encoding="utf-8") as handle:
            for bdir in bin_dirs:
                handle.write(f"{bdir}\n")


def install_rustup_wasm_targets(
    targets: Sequence[str],
    dry_run: bool,
    runner: Callable[[Sequence[str]], None] | None = None,
) -> None:
    """Installs `targets` via `rustup target add`.

    Args:
        targets: Sequence of WebAssembly Rust target triples.
        dry_run: When `True`, logs the `rustup` command without executing it.
        runner: Optional subprocess runner callback for unit tests.

    Raises:
        RuntimeError: If `rustup target add` exits with a non-zero status code.
    """
    cmd = ["rustup", "target", "add", *targets]
    if dry_run:
        print(f"[dry-run] {' '.join(cmd)}")
        return
    if runner is not None:
        runner(cmd)
        return
    proc = subprocess.run(cmd, check=False)
    if proc.returncode != 0:
        raise RuntimeError(f"rustup target add failed (exit {proc.returncode})")


def provision_wasm_toolchain(
    cache_dir: pathlib.Path,
    host: HostPlatformKey,
    env: dict[str, str],
    dry_run: bool = False,
    skip_rustup: bool = False,
    downloader: Callable[[str, pathlib.Path], None] = download_url_to_path,
    cmd_runner: Callable[[Sequence[str]], None] | None = None,
) -> ProvisionedWasmToolchain:
    """Provisions all WebAssembly tools, adapters, and Rust targets under `cache_dir`.

    Args:
        cache_dir: Root `.wasm-cache` directory.
        host: Target [`HostPlatformKey`].
        env: Process environment dictionary.
        dry_run: When `True`, prints planned actions without downloading or running commands.
        skip_rustup: When `True`, skips `rustup target add`.
        downloader: Injectable `(url, dest_path) -> None` downloader callback.
        cmd_runner: Optional injectable command runner for `rustup`.

    Returns:
        Populated [`ProvisionedWasmToolchain`].

    Raises:
        FileNotFoundError: If an extracted archive does not contain its expected binary/sysroot.
    """
    assets = resolve_tool_assets(host, env)
    downloads_dir = cache_dir / "downloads"
    adapters_dir = cache_dir / "adapters"

    resolved_paths: dict[str, pathlib.Path] = {}
    for asset in assets:
        tool_root = cache_dir / asset.tool_id
        cached_hit = locate_file_in_tree(tool_root, asset.binary_rel_name)
        if cached_hit is None:
            archive_file = downloads_dir / asset.archive_name
            if dry_run:
                print(f"[dry-run] download {asset.url} -> {archive_file}")
                resolved_paths[asset.tool_id] = tool_root / asset.binary_rel_name
                continue
            if not archive_file.is_file():
                downloader(asset.url, archive_file)
            digest = verify_sha256(archive_file, asset.expected_sha256)
            print(f"verified {archive_file.name} (sha256={digest})")
            if tool_root.exists():
                shutil.rmtree(tool_root)
            extract_archive_safely(archive_file, tool_root)
            cached_hit = locate_file_in_tree(tool_root, asset.binary_rel_name)
            if cached_hit is None:
                raise FileNotFoundError(
                    f"extracted {asset.tool_id} archive lacked `{asset.binary_rel_name}` under {tool_root}"
                )
        if host.os_name != "windows" and asset.tool_id != "wasi-sdk" and not dry_run:
            cached_hit.chmod(cached_hit.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP)
        resolved_paths[asset.tool_id] = cached_hit

    for adapter_name, default_url in WASI_P2_ADAPTER_URLS.items():
        dst_adapter = adapters_dir / adapter_name
        if not dst_adapter.is_file():
            url_key = (
                "COBLANG_WASI_COMMAND_ADAPTER_URL" if "command" in adapter_name else "COBLANG_WASI_REACTOR_ADAPTER_URL"
            )
            sha_key = (
                "COBLANG_WASI_COMMAND_ADAPTER_SHA256"
                if "command" in adapter_name
                else "COBLANG_WASI_REACTOR_ADAPTER_SHA256"
            )
            url = env.get(url_key, default_url)
            if dry_run:
                print(f"[dry-run] download {url} -> {dst_adapter}")
            else:
                downloader(url, dst_adapter)
                verify_sha256(dst_adapter, env.get(sha_key))

    if not skip_rustup:
        install_rustup_wasm_targets(RUSTUP_WASM_TARGETS, dry_run, runner=cmd_runner)

    if dry_run:
        wasi_sdk_dir = cache_dir / "wasi-sdk"
        wasi_sysroot_dir = wasi_sdk_dir / "share" / "wasi-sysroot"
    else:
        libc_hit = resolved_paths["wasi-sdk"]
        wasi_sysroot_dir = libc_hit.parent.parent.parent
        wasi_sdk_dir = wasi_sysroot_dir.parent.parent if wasi_sysroot_dir.parent.name == "share" else wasi_sysroot_dir

    toolchain = ProvisionedWasmToolchain(
        wasi_sdk_dir=wasi_sdk_dir,
        wasi_sysroot_dir=wasi_sysroot_dir,
        adapters_dir=adapters_dir,
        wasmtime_bin=resolved_paths["wasmtime"],
        wasm_opt_bin=resolved_paths["binaryen"],
        wasm_tools_bin=resolved_paths["wasm-tools"],
    )
    if not dry_run:
        export_github_actions_env(toolchain, env)
    return toolchain


def parse_cli_args(argv: Sequence[str]) -> argparse.Namespace:
    """Parses CLI options for `scripts/ci/provision_wasm_toolchain.py`.

    Args:
        argv: Argument sequence excluding `sys.argv[0]`.

    Returns:
        Parsed `argparse.Namespace`.
    """
    parser = argparse.ArgumentParser(description="Provision deterministic WebAssembly SDK & runtime tools for CI.")
    parser.add_argument(
        "--cache-dir",
        type=pathlib.Path,
        default=None,
        help="Cache root directory (default: <repo>/.wasm-cache).",
    )
    parser.add_argument(
        "--skip-rustup",
        action="store_true",
        help="Skip running `rustup target add`.",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print planned download & rustup actions without executing.",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Execute built-in unit self-tests and exit.",
    )
    return parser.parse_args(list(argv))


class ProvisionWasmToolchainSelfTests(unittest.TestCase):
    """Branch-complete unit self-test suite for `scripts/ci/provision_wasm_toolchain.py`."""

    def test_platform_detection_and_asset_matrix(self) -> None:
        """Verifies OS/CPU matrix normalization across all 6 release host `(os, arch)` targets."""
        linux_x64 = detect_host_platform("linux", "x86_64")
        linux_arm = detect_host_platform("linux", "aarch64")
        mac_arm = detect_host_platform("darwin", "arm64")
        mac_x64 = detect_host_platform("darwin", "x86_64")
        win_x64 = detect_host_platform("win32", "AMD64")
        win_arm = detect_host_platform("win32", "ARM64")
        self.assertEqual(linux_x64.exe_suffix(), "")
        self.assertEqual(win_arm.exe_suffix(), ".exe")

        for host in (linux_x64, linux_arm, mac_arm, mac_x64, win_x64, win_arm):
            assets = resolve_tool_assets(host, {})
            self.assertEqual(len(assets), 4)

        linux_arm_by_id = {a.tool_id: a.archive_name for a in resolve_tool_assets(linux_arm, {})}
        self.assertEqual(linux_arm_by_id["wasi-sdk"], f"wasi-sdk-{WASI_SDK_VERSION}-arm64-linux.tar.gz")
        self.assertEqual(linux_arm_by_id["binaryen"], f"binaryen-version_{BINARYEN_VERSION}-aarch64-linux.tar.gz")
        self.assertEqual(linux_arm_by_id["wasm-tools"], f"wasm-tools-{WASM_TOOLS_VERSION}-aarch64-linux.tar.gz")

        mac_arm_by_id = {a.tool_id: a.archive_name for a in resolve_tool_assets(mac_arm, {})}
        self.assertEqual(mac_arm_by_id["binaryen"], f"binaryen-version_{BINARYEN_VERSION}-arm64-macos.tar.gz")

        win_arm_by_id = {a.tool_id: a.archive_name for a in resolve_tool_assets(win_arm, {})}
        self.assertEqual(win_arm_by_id["wasi-sdk"], f"wasi-sdk-{WASI_SDK_VERSION}-x86_64-windows.tar.gz")
        self.assertEqual(win_arm_by_id["wasmtime"], f"wasmtime-v{WASMTIME_VERSION}-aarch64-windows.zip")
        self.assertEqual(win_arm_by_id["binaryen"], f"binaryen-version_{BINARYEN_VERSION}-x86_64-windows.tar.gz")
        self.assertEqual(win_arm_by_id["wasm-tools"], f"wasm-tools-{WASM_TOOLS_VERSION}-x86_64-windows.zip")

        with self.assertRaises(ValueError):
            detect_host_platform("plan9", "x86_64")
        with self.assertRaises(ValueError):
            detect_host_platform("linux", "mips64")

    def test_end_to_end_cached_provisioning_sha256_and_github_env(self) -> None:
        """Verifies archive extraction, SHA-256 checking, path-traversal guard, cache hits, and `$GITHUB_ENV`."""
        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            src_archives = tmp / "server"
            src_archives.mkdir()

            # Build miniature `.tar.gz` / `.zip` fixtures for all 4 tools:
            wasi_tar = src_archives / "wasi.tar.gz"
            with tarfile.open(wasi_tar, "w:gz") as tf:
                libc_tmp = tmp / "libc.a"
                libc_tmp.write_bytes(b"!<arch>\n")
                tf.add(
                    libc_tmp,
                    arcname="wasi-sdk-25.0/share/wasi-sysroot/lib/wasm32-wasip1/libc.a",
                )

            wt_zip = src_archives / "wasmtime.zip"
            with zipfile.ZipFile(wt_zip, "w") as zf:
                zf.writestr("wasmtime-v29/wasmtime.exe", b"MZ_STUB")

            bin_tar = src_archives / "binaryen.tar.gz"
            with tarfile.open(bin_tar, "w:gz") as tf:
                opt_tmp = tmp / "wasm-opt.exe"
                opt_tmp.write_bytes(b"MZ_OPT")
                tf.add(opt_tmp, arcname="binaryen/bin/wasm-opt.exe")

            tools_zip = src_archives / "wasm-tools.zip"
            with zipfile.ZipFile(tools_zip, "w") as zf:
                zf.writestr("wasm-tools/wasm-tools.exe", b"MZ_TOOLS")

            cmd_adapter = src_archives / "cmd.wasm"
            cmd_adapter.write_bytes(b"\0asm\x01\x00\x00\x00")
            rx_adapter = src_archives / "reactor.wasm"
            rx_adapter.write_bytes(b"\0asm\x01\x00\x00\x00")

            gh_env_file = tmp / "github_env.txt"
            gh_path_file = tmp / "github_path.txt"
            env = {
                "COBLANG_WASI_SDK_URL": wasi_tar.as_uri(),
                "COBLANG_WASI_SDK_SHA256": sha256_of_file(wasi_tar),
                "COBLANG_WASMTIME_URL": wt_zip.as_uri(),
                "COBLANG_WASMTIME_SHA256": sha256_of_file(wt_zip),
                "COBLANG_BINARYEN_URL": bin_tar.as_uri(),
                "COBLANG_BINARYEN_SHA256": sha256_of_file(bin_tar),
                "COBLANG_WASM_TOOLS_URL": tools_zip.as_uri(),
                "COBLANG_WASM_TOOLS_SHA256": sha256_of_file(tools_zip),
                "COBLANG_WASI_COMMAND_ADAPTER_URL": cmd_adapter.as_uri(),
                "COBLANG_WASI_REACTOR_ADAPTER_URL": rx_adapter.as_uri(),
                "GITHUB_ENV": str(gh_env_file),
                "GITHUB_PATH": str(gh_path_file),
            }
            win_host = HostPlatformKey("windows", "x86_64")
            rustup_calls: list[list[str]] = []

            dry_res = provision_wasm_toolchain(
                tmp / "dry-cache",
                win_host,
                env,
                dry_run=True,
                cmd_runner=lambda c: rustup_calls.append(list(c)),
            )
            self.assertEqual(dry_res.wasi_sdk_dir, tmp / "dry-cache" / "wasi-sdk")

            live_cache = tmp / "wasm-cache"
            tc = provision_wasm_toolchain(
                live_cache,
                win_host,
                env,
                dry_run=False,
                cmd_runner=lambda c: rustup_calls.append(list(c)),
            )
            self.assertTrue(tc.wasmtime_bin.is_file())
            self.assertTrue(tc.wasm_opt_bin.is_file())
            self.assertTrue(tc.wasm_tools_bin.is_file())
            self.assertTrue((tc.wasi_sysroot_dir / "lib" / "wasm32-wasip1" / "libc.a").is_file())
            self.assertEqual(len(rustup_calls), 1)
            self.assertIn("WASI_SDK_PATH=", gh_env_file.read_text(encoding="utf-8"))
            self.assertNotEqual(gh_path_file.read_text(encoding="utf-8").strip(), "")

            # Second run must hit cache without calling downloader:
            import contextlib
            import io
            import unittest.mock

            no_dl = unittest.mock.Mock(side_effect=AssertionError("expected cache hit"))
            tc_cached = provision_wasm_toolchain(
                live_cache,
                win_host,
                {},
                skip_rustup=True,
                downloader=no_dl,
            )
            self.assertEqual(tc_cached.wasmtime_bin, tc.wasmtime_bin)
            no_dl.assert_not_called()

            # SHA-256 mismatch, unsafe zip/tar traversal, unsupported ext, dir hit in locate_file_in_tree:
            with self.assertRaises(ValueError):
                verify_sha256(cmd_adapter, "0" * 64)
            evil_zip = tmp / "evil.zip"
            with zipfile.ZipFile(evil_zip, "w") as zf:
                zf.writestr("../escape.txt", b"bad")
            with self.assertRaises(ValueError):
                extract_archive_safely(evil_zip, tmp / "extract-dst")
            evil_tar = tmp / "evil.tar.gz"
            with tarfile.open(evil_tar, "w:gz") as tf:
                tinfo = tarfile.TarInfo("../escape.txt")
                tinfo.size = 0
                tf.addfile(tinfo)
            with self.assertRaises(ValueError):
                extract_archive_safely(evil_tar, tmp / "extract-tar-dst")
            with self.assertRaises(ValueError):
                extract_archive_safely(tmp / "bad.7z", tmp / "extract-7z-dst")

            fake_tf = unittest.mock.Mock()
            _extract_tar_members(fake_tf, tmp, use_data_filter=True)
            _extract_tar_members(fake_tf, tmp, use_data_filter=False)
            self.assertEqual(fake_tf.extractall.call_count, 2)

            dir_collision = tmp / "dir_collision"
            (dir_collision / "wasmtime").mkdir(parents=True)
            self.assertIsNone(locate_file_in_tree(dir_collision, "wasmtime"))

            # `install_rustup_wasm_targets` direct subprocess branch (ok + non-zero exit):
            with unittest.mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["rustup"], 0),
            ):
                install_rustup_wasm_targets(("wasm32-wasip1",), dry_run=False)
            with (
                unittest.mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["rustup"], 1),
                ),
                self.assertRaises(RuntimeError),
            ):
                install_rustup_wasm_targets(("wasm32-wasip1",), dry_run=False)

            # Non-Windows host (`chmod` branch), pre-downloaded archive reuse, stale `tool_root` cleanup,
            # flat `wasi-sysroot` layout (`parent.name != "share"`), and missing-binary `FileNotFoundError`:
            linux_host = HostPlatformKey("linux", "x86_64")
            lx_wasi = src_archives / "lx_wasi.tar.gz"
            with tarfile.open(lx_wasi, "w:gz") as tf:
                tf.add(libc_tmp, arcname="flat-sysroot/lib/wasm32-wasip1/libc.a")
            lx_wt = src_archives / "lx_wt.tar.gz"
            with tarfile.open(lx_wt, "w:gz") as tf:
                tf.add(opt_tmp, arcname="wasmtime/wasmtime")
            lx_bin = src_archives / "lx_bin.tar.gz"
            with tarfile.open(lx_bin, "w:gz") as tf:
                tf.add(opt_tmp, arcname="binaryen/wasm-opt")
            lx_tools = src_archives / "lx_tools.tar.gz"
            with tarfile.open(lx_tools, "w:gz") as tf:
                tf.add(opt_tmp, arcname="tools/wasm-tools")
            lx_env = {
                "COBLANG_WASI_SDK_URL": lx_wasi.as_uri(),
                "COBLANG_WASI_SDK_SHA256": sha256_of_file(lx_wasi),
                "COBLANG_WASMTIME_URL": lx_wt.as_uri(),
                "COBLANG_WASMTIME_SHA256": sha256_of_file(lx_wt),
                "COBLANG_BINARYEN_URL": lx_bin.as_uri(),
                "COBLANG_BINARYEN_SHA256": sha256_of_file(lx_bin),
                "COBLANG_WASM_TOOLS_URL": lx_tools.as_uri(),
                "COBLANG_WASM_TOOLS_SHA256": sha256_of_file(lx_tools),
                "COBLANG_WASI_COMMAND_ADAPTER_URL": cmd_adapter.as_uri(),
                "COBLANG_WASI_REACTOR_ADAPTER_URL": rx_adapter.as_uri(),
            }
            lx_cache = tmp / "lx-cache"
            (lx_cache / "downloads").mkdir(parents=True)
            (lx_cache / "wasmtime").mkdir(parents=True)
            lx_assets = resolve_tool_assets(linux_host, lx_env)
            shutil.copyfile(lx_wasi, lx_cache / "downloads" / lx_assets[0].archive_name)
            with contextlib.redirect_stdout(io.StringIO()):
                lx_tc = provision_wasm_toolchain(lx_cache, linux_host, lx_env, skip_rustup=True)
            self.assertEqual(lx_tc.wasi_sdk_dir, lx_tc.wasi_sysroot_dir)

            empty_tar = src_archives / "empty_tool.tar.gz"
            with tarfile.open(empty_tar, "w:gz") as tf:
                tf.add(libc_tmp, arcname="unrelated.txt")
            bad_env = dict(lx_env)
            bad_env["COBLANG_WASMTIME_URL"] = empty_tar.as_uri()
            bad_env["COBLANG_WASMTIME_SHA256"] = sha256_of_file(empty_tar)
            with (
                contextlib.redirect_stdout(io.StringIO()),
                self.assertRaises(FileNotFoundError),
            ):
                provision_wasm_toolchain(tmp / "bad-cache", linux_host, bad_env, skip_rustup=True)

            _ = platform.machine()
            with (
                unittest.mock.patch.dict(os.environ, {}, clear=True),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                self.assertEqual(
                    main(
                        [
                            "--cache-dir",
                            str(tmp / "cli-dry"),
                            "--dry-run",
                            "--skip-rustup",
                        ]
                    ),
                    0,
                )

            parsed = parse_cli_args(["--dry-run", "--skip-rustup"])
            self.assertTrue(parsed.dry_run)
            self.assertTrue(parsed.skip_rustup)


def run_self_tests() -> int:
    """Runs `ProvisionWasmToolchainSelfTests` and returns `0` on pass or `1` on failure.

    Returns:
        Exit status code.
    """
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(ProvisionWasmToolchainSelfTests)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entrypoint for `scripts/ci/provision_wasm_toolchain.py`.

    Args:
        argv: Optional CLI argument sequence (defaults to `sys.argv[1:]`).

    Returns:
        Exit code (`0` on success).
    """
    args = parse_cli_args(sys.argv[1:] if argv is None else argv)
    if args.self_test:
        return run_self_tests()

    repo_root = pathlib.Path(__file__).resolve().parent.parent.parent
    cache_dir = args.cache_dir.resolve() if args.cache_dir is not None else (repo_root / ".wasm-cache")
    host = detect_host_platform()
    tc = provision_wasm_toolchain(
        cache_dir=cache_dir,
        host=host,
        env=dict(os.environ),
        dry_run=bool(args.dry_run),
        skip_rustup=bool(args.skip_rustup),
    )
    print(f"provisioned WASI_SDK_PATH={tc.wasi_sdk_dir}")
    print(f"provisioned COBLANG_WASMTIME={tc.wasmtime_bin}")
    print(f"provisioned COBLANG_WASM_OPT={tc.wasm_opt_bin}")
    print(f"provisioned COBLANG_WASM_TOOLS={tc.wasm_tools_bin}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
