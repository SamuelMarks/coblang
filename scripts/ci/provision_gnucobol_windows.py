#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Provisions GnuCOBOL (`cobc.exe` + `libcob`) on Windows `x86_64` and `ARM64` via MSYS2.

Crucial isolation invariant for MSVC builds:
- `coblang.exe` links native PE/COFF executables using Visual Studio's MSVC `link.exe`
  and Windows SDK libraries (`LIB`). Adding `C:/msys64/ucrt64/bin` or `C:/msys64/usr/bin`
  to the global `PATH` would risk shadowing MSVC `link.exe` with GNU coreutils `/usr/bin/link.exe`.
- Therefore, this script NEVER mutates `$GITHUB_PATH`. Instead, it exports `COBC_BIN`,
  `COBC_EXTRA_PATH`, `COB_CONFIG_DIR`, `COB_COPY_DIR`, and `COB_LIBRARY_PATH` into
  `$GITHUB_ENV`, which `coblang-bench` (`build_oracle_subprocess_env_for_os`) scopes
  exclusively to `cobc` compile and `hyperfine` execution subprocesses.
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
import urllib.request
from collections.abc import Callable, Mapping, Sequence

MSYS2_SFX_URL: str = (
    "https://github.com/msys2/msys2-installer/releases/latest/download/"
    "msys2-base-x86_64-latest.sfx.exe"
)

CommandRunner = Callable[[Sequence[str]], subprocess.CompletedProcess[str]]
Downloader = Callable[[str, pathlib.Path], None]


@dataclasses.dataclass(frozen=True)
class Msys2SubsystemProfile:
    """MSYS2 subsystem layout and package identifiers for a target Windows architecture.

    Attributes:
        arch: Canonical architecture token (`"x64"` or `"arm64"`).
        subsystem_subdir: MSYS2 environment subdirectory (`"ucrt64"` or `"clangarm64"`).
        gnucobol_pkg: Pacman package name providing `cobc.exe` and `libcob`.
        toolchain_pkg: Companion C compiler package required by `cobc.exe` translation.
    """

    arch: str
    subsystem_subdir: str
    gnucobol_pkg: str
    toolchain_pkg: str


MSYS2_PROFILES: dict[str, Msys2SubsystemProfile] = {
    "x64": Msys2SubsystemProfile(
        arch="x64",
        subsystem_subdir="ucrt64",
        gnucobol_pkg="mingw-w64-ucrt-x86_64-gnucobol",
        toolchain_pkg="mingw-w64-ucrt-x86_64-gcc",
    ),
    "arm64": Msys2SubsystemProfile(
        arch="arm64",
        subsystem_subdir="clangarm64",
        gnucobol_pkg="mingw-w64-clang-aarch64-gnucobol",
        toolchain_pkg="mingw-w64-clang-aarch64-clang",
    ),
}


@dataclasses.dataclass(frozen=True)
class WindowsGnucobolSpec:
    """Configuration for Windows MSYS2 GnuCOBOL provisioning.

    Attributes:
        arch: Canonical Windows architecture (`"x64"` or `"arm64"`).
        msys2_root: Root directory of MSYS2 installation (default `C:/msys64`).
        cache_bundle_dir: Optional standalone cache directory staging `bin/`, `lib/`, and `share/`.
        allow_x64_emulation_on_arm64: Permit falling back to `ucrt64` on Windows 11 ARM64 if `clangarm64` mirror lags.
        github_env_file: Optional path to `$GITHUB_ENV` receiving isolated `COBC_*` variables.
    """

    arch: str
    msys2_root: pathlib.Path
    cache_bundle_dir: pathlib.Path | None
    allow_x64_emulation_on_arm64: bool
    github_env_file: pathlib.Path | None


@dataclasses.dataclass(frozen=True)
class ResolvedWindowsCobc:
    """Verified Windows `cobc.exe` paths and isolated `COB_*` runtime directories.

    Attributes:
        cobc_bin: Path to `cobc.exe`.
        bin_dir: Subsystem `bin/` directory containing `cobc.exe`, C compiler, and `libcob` DLLs.
        config_dir: Directory containing `default.conf` (`share/gnucobol/config`).
        copy_dir: Directory containing standard copybooks (`share/gnucobol/copy`).
        include_dir: Subsystem `include/` directory containing `libcob.h` for `COB_CFLAGS`.
        lib_dir: Subsystem `lib/` directory for `COB_LIBRARY_PATH` and `COB_LDFLAGS`.
        c_compiler_bin: Optional companion C compiler (`gcc.exe` or `clang.exe`) for `COB_CC`.
    """

    cobc_bin: pathlib.Path
    bin_dir: pathlib.Path
    config_dir: pathlib.Path
    copy_dir: pathlib.Path
    include_dir: pathlib.Path
    lib_dir: pathlib.Path
    c_compiler_bin: pathlib.Path | None


