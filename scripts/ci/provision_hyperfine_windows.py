#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Provisions SHA-256-verified native `hyperfine 2.0.0` on Windows `x86_64` and `ARM64`.

Updated Windows 11 ARM64 GitHub Actions runner images (`20261207+`, Git for Windows
`2.56.1.windows.2`) no longer ship `unzip.exe` on Git Bash's `PATH`, breaking shell-based
`.zip` installers such as `taiki-e/install-action@hyperfine` (which also downloaded x64
binaries on ARM64). This pure-Python provisioner downloads the native `x86_64` or `aarch64`
`hyperfine` `.zip` release asset, verifies its pinned SHA-256 digest via `hashlib`, and
extracts `hyperfine.exe` directly via stdlib `zipfile` with zero external shell dependencies.
"""

from __future__ import annotations

import argparse
import dataclasses
import hashlib
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import zipfile
from collections.abc import Callable, Sequence

HYPERFINE_VERSION: str = "2.0.0"

CommandRunner = Callable[[Sequence[str]], subprocess.CompletedProcess[str]]
Downloader = Callable[[str, pathlib.Path], None]


@dataclasses.dataclass(frozen=True)
class HyperfineReleaseAsset:
    """Pinned Windows `hyperfine` release archive metadata and SHA-256 digest.

    Attributes:
        arch: Canonical Windows architecture (`"x64"` or `"arm64"`).
        target_triple: Rust target triple in the upstream release filename.
        sha256_hex: Lowercase 64-character hex SHA-256 digest of the `.zip` archive.
    """

    arch: str
    target_triple: str
    sha256_hex: str

    def archive_filename(self) -> str:
        """Returns the upstream `.zip` archive filename for this target architecture.

        Returns:
            Filename string such as `"hyperfine-v2.0.0-aarch64-pc-windows-msvc.zip"`.
        """
        return f"hyperfine-v{HYPERFINE_VERSION}-{self.target_triple}.zip"

    def download_url(self) -> str:
        """Returns the HTTPS GitHub Releases download URL for this asset.

        Returns:
            HTTPS URL pointing to the pinned `sharkdp/hyperfine` release archive.
        """
        return (
            f"https://github.com/sharkdp/hyperfine/releases/download/"
            f"v{HYPERFINE_VERSION}/{self.archive_filename()}"
        )


HYPERFINE_WINDOWS_ASSETS: dict[str, HyperfineReleaseAsset] = {
    "x64": HyperfineReleaseAsset(
        arch="x64",
        target_triple="x86_64-pc-windows-msvc",
        sha256_hex="3dec51acee1060908e67948838d6bc0a7aacde0774acebfa4afb220dcf0bc078",
    ),
    "arm64": HyperfineReleaseAsset(
        arch="arm64",
        target_triple="aarch64-pc-windows-msvc",
        sha256_hex="c2d2568368d32d0f2a000e604e10cd9fa8d98e2d04cb78f2aa7ab1a8c11b8118",
    ),
}


@dataclasses.dataclass(frozen=True)
class WindowsHyperfineSpec:
    """Configuration for Windows `hyperfine.exe` provisioning.

    Attributes:
        arch: Canonical Windows architecture (`"x64"` or `"arm64"`).
        install_dir: Destination directory receiving `hyperfine.exe` (default `~/.cargo/bin`).
        github_path_file: Optional path to `$GITHUB_PATH` for subsequent workflow steps.
    """

    arch: str
    install_dir: pathlib.Path
    github_path_file: pathlib.Path | None


def normalize_windows_arch(raw_arch: str) -> str:
    """Normalizes CLI architecture strings to `"x64"` or `"arm64"`.

    Args:
        raw_arch: Candidate architecture token (`"x64"`, `"x86_64"`, `"arm64"`, `"aarch64"`).

    Returns:
        Canonical `"x64"` or `"arm64"` token.

    Raises:
        ValueError: If `raw_arch` is not a recognized 64-bit Windows architecture.
    """
    tok = raw_arch.strip().lower()
    if tok in ("x64", "x86_64", "amd64"):
        return "x64"
    if tok in ("arm64", "aarch64"):
        return "arm64"
    raise ValueError(
        f"unsupported Windows architecture `{raw_arch}` (expected x64 or arm64)"
    )


def default_subprocess_runner(cmd: Sequence[str]) -> subprocess.CompletedProcess[str]:
    """Runs `cmd` and captures text stdout/stderr without raising on non-zero exit.

    Args:
        cmd: Command argument sequence to execute.

    Returns:
        Completed subprocess result.
    """
    return subprocess.run(list(cmd), capture_output=True, text=True, check=False)


def default_file_downloader(url: str, dest: pathlib.Path) -> None:
    """Downloads an HTTPS `url` to `dest` with up to 3 retry attempts.

    Args:
        url: HTTPS archive URL to fetch.
        dest: Destination file path on disk.

    Raises:
        RuntimeError: If all download attempts fail.
    """
    last_err: Exception | None = None
    for attempt in range(1, 4):
        try:
            req = urllib.request.Request(
                url,
                headers={"User-Agent": "coblang-win-hyperfine-provisioner/0.1"},
            )
            with (
                urllib.request.urlopen(req, timeout=120) as resp,
                dest.open("wb") as out,
            ):
                shutil.copyfileobj(resp, out)
            return
        except (OSError, urllib.error.URLError) as err:
            last_err = err
            if attempt < 3:
                time.sleep(float(attempt))
    raise RuntimeError(f"failed to download `{url}` after 3 attempts: {last_err}")


def compute_file_sha256(file_path: pathlib.Path) -> str:
    """Computes the lowercase hex SHA-256 digest of `file_path`.

    Args:
        file_path: File on disk to hash.

    Returns:
        Lowercase 64-character hexadecimal SHA-256 digest string.
    """
    digest = hashlib.sha256()
    with file_path.open("rb") as handle:
        while chunk := handle.read(65536):
            digest.update(chunk)
    return digest.hexdigest()


def extract_hyperfine_exe(
    zip_path: pathlib.Path,
    dest_exe: pathlib.Path,
    chmod_executable: bool = os.name != "nt",
) -> None:
    """Extracts `hyperfine.exe` from `zip_path` into `dest_exe` via stdlib `zipfile`.

    Args:
        zip_path: Verified `.zip` archive path.
        dest_exe: Target executable path (`<install_dir>/hyperfine.exe`).
        chmod_executable: Whether to mark the extracted binary `0o755` (`True` on POSIX).

    Raises:
        RuntimeError: If `zip_path` does not contain a `hyperfine.exe` member.
    """
    dest_exe.parent.mkdir(parents=True, exist_ok=True)
    tmp_exe = dest_exe.with_suffix(".exe.part")
    with zipfile.ZipFile(zip_path, "r") as zf:
        member_name: str | None = None
        for info in zf.infolist():
            if (
                not info.is_dir()
                and pathlib.PurePosixPath(info.filename.replace("\\", "/")).name.lower()
                == "hyperfine.exe"
            ):
                member_name = info.filename
                break
        if member_name is None:
            raise RuntimeError(
                f"archive `{zip_path}` contains no `hyperfine.exe` entry"
            )
        with zf.open(member_name, "r") as src, tmp_exe.open("wb") as dst:
            shutil.copyfileobj(src, dst)
    if chmod_executable:
        tmp_exe.chmod(0o755)
    tmp_exe.replace(dest_exe)


def append_github_path(
    install_dir: pathlib.Path, github_path_file: pathlib.Path | None
) -> None:
    """Appends `install_dir` to `$GITHUB_PATH` when provided and not already listed.

    Args:
        install_dir: Directory containing `hyperfine.exe`.
        github_path_file: Optional `$GITHUB_PATH` file path.
    """
    if github_path_file is None:
        return
    resolved = str(install_dir.resolve())
    existing_lines: list[str] = []
    if github_path_file.is_file():
        existing_lines = [
            ln.strip()
            for ln in github_path_file.read_text(encoding="utf-8").splitlines()
            if ln.strip()
        ]
    if resolved not in existing_lines:
        github_path_file.parent.mkdir(parents=True, exist_ok=True)
        with github_path_file.open("a", encoding="utf-8") as handle:
            handle.write(f"{resolved}\n")


def is_usable_hyperfine_v2(exe_path: pathlib.Path, runner: CommandRunner) -> bool:
    """Checks whether `exe_path` exists and reports `hyperfine 2.` via `--version`.

    Args:
        exe_path: Candidate `hyperfine.exe` path.
        runner: Subprocess command runner callback.

    Returns:
        `True` if `exe_path` executes cleanly and reports major version `2` or newer.
    """
    if not exe_path.is_file():
        return False
    proc = runner([str(exe_path), "--version"])
    if proc.returncode != 0:
        return False
    tokens = proc.stdout.strip().split()
    if len(tokens) < 2 or tokens[0].lower() != "hyperfine":
        return False
    major_str = tokens[1].split(".", 1)[0]
    return major_str.isdigit() and int(major_str) >= 2


def provision_windows_hyperfine(
    spec: WindowsHyperfineSpec,
    runner: CommandRunner = default_subprocess_runner,
    downloader: Downloader = default_file_downloader,
) -> pathlib.Path:
    """Ensures a working SHA-256-verified `hyperfine.exe` (`>= 2.0.0`) in `spec.install_dir`.

    Args:
        spec: Provisioning target architecture, install directory, and `$GITHUB_PATH` sink.
        runner: Subprocess command runner used to verify `hyperfine.exe --version`.
        downloader: File downloader callback fetching the pinned `.zip` release archive.

    Returns:
        Verified `hyperfine.exe` path inside `spec.install_dir`.

    Raises:
        RuntimeError: If SHA-256 verification, `.zip` extraction, or `--version` probing fails.
    """
    asset = HYPERFINE_WINDOWS_ASSETS[spec.arch]
    dest_exe = spec.install_dir / "hyperfine.exe"
    if is_usable_hyperfine_v2(dest_exe, runner):
        append_github_path(spec.install_dir, spec.github_path_file)
        return dest_exe

    with tempfile.TemporaryDirectory(prefix="coblang-hyperfine-") as tmp_str:
        zip_path = pathlib.Path(tmp_str) / asset.archive_filename()
        downloader(asset.download_url(), zip_path)
        actual_sha = compute_file_sha256(zip_path)
        if actual_sha != asset.sha256_hex:
            raise RuntimeError(
                f"SHA-256 mismatch for `{asset.archive_filename()}`: "
                f"expected `{asset.sha256_hex}`, got `{actual_sha}`"
            )
        extract_hyperfine_exe(zip_path, dest_exe)

    if not is_usable_hyperfine_v2(dest_exe, runner):
        raise RuntimeError(
            f"installed `{dest_exe}` failed `hyperfine --version` v2+ verification"
        )
    append_github_path(spec.install_dir, spec.github_path_file)
    return dest_exe


def run_self_test() -> int:
    """Executes deterministic unit tests covering all branches of Windows `hyperfine` provisioning.

    Returns:
        Exit status `0` when all assertions succeed.

    Raises:
        AssertionError: If any self-test assertion fails.
    """
    assert normalize_windows_arch("x64") == "x64"
    assert normalize_windows_arch("X86_64") == "x64"
    assert normalize_windows_arch("amd64") == "x64"
    assert normalize_windows_arch("arm64") == "arm64"
    assert normalize_windows_arch("AARCH64") == "arm64"
    import contextlib
    import io
    import unittest
    import unittest.mock

    tc = unittest.TestCase()
    with tc.assertRaises(ValueError):
        normalize_windows_arch("mips64")

    assert default_subprocess_runner([sys.executable, "-c", "print(1)"]).returncode == 0

    with tempfile.TemporaryDirectory() as tmp_str:
        tmp = pathlib.Path(tmp_str)
        fake_zip = tmp / "sample.zip"
        with zipfile.ZipFile(fake_zip, "w") as zf:
            zf.writestr(
                f"hyperfine-v{HYPERFINE_VERSION}-aarch64-pc-windows-msvc/README.md",
                b"doc",
            )
            zf.writestr(
                f"hyperfine-v{HYPERFINE_VERSION}-aarch64-pc-windows-msvc/hyperfine.exe",
                b"MZ-FAKE-HYPERFINE",
            )
        fake_sha = compute_file_sha256(fake_zip)

        # Temporarily swap a synthetic asset record in a local test helper flow.
        orig_arm64 = HYPERFINE_WINDOWS_ASSETS["arm64"]
        HYPERFINE_WINDOWS_ASSETS["arm64"] = HyperfineReleaseAsset(
            arch="arm64",
            target_triple=orig_arm64.target_triple,
            sha256_hex=fake_sha,
        )
        try:
            install_dir = tmp / "cargo_bin"
            gh_path = tmp / "github_path.txt"
            downloads: list[str] = []

            def ok_downloader(url: str, dest: pathlib.Path) -> None:
                """Copies the synthetic `.zip` payload to `dest`.

                Args:
                    url: Requested download URL.
                    dest: Destination archive path.
                """
                downloads.append(url)
                shutil.copyfile(fake_zip, dest)

            def ok_runner(cmd: Sequence[str]) -> subprocess.CompletedProcess[str]:
                """Simulates `hyperfine.exe --version` returning `hyperfine 2.0.0`.

                Args:
                    cmd: Command argv sequence.

                Returns:
                    Synthetic `CompletedProcess` with `hyperfine 2.0.0`.
                """
                return subprocess.CompletedProcess(
                    list(cmd), 0, f"hyperfine {HYPERFINE_VERSION}\n", ""
                )

            spec = WindowsHyperfineSpec(
                arch="arm64",
                install_dir=install_dir,
                github_path_file=gh_path,
            )
            exe = provision_windows_hyperfine(
                spec, runner=ok_runner, downloader=ok_downloader
            )
            assert exe.is_file()
            assert exe.read_bytes() == b"MZ-FAKE-HYPERFINE"
            assert len(downloads) == 1
            assert str(install_dir.resolve()) in gh_path.read_text(encoding="utf-8")

            # Fast-path reuse when `hyperfine 2.x` is already installed does not re-download.
            exe_cached = provision_windows_hyperfine(
                spec, runner=ok_runner, downloader=ok_downloader
            )
            assert exe_cached == exe
            assert len(downloads) == 1

            # Checksum mismatch raises RuntimeError.
            bad_dir = tmp / "bad_sha_bin"
            HYPERFINE_WINDOWS_ASSETS["arm64"] = HyperfineReleaseAsset(
                arch="arm64",
                target_triple=orig_arm64.target_triple,
                sha256_hex="0" * 64,
            )
            with tc.assertRaises(RuntimeError):
                provision_windows_hyperfine(
                    WindowsHyperfineSpec(
                        arch="arm64", install_dir=bad_dir, github_path_file=None
                    ),
                    runner=ok_runner,
                    downloader=ok_downloader,
                )

            # Archive lacking `hyperfine.exe` raises RuntimeError, and both `chmod_executable` arms succeed.
            extract_hyperfine_exe(
                fake_zip, tmp / "with_chmod" / "hyperfine.exe", chmod_executable=True
            )
            extract_hyperfine_exe(
                fake_zip, tmp / "no_chmod" / "hyperfine.exe", chmod_executable=False
            )
            append_github_path(install_dir, None)
            assert not is_usable_hyperfine_v2(
                exe, lambda c: subprocess.CompletedProcess(list(c), 1, "", "")
            )
            assert not is_usable_hyperfine_v2(
                exe, lambda c: subprocess.CompletedProcess(list(c), 0, "other", "")
            )
            empty_zip = tmp / "empty.zip"
            with zipfile.ZipFile(empty_zip, "w") as zf:
                zf.writestr("README.txt", b"no binary")
            with tc.assertRaises(RuntimeError):
                extract_hyperfine_exe(empty_zip, tmp / "out" / "hyperfine.exe")

            # Failing `--version` probe raises RuntimeError.
            HYPERFINE_WINDOWS_ASSETS["arm64"] = HyperfineReleaseAsset(
                arch="arm64",
                target_triple=orig_arm64.target_triple,
                sha256_hex=fake_sha,
            )

            def bad_runner(cmd: Sequence[str]) -> subprocess.CompletedProcess[str]:
                """Simulates an older `hyperfine 1.19.0` or broken binary.

                Args:
                    cmd: Command argv sequence.

                Returns:
                    Synthetic `CompletedProcess` reporting v1.
                """
                return subprocess.CompletedProcess(
                    list(cmd), 0, "hyperfine 1.19.0\n", ""
                )

            with tc.assertRaises(RuntimeError):
                provision_windows_hyperfine(
                    WindowsHyperfineSpec(
                        arch="arm64",
                        install_dir=tmp / "v1_bin",
                        github_path_file=None,
                    ),
                    runner=bad_runner,
                    downloader=ok_downloader,
                )

            dl_ok = tmp / "dl_ok.bin"
            with unittest.mock.patch(
                "urllib.request.urlopen",
                return_value=contextlib.closing(io.BytesIO(b"ZIP")),
            ):
                default_file_downloader("https://example.invalid/hf.zip", dl_ok)
            assert dl_ok.read_bytes() == b"ZIP"
            with (
                unittest.mock.patch(
                    "urllib.request.urlopen", side_effect=OSError("net down")
                ),
                unittest.mock.patch("time.sleep"),
                tc.assertRaises(RuntimeError),
            ):
                default_file_downloader("https://example.invalid/hf.zip", dl_ok)

            with (
                unittest.mock.patch.dict(os.environ, {"GITHUB_PATH": str(gh_path)}),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                assert (
                    main(
                        ["--arch", "arm64", "--install-dir", str(install_dir)],
                        runner=ok_runner,
                    )
                    == 0
                )
        finally:
            HYPERFINE_WINDOWS_ASSETS["arm64"] = orig_arm64

    print("provision_hyperfine_windows.py: self-test passed.")
    return 0


def main(
    argv: Sequence[str] | None = None,
    runner: CommandRunner = default_subprocess_runner,
) -> int:
    """CLI entry point for Windows `hyperfine 2.0.0` provisioning.

    Args:
        argv: Optional CLI argument sequence excluding `sys.argv[0]`.
        runner: Subprocess command runner callback (injectable for self-tests).

    Returns:
        Exit status (`0` on success, `1` on failure).
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--arch",
        default="x64",
        help="Target Windows architecture (`x64` or `arm64`).",
    )
    parser.add_argument(
        "--install-dir",
        type=pathlib.Path,
        default=pathlib.Path.home() / ".cargo" / "bin",
        help="Directory receiving `hyperfine.exe` (default `~/.cargo/bin`).",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run deterministic unit tests and exit.",
    )
    args = parser.parse_args(argv)
    if args.self_test:
        return run_self_test()

    arch = normalize_windows_arch(str(args.arch))
    gh_path_env = os.environ.get("GITHUB_PATH", "").strip()
    spec = WindowsHyperfineSpec(
        arch=arch,
        install_dir=pathlib.Path(args.install_dir),
        github_path_file=pathlib.Path(gh_path_env) if gh_path_env else None,
    )
    exe = provision_windows_hyperfine(spec, runner=runner)
    print(f"Provisioned hyperfine {HYPERFINE_VERSION} ({arch}) at {exe}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