def normalize_windows_arch(raw_arch: str) -> str:
    """Normalizes CLI architecture strings to `"x64"` or `"arm64"`.

    Args:
        raw_arch: Candidate architecture string (`"x64"`, `"x86_64"`, `"arm64"`, `"aarch64"`).

    Returns:
        Canonical `"x64"` or `"arm64"`.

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
        cmd: Command argument sequence.

    Returns:
        Completed subprocess result.
    """
    return subprocess.run(list(cmd), capture_output=True, text=True, check=False)


def default_file_downloader(url: str, dest: pathlib.Path) -> None:
    """Downloads an HTTPS `url` to `dest` with a 300-second timeout.

    Args:
        url: HTTPS archive URL to fetch.
        dest: Destination file path on disk.
    """
    req = urllib.request.Request(
        url, headers={"User-Agent": "coblang-win-gnucobol-provisioner/0.1"}
    )
    with urllib.request.urlopen(req, timeout=300) as resp, dest.open("wb") as out:
        shutil.copyfileobj(resp, out)


def bootstrap_msys2_root(
    msys2_root: pathlib.Path,
    runner: CommandRunner,
    downloader: Downloader = default_file_downloader,
) -> bool:
    """Ensures `msys2_root` contains `usr/bin/pacman.exe`, bootstrapping MSYS2 SFX if absent.

    Windows Server 2025 (`windows-latest`) and Windows 11 ARM64 (`windows-11-arm`) runners may
    not ship a pre-populated `C:/msys64`. Downloading and extracting `msys2-base-x86_64-latest.sfx.exe`
    privately avoids mutating global `$GITHUB_PATH` so GNU `/usr/bin/link.exe` never shadows MSVC.

    Args:
        msys2_root: Desired MSYS2 root directory (typically `C:/msys64`).
        runner: Subprocess execution callback.
        downloader: File download callback `(url, dest)`.

    Returns:
        `True` if `usr/bin/pacman.exe` is present and ready under `msys2_root`.
    """
    pacman_exe = msys2_root / "usr" / "bin" / "pacman.exe"
    if pacman_exe.is_file():
        return True
    with tempfile.TemporaryDirectory(prefix="msys2_bootstrap_") as tmp_str:
        sfx_exe = pathlib.Path(tmp_str) / "msys2-base-x86_64-latest.sfx.exe"
        downloader(MSYS2_SFX_URL, sfx_exe)
        msys2_root.parent.mkdir(parents=True, exist_ok=True)
        extract = runner([str(sfx_exe), "-y", f"-o{msys2_root.parent}"])
        if extract.returncode != 0:
            return False
        default_extracted = msys2_root.parent / "msys64"
        if (
            msys2_root.name.lower() != "msys64"
            and default_extracted.is_dir()
            and not msys2_root.exists()
        ):
            shutil.move(str(default_extracted), str(msys2_root))
        bash_exe = msys2_root / "usr" / "bin" / "bash.exe"
        if bash_exe.is_file():
            runner(
                [
                    str(bash_exe),
                    "-lc",
                    "pacman-key --init && pacman-key --populate msys2",
                ]
            )
    return pacman_exe.is_file()


def inspect_cobc_tree(tree_root: pathlib.Path) -> ResolvedWindowsCobc | None:
    """Inspects an MSYS2 subsystem root (`<msys64>/ucrt64` or cache bundle) for `cobc.exe`.

    Args:
        tree_root: Root directory containing `bin/cobc.exe` and `share/gnucobol/config`.

    Returns:
        `ResolvedWindowsCobc` when complete, or `None` if missing required files.
    """
    bin_dir = tree_root / "bin"
    cobc_exe = bin_dir / "cobc.exe"
    cfg_dir = tree_root / "share" / "gnucobol" / "config"
    copy_dir = tree_root / "share" / "gnucobol" / "copy"
    inc_dir = tree_root / "include"
    lib_dir = tree_root / "lib"
    if not (
        cobc_exe.is_file() and (cfg_dir / "default.conf").is_file() and lib_dir.is_dir()
    ):
        return None
    if (bin_dir / "gcc.exe").is_file() and not (
        (tree_root / "libexec").is_dir() or (lib_dir / "gcc").is_dir()
    ):
        return None
    cc_bin: pathlib.Path | None = None
    for cc_name in ("gcc.exe", "clang.exe"):
        cand_cc = bin_dir / cc_name
        if cand_cc.is_file():
            cc_bin = cand_cc.resolve()
            break
    resolved_inc = inc_dir.resolve() if inc_dir.is_dir() else tree_root.resolve()
    return ResolvedWindowsCobc(
        cobc_bin=cobc_exe.resolve(),
        bin_dir=bin_dir.resolve(),
        config_dir=cfg_dir.resolve(),
        copy_dir=copy_dir.resolve() if copy_dir.is_dir() else cfg_dir.resolve(),
        include_dir=resolved_inc,
        lib_dir=lib_dir.resolve(),
        c_compiler_bin=cc_bin,
    )


def install_msys2_profile(
    msys2_root: pathlib.Path, profile: Msys2SubsystemProfile, runner: CommandRunner
) -> bool:
    """Installs `profile.gnucobol_pkg` and `profile.toolchain_pkg` via MSYS2 `pacman.exe -Sy`.

    Refreshes `msys2-keyring` first on pre-installed Windows runner images so rotated package
    signing keys never abort `pacman`.

    Args:
        msys2_root: Root directory of MSYS2 (`C:/msys64`).
        profile: Target `Msys2SubsystemProfile`.
        runner: Subprocess execution callback.

    Returns:
        `True` if `pacman` exited `0` and `inspect_cobc_tree` verified `cobc.exe`.
    """
    pacman_exe = msys2_root / "usr" / "bin" / "pacman.exe"
    if not pacman_exe.is_file():
        return False
    runner([str(pacman_exe), "-Sy", "--needed", "--noconfirm", "msys2-keyring"])
    proc = runner(
        [
            str(pacman_exe),
            "-Sy",
            "--needed",
            "--noconfirm",
            profile.toolchain_pkg,
            profile.gnucobol_pkg,
        ]
    )
    if proc.returncode != 0:
        err_msg = (proc.stderr or proc.stdout).strip()
        if err_msg:
            print(
                f"provision_gnucobol_windows.py: pacman ({profile.arch}) failed: {err_msg}",
                file=sys.stderr,
            )
        return False
    return inspect_cobc_tree(msys2_root / profile.subsystem_subdir) is not None


def sync_bundle_cache(
    src_tree: pathlib.Path, bundle_dir: pathlib.Path
) -> ResolvedWindowsCobc:
    """Copies the full MSYS2 subsystem (`bin`, `lib`, `libexec`, `<triple>`, `include`, `share`, `etc`) into `bundle_dir`.

    Preserving `lib/gcc/` or `libexec/` (`cc1.exe`, `collect2.exe`) and `<triple>/` (`ld.exe`, `lib/ldscripts`)
    ensures `cobc.exe`'s companion `gcc.exe`/`clang.exe` driver works identically after relocation.

    Args:
        src_tree: Source MSYS2 subsystem directory (e.g. `C:/msys64/ucrt64`).
        bundle_dir: Destination cache directory.

    Returns:
        `ResolvedWindowsCobc` rooted at `bundle_dir`.

    Raises:
        RuntimeError: If the synced `bundle_dir` fails `inspect_cobc_tree` validation.
    """
    bundle_dir.mkdir(parents=True, exist_ok=True)
    src_entries = sorted(src_tree.iterdir()) if src_tree.is_dir() else []
    src_names = {entry.name for entry in src_entries}
    for stale in sorted(bundle_dir.iterdir()):
        if stale.name not in src_names:
            if stale.is_dir() and not stale.is_symlink():
                shutil.rmtree(stale)
            else:
                stale.unlink()
    for s_sub in src_entries:
        d_sub = bundle_dir / s_sub.name
        if d_sub.exists():
            if d_sub.is_dir() and not d_sub.is_symlink():
                shutil.rmtree(d_sub)
            else:
                d_sub.unlink()
        if s_sub.is_dir():
            shutil.copytree(s_sub, d_sub, symlinks=False)
        elif s_sub.is_file():
            shutil.copy2(s_sub, d_sub)
    verified = inspect_cobc_tree(bundle_dir)
    if verified is None:
        raise RuntimeError(
            f"synced bundle `{bundle_dir}` is missing cobc.exe, lib/gcc (or libexec/), or default.conf"
        )
    return verified


def export_isolated_cobc_env(
    resolved: ResolvedWindowsCobc, env_file: pathlib.Path | None
) -> list[str]:
    """Formats isolated `COBC_*` and `COB_*` variables (without touching global `GITHUB_PATH`).

    Args:
        resolved: Verified Windows GnuCOBOL installation paths.
        env_file: Optional `$GITHUB_ENV` file path.

    Returns:
        List of `KEY=VALUE` lines exported.
    """
    lines = [
        f"COBC_BIN={resolved.cobc_bin}",
        f"COBC_EXTRA_PATH={resolved.bin_dir}",
        f"COB_CONFIG_DIR={resolved.config_dir}",
        f"COB_COPY_DIR={resolved.copy_dir}",
        f"COB_LIBRARY_PATH={resolved.lib_dir}",
        f"COB_CFLAGS=-I{resolved.include_dir.as_posix()}",
        f"COB_LDFLAGS=-L{resolved.lib_dir.as_posix()}",
        f"COB_LIBS=-L{resolved.lib_dir.as_posix()} -lcob",
    ]
    if resolved.c_compiler_bin is not None:
        lines.append(f"COB_CC={resolved.c_compiler_bin.as_posix()}")
    if env_file is not None:
        env_file.parent.mkdir(parents=True, exist_ok=True)
        with env_file.open("a", encoding="utf-8") as fh:
            for line in lines:
                fh.write(f"{line}\n")
    return lines


def provision_windows_gnucobol(
    spec: WindowsGnucobolSpec,
    runner: CommandRunner,
    downloader: Downloader = default_file_downloader,
) -> ResolvedWindowsCobc:
    """Provisions Windows `cobc.exe` via cache or MSYS2 and exports isolated `COBC_*` env vars.

    Args:
        spec: Validated `WindowsGnucobolSpec`.
        runner: Subprocess execution callback.
        downloader: Archive download callback used when `spec.msys2_root` needs bootstrapping.

    Returns:
        Verified `ResolvedWindowsCobc`.

    Raises:
        RuntimeError: If neither cache nor MSYS2 `pacman` could provision `cobc.exe`.
    """
    if spec.cache_bundle_dir is not None:
        cached = inspect_cobc_tree(spec.cache_bundle_dir)
        if cached is not None:
            export_isolated_cobc_env(cached, spec.github_env_file)
            return cached

    primary = MSYS2_PROFILES[spec.arch]
    candidates: list[Msys2SubsystemProfile] = [primary]
    if spec.arch == "arm64" and spec.allow_x64_emulation_on_arm64:
        candidates.append(MSYS2_PROFILES["x64"])

    bootstrapped = False
    for prof in candidates:
        sub_root = spec.msys2_root / prof.subsystem_subdir
        existing = inspect_cobc_tree(sub_root)
        if existing is None:
            if not bootstrapped:
                bootstrapped = bootstrap_msys2_root(spec.msys2_root, runner, downloader)
            if bootstrapped and install_msys2_profile(spec.msys2_root, prof, runner):
                existing = inspect_cobc_tree(sub_root)
        if existing is not None:
            final_res = (
                sync_bundle_cache(sub_root, spec.cache_bundle_dir)
                if spec.cache_bundle_dir is not None
                else existing
            )
            export_isolated_cobc_env(final_res, spec.github_env_file)
            return final_res

    raise RuntimeError(
        f"failed to provision GnuCOBOL (`cobc.exe`) for `{spec.arch}` under `{spec.msys2_root}`"
    )


def build_spec_from_args(
    argv: Sequence[str], env: Mapping[str, str]
) -> tuple[WindowsGnucobolSpec, bool]:
    """Parses CLI flags and environment variables into `(WindowsGnucobolSpec, self_test)`.

    Args:
        argv: CLI argument sequence excluding `sys.argv[0]`.
        env: Process environment mapping.

    Returns:
        Tuple of `(spec, run_self_test_flag)`.
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--arch", default="x64", help="Target Windows arch (`x64` or `arm64`)."
    )
    parser.add_argument(
        "--msys2-root", default="C:/msys64", help="MSYS2 installation root."
    )
    parser.add_argument(
        "--cache-dir", default=None, help="Optional standalone cache bundle dir."
    )
    parser.add_argument(
        "--no-arm64-x64-fallback",
        action="store_true",
        help="Disallow x64 UCRT64 fallback on Windows 11 ARM64.",
    )
    parser.add_argument(
        "--self-test", action="store_true", help="Run unit self-tests and exit."
    )
    parsed = parser.parse_args(list(argv))

    arch = normalize_windows_arch(str(parsed.arch))
    cache_dir = (
        pathlib.Path(str(parsed.cache_dir)).resolve() if parsed.cache_dir else None
    )
    gh_env_raw = env.get("GITHUB_ENV", "").strip()
    gh_env = pathlib.Path(gh_env_raw) if gh_env_raw else None

    spec = WindowsGnucobolSpec(
        arch=arch,
        msys2_root=pathlib.Path(str(parsed.msys2_root)),
        cache_bundle_dir=cache_dir,
        allow_x64_emulation_on_arm64=not bool(parsed.no_arm64_x64_fallback),
        github_env_file=gh_env,
    )
    return spec, bool(parsed.self_test)


def _seed_fake_cobc_tree(tree: pathlib.Path, with_copy: bool = True) -> None:
    """Creates a synthetic MSYS2 subsystem layout containing `cobc.exe` and `default.conf`.

    Args:
        tree: Subsystem directory root to populate.
        with_copy: Whether to also create `share/gnucobol/copy` and `include/` + `gcc.exe`.
    """
    (tree / "bin").mkdir(parents=True, exist_ok=True)
    (tree / "lib").mkdir(parents=True, exist_ok=True)
    (tree / "share" / "gnucobol" / "config").mkdir(parents=True, exist_ok=True)
    if with_copy:
        (tree / "include").mkdir(parents=True, exist_ok=True)
        (tree / "libexec").mkdir(parents=True, exist_ok=True)
        (tree / "x86_64-w64-mingw32" / "bin").mkdir(parents=True, exist_ok=True)
        (tree / "bin" / "gcc.exe").write_bytes(b"MZ")
        (tree / "libexec" / "cc1.exe").write_bytes(b"MZ")
        (tree / "share" / "gnucobol" / "copy").mkdir(parents=True, exist_ok=True)
    (tree / "bin" / "cobc.exe").write_bytes(b"MZ")
    (tree / "share" / "gnucobol" / "config" / "default.conf").write_text(
        'name: "default"\n', encoding="utf-8"
    )


def run_self_test() -> int:
    """Executes deterministic branch-complete unit tests for `provision_gnucobol_windows`.

    Returns:
        Exit code `0` on success.

    Raises:
        AssertionError: If any self-test assertion fails.
    """
    assert normalize_windows_arch("x86_64") == "x64"
    assert normalize_windows_arch("aarch64") == "arm64"
    import contextlib
    import io
    import unittest
    import unittest.mock

    tc = unittest.TestCase()
    with tc.assertRaises(ValueError):
        normalize_windows_arch("mips")

    assert default_subprocess_runner([sys.executable, "-c", "print(1)"]).returncode == 0

    with tempfile.TemporaryDirectory(prefix="wincobc_selftest_") as tmp_str:
        tmp = pathlib.Path(tmp_str)
        gh_env = tmp / "github.env"

        # 1. Cache bundle hit (with and without `copy`/`include`/`gcc.exe` dir).
        cdir = tmp / "cache_hit"
        _seed_fake_cobc_tree(cdir, with_copy=False)
        spec_hit = WindowsGnucobolSpec("x64", tmp / "msys_empty", cdir, True, gh_env)
        res_hit = provision_windows_gnucobol(spec_hit, default_subprocess_runner)
        assert res_hit.cobc_bin.name == "cobc.exe"
        env_text = gh_env.read_text(encoding="utf-8")
        assert "COBC_EXTRA_PATH=" in env_text
        assert "COB_CFLAGS=-I" in env_text and "COB_LDFLAGS=-L" in env_text
        assert "COB_LIBS=-L" in env_text

        # Incomplete `gcc.exe` tree lacking both `lib/gcc/` and `libexec/` is rejected; MSYS2 UCRT64 `lib/gcc/` layout is accepted.
        incomplete_gcc = tmp / "incomplete_gcc"
        _seed_fake_cobc_tree(incomplete_gcc, with_copy=False)
        (incomplete_gcc / "bin" / "gcc.exe").write_bytes(b"MZ")
        assert inspect_cobc_tree(incomplete_gcc) is None
        (incomplete_gcc / "lib" / "gcc" / "x86_64-w64-mingw32" / "15.2.0").mkdir(
            parents=True
        )
        (
            incomplete_gcc / "lib" / "gcc" / "x86_64-w64-mingw32" / "15.2.0" / "cc1.exe"
        ).write_bytes(b"MZ")
        assert inspect_cobc_tree(incomplete_gcc) is not None

        # 2. Pacman install on ARM64 falling back to UCRT64 x64 + syncing full bundle cache.
        msys = tmp / "msys64"
        assert not install_msys2_profile(
            tmp / "missing_msys", MSYS2_PROFILES["x64"], default_subprocess_runner
        )
        (msys / "usr" / "bin").mkdir(parents=True)
        (msys / "usr" / "bin" / "pacman.exe").write_bytes(b"MZ")
        assert not install_msys2_profile(
            msys,
            MSYS2_PROFILES["x64"],
            lambda cmd: subprocess.CompletedProcess(list(cmd), 1, "", ""),
        )
        synced_cache = tmp / "synced_cache"
        (synced_cache / "bin").mkdir(parents=True)
        (synced_cache / "stale_dir").mkdir(parents=True)
        (synced_cache / "stale_root.txt").write_text("old", encoding="utf-8")
        (synced_cache / "root_marker.txt").write_text("existing_file", encoding="utf-8")
        (synced_cache / "bin" / "stale.txt").write_text("old", encoding="utf-8")

        def pacman_x64_only(cmd: Sequence[str]) -> subprocess.CompletedProcess[str]:
            """Simulates MSYS2 `pacman.exe` failing on `clang-aarch64` and succeeding on `ucrt64`.

            Args:
                cmd: Command token sequence.

            Returns:
                Simulated `CompletedProcess`.
            """
            assert "-Sy" in cmd
            if cmd[-1] == "msys2-keyring":
                return subprocess.CompletedProcess(list(cmd), 0, "keyring ok", "")
            if any("clang-aarch64" in tok for tok in cmd):
                return subprocess.CompletedProcess(list(cmd), 1, "", "mirror 404")
            _seed_fake_cobc_tree(msys / "ucrt64", with_copy=True)
            (msys / "ucrt64" / "root_marker.txt").write_text("ok", encoding="utf-8")
            (msys / "ucrt64" / "dangling_link").symlink_to(tmp / "nonexistent_target")
            return subprocess.CompletedProcess(list(cmd), 0, "installed", "")

        gh_env_arm = tmp / "github_arm.env"
        spec_arm = WindowsGnucobolSpec("arm64", msys, synced_cache, True, gh_env_arm)
        res_arm = provision_windows_gnucobol(spec_arm, pacman_x64_only)
        assert (
            res_arm.cobc_bin.is_file()
            and (synced_cache / "libexec" / "cc1.exe").is_file()
            and (synced_cache / "x86_64-w64-mingw32" / "bin").is_dir()
            and (synced_cache / "root_marker.txt").is_file()
            and not (synced_cache / "stale_dir").exists()
            and not (synced_cache / "stale_root.txt").exists()
            and not (synced_cache / "bin" / "stale.txt").exists()
        )
        assert "COB_CC=" in gh_env_arm.read_text(encoding="utf-8")

        # 3. Direct pre-installed subsystem without cache_bundle_dir.
        spec_direct = WindowsGnucobolSpec("x64", msys, None, False, None)
        assert provision_windows_gnucobol(
            spec_direct, default_subprocess_runner
        ).cobc_bin.is_file()

        # 4. Bootstrap MSYS2 SFX when C:/msys64 is absent, plus failed bootstrap / broken sync errors.
        boot_parent = tmp / "fresh_host"
        custom_msys = boot_parent / "custom_msys"

        def mock_sfx_dl(_url: str, dest: pathlib.Path) -> None:
            """Writes a stub MSYS2 self-extracting archive payload to `dest`.

            Args:
                _url: Ignored source URL.
                dest: Destination SFX binary path.
            """
            dest.write_bytes(b"SFX")

        def mock_sfx_runner(cmd: Sequence[str]) -> subprocess.CompletedProcess[str]:
            """Simulates MSYS2 SFX extraction and subsequent `pacman.exe` installation.

            Args:
                cmd: Command token sequence.

            Returns:
                Simulated `CompletedProcess`.
            """
            if any(tok.startswith("-o") for tok in cmd):
                extracted = boot_parent / "msys64"
                (extracted / "usr" / "bin").mkdir(parents=True, exist_ok=True)
                (extracted / "usr" / "bin" / "pacman.exe").write_bytes(b"MZ")
                (extracted / "usr" / "bin" / "bash.exe").write_bytes(b"MZ")
                return subprocess.CompletedProcess(list(cmd), 0, "", "")
            if cmd[0].endswith("pacman.exe") and cmd[-1] != "msys2-keyring":
                _seed_fake_cobc_tree(custom_msys / "ucrt64", with_copy=True)
            return subprocess.CompletedProcess(list(cmd), 0, "", "")

        boot_res = provision_windows_gnucobol(
            WindowsGnucobolSpec("x64", custom_msys, None, False, None),
            mock_sfx_runner,
            mock_sfx_dl,
        )
        assert boot_res.cobc_bin.is_file()

        dl_dest = tmp / "dl_payload.bin"
        with unittest.mock.patch(
            "urllib.request.urlopen",
            return_value=contextlib.closing(io.BytesIO(b"PAYLOAD")),
        ):
            default_file_downloader("https://example.invalid/msys.exe", dl_dest)
        assert dl_dest.read_bytes() == b"PAYLOAD"

        default_msys = tmp / "default_boot" / "msys64"

        def mock_default_boot_runner(
            cmd: Sequence[str],
        ) -> subprocess.CompletedProcess[str]:
            """Simulates SFX extraction directly into `<parent>/msys64` without `bash.exe`.

            Args:
                cmd: Command token sequence.

            Returns:
                Simulated `CompletedProcess`.
            """
            (default_msys / "usr" / "bin").mkdir(parents=True, exist_ok=True)
            (default_msys / "usr" / "bin" / "pacman.exe").write_bytes(b"MZ")
            return subprocess.CompletedProcess(list(cmd), 0, "", "")

        assert bootstrap_msys2_root(default_msys, mock_default_boot_runner, mock_sfx_dl)

        with tc.assertRaises(RuntimeError):
            provision_windows_gnucobol(
                WindowsGnucobolSpec("arm64", tmp / "no_msys", None, False, None),
                lambda c: subprocess.CompletedProcess(list(c), 1, "", "sfx fail"),
                mock_sfx_dl,
            )

        with tc.assertRaises(RuntimeError):
            sync_bundle_cache(tmp / "no_msys", tmp / "bad_sync")

        with (
            unittest.mock.patch.dict(os.environ, {}, clear=True),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            assert main(["--arch", "x64", "--cache-dir", str(cdir)]) == 0
        with (
            unittest.mock.patch.dict(os.environ, {}, clear=True),
            contextlib.redirect_stderr(io.StringIO()),
        ):
            assert main(["--arch", "mips"]) == 1

        parsed_spec, is_st = build_spec_from_args(
            [
                "--arch",
                "arm64",
                "--cache-dir",
                str(cdir),
                "--no-arm64-x64-fallback",
                "--self-test",
            ],
            {"GITHUB_ENV": str(gh_env)},
        )
        assert (
            is_st
            and parsed_spec.arch == "arm64"
            and not parsed_spec.allow_x64_emulation_on_arm64
        )

    print("provision_gnucobol_windows.py: self-test passed.")
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point for Windows MSYS2 GnuCOBOL provisioning.

    Args:
        argv: Optional CLI argument sequence excluding `sys.argv[0]`.

    Returns:
        Exit status (`0` on success, `1` on failure).
    """
    raw = sys.argv[1:] if argv is None else argv
    try:
        spec, is_self_test = build_spec_from_args(raw, os.environ)
        if is_self_test:
            return run_self_test()
        resolved = provision_windows_gnucobol(spec, default_subprocess_runner)
        print(f"==> Provisioned Windows GnuCOBOL: {resolved.cobc_bin}")
    except (OSError, ValueError, RuntimeError) as exc:
        print(f"provision_gnucobol_windows.py: error: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
