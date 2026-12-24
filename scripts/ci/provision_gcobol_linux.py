#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Provisions GCC COBOL (`gcobol` + `libgcobol`, GCC 15/16+) on Linux `x86_64` and `aarch64`.

Resolution strategy (designed for `ubuntu-24.04` `x86_64` and `ubuntu-24.04-arm` `aarch64`):
1. Reuses a cached installation under `<prefix>` (default `/opt/gcobol-15-<arch>`) when
   `<prefix>/bin/gcobol` is executable and `libgcobol.so` is present in `<prefix>/lib64`
   or `<prefix>/lib`.
2. Probes system / Ubuntu Toolchain PPA APT packages (`gcobol-15`, `gcobol-16`, `gcobol`)
   when `allow_apt` is enabled.
3. Downloads a prebuilt tarball when `COBLANG_GCOBOL_TARBALL_URL` is provided, or builds
   a minimal single-stage GCC release (`gcc-15.1.0`) configured with
   `--enable-languages=c,c++,cobol --disable-multilib --disable-bootstrap` into `<prefix>`
   for `actions/cache` persistence across CI runs.
4. Exports `GCOBOL_BIN`, `GCOBOL_EXTRA_PATH`, and `GCOBOL_LD_LIBRARY_PATH` into `$GITHUB_ENV`
   so `coblang-bench` executes `gcobol_o2_bin` directly under `hyperfine --shell=none`.
"""

from __future__ import annotations

import argparse
import dataclasses
import os
import pathlib
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
from collections.abc import Callable, Mapping, Sequence

GCC_RELEASE_VERSION: str = "15.1.0"
GCC_SOURCE_TARBALL_URL: str = f"https://ftpmirror.gnu.org/gcc/gcc-{GCC_RELEASE_VERSION}/gcc-{GCC_RELEASE_VERSION}.tar.xz"
APT_CANDIDATE_PACKAGES: tuple[str, ...] = (
    "gcobol-16",
    "gcc-16-gcobol",
    "gcobol-15",
    "gcc-15-gcobol",
    "gcobol",
)
APT_CANDIDATE_BINS: tuple[str, ...] = ("gcobol-16", "gcobol-15", "gcobol")

CommandRunner = Callable[[Sequence[str]], subprocess.CompletedProcess[str]]


@dataclasses.dataclass(frozen=True)
class GcobolProvisionSpec:
    """Validated configuration for Linux `gcobol` provisioning.

    Attributes:
        arch: Canonical Linux architecture (`"x86_64"` or `"aarch64"`).
        prefix: Target cache directory for source/tarball installations.
        allow_apt: Whether to attempt fast APT installation before source build.
        tarball_url: Optional URL to a prebuilt `gcobol` `.tar.gz` / `.tar.xz` archive.
        github_env_file: Optional path to `$GITHUB_ENV` receiving exported variables.
    """

    arch: str
    prefix: pathlib.Path
    allow_apt: bool
    tarball_url: str | None
    github_env_file: pathlib.Path | None


@dataclasses.dataclass(frozen=True)
class GcobolResolvedPaths:
    """Resolved `gcobol` compiler binary and `libgcobol` runtime library directories.

    Attributes:
        gcobol_bin: Absolute path to the verified `gcobol` executable.
        bin_dir: Directory containing `gcobol` and companion GCC driver tools.
        lib_dirs: Ordered directories containing `libgcobol.so` for `GCOBOL_LD_LIBRARY_PATH`.
    """

    gcobol_bin: pathlib.Path
    bin_dir: pathlib.Path
    lib_dirs: tuple[pathlib.Path, ...]


def normalize_linux_arch(raw_arch: str) -> str:
    """Normalizes `uname -m` / CLI architecture tokens to `"x86_64"` or `"aarch64"`.

    Args:
        raw_arch: Raw architecture identifier (e.g. `"x86_64"`, `"amd64"`, `"aarch64"`, `"arm64"`).

    Returns:
        Canonical `"x86_64"` or `"aarch64"` string.

    Raises:
        ValueError: If `raw_arch` is not a supported 64-bit Linux architecture.
    """
    token = raw_arch.strip().lower()
    if token in ("x86_64", "amd64"):
        return "x86_64"
    if token in ("aarch64", "arm64"):
        return "aarch64"
    raise ValueError(
        f"unsupported Linux architecture `{raw_arch}` (expected x86_64 or aarch64)"
    )


def default_subprocess_runner(cmd: Sequence[str]) -> subprocess.CompletedProcess[str]:
    """Executes `cmd` and captures UTF-8 stdout/stderr without raising on non-zero exit.

    Args:
        cmd: Argument vector to spawn.

    Returns:
        Completed subprocess result with text stdout and stderr.
    """
    return subprocess.run(list(cmd), capture_output=True, text=True, check=False)


def inspect_cached_prefix(prefix: pathlib.Path) -> GcobolResolvedPaths | None:
    """Checks whether `prefix` already holds a complete `gcobol` + `libgcobol` installation.

    Args:
        prefix: Candidate installation prefix directory.

    Returns:
        `GcobolResolvedPaths` when verified, or `None` if incomplete.
    """
    cand_bin = prefix / "bin" / "gcobol"
    if not (cand_bin.is_file() and os.access(cand_bin, os.X_OK)):
        return None

    found_libs: list[pathlib.Path] = []
    for sub in ("lib64", "lib"):
        lib_dir = prefix / sub
        if lib_dir.is_dir() and any(lib_dir.glob("libgcobol.so*")):
            found_libs.append(lib_dir.resolve())
    if not found_libs:
        return None

    return GcobolResolvedPaths(
        gcobol_bin=cand_bin.resolve(),
        bin_dir=(prefix / "bin").resolve(),
        lib_dirs=tuple(found_libs),
    )


def _try_apt_install_candidates(
    runner: CommandRunner, search_dirs: Sequence[pathlib.Path]
) -> GcobolResolvedPaths | None:
    """Checks `apt-cache show` and `apt-get install` across `APT_CANDIDATE_PACKAGES`.

    Args:
        runner: Subprocess execution callback.
        search_dirs: Directories searched for installed `gcobol*` binaries.

    Returns:
        `GcobolResolvedPaths` if an APT package installed a runnable `gcobol` binary, else `None`.
    """
    for pkg in APT_CANDIDATE_PACKAGES:
        probe = runner(["apt-cache", "show", pkg])
        if probe.returncode == 0 and "Package:" in probe.stdout:
            install = runner(
                ["sudo", "apt-get", "install", "-y", "--no-install-recommends", pkg]
            )
            if install.returncode == 0:
                for sdir in search_dirs:
                    for bname in APT_CANDIDATE_BINS:
                        cand = sdir / bname
                        if cand.is_file() and os.access(cand, os.X_OK):
                            return discover_system_lib_dirs(cand.resolve(), runner)
    return None


def probe_apt_gcobol(
    runner: CommandRunner, search_dirs: Sequence[pathlib.Path]
) -> GcobolResolvedPaths | None:
    """Attempts to locate or install `gcobol` via Debian/Ubuntu APT or Ubuntu Toolchain PPA.

    Args:
        runner: Subprocess execution callback.
        search_dirs: Directories searched for installed `gcobol*` binaries.

    Returns:
        `GcobolResolvedPaths` if an APT binary is available or installed, else `None`.
    """
    for sdir in search_dirs:
        for bname in APT_CANDIDATE_BINS:
            cand = sdir / bname
            if cand.is_file() and os.access(cand, os.X_OK):
                return discover_system_lib_dirs(cand.resolve(), runner)

    direct = _try_apt_install_candidates(runner, search_dirs)
    if direct is not None:
        return direct

    ppa = runner(["sudo", "add-apt-repository", "-y", "ppa:ubuntu-toolchain-r/test"])
    if (
        ppa.returncode == 0
        and runner(["sudo", "apt-get", "update", "-qq"]).returncode == 0
    ):
        return _try_apt_install_candidates(runner, search_dirs)
    return None


def discover_system_lib_dirs(
    gcobol_bin: pathlib.Path, runner: CommandRunner
) -> GcobolResolvedPaths:
    """Resolves the directory containing `libgcobol.so` via `-print-file-name=libgcobol.so`.

    Args:
        gcobol_bin: Verified `gcobol` binary path.
        runner: Subprocess execution callback.

    Returns:
        `GcobolResolvedPaths` with any discovered `libgcobol.so` parent directory.
    """
    res = runner([str(gcobol_bin), "-print-file-name=libgcobol.so"])
    printed = res.stdout.strip()
    lib_dirs: list[pathlib.Path] = []
    if res.returncode == 0 and printed and printed != "libgcobol.so":
        lib_parent = pathlib.Path(printed).resolve().parent
        if lib_parent.is_dir():
            lib_dirs.append(lib_parent)
    return GcobolResolvedPaths(
        gcobol_bin=gcobol_bin,
        bin_dir=gcobol_bin.parent.resolve(),
        lib_dirs=tuple(lib_dirs),
    )


def unpack_tarball_to_prefix(archive_path: pathlib.Path, prefix: pathlib.Path) -> None:
    """Extracts a prebuilt `gcobol` tarball safely into `prefix` (stripping a single root dir if present).

    Args:
        archive_path: Local `.tar.gz` or `.tar.xz` archive file.
        prefix: Destination installation prefix directory.

    Raises:
        ValueError: If any tar member attempts path traversal outside the staging directory.
    """
    prefix.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="gcobol_unpack_") as tmp_str:
        tmp_dir = pathlib.Path(tmp_str).resolve()
        with tarfile.open(archive_path, mode="r:*") as tf:
            for member in tf.getmembers():
                dest = (tmp_dir / member.name).resolve()
                if tmp_dir not in dest.parents and dest != tmp_dir:
                    raise ValueError(f"unsafe tar path traversal in `{member.name}`")
            tf.extractall(tmp_dir)

        entries = [p for p in tmp_dir.iterdir()]
        src_root = entries[0] if len(entries) == 1 and entries[0].is_dir() else tmp_dir
        for item in src_root.iterdir():
            target = prefix / item.name
            if target.exists():
                if target.is_dir() and not target.is_symlink():
                    shutil.rmtree(target)
                else:
                    target.unlink()
            shutil.move(str(item), str(target))


def build_gcc_cobol_from_source(prefix: pathlib.Path, runner: CommandRunner) -> None:
    """Builds minimal single-stage GCC `c,c++,cobol` (`--disable-bootstrap`) into `prefix`.

    Args:
        prefix: Destination prefix directory.
        runner: Subprocess execution callback.

    Raises:
        RuntimeError: If prerequisite download, `configure`, `make`, or `make install-strip` fails.
    """
    deps = runner(
        [
            "sudo",
            "apt-get",
            "install",
            "-y",
            "--no-install-recommends",
            "build-essential",
            "bison",
            "flex",
            "gawk",
            "libgmp-dev",
            "libmpfr-dev",
            "libmpc-dev",
            "libisl-dev",
            "libxml2-dev",
            "pkg-config",
            "python3",
            "texinfo",
            "xz-utils",
            "zlib1g-dev",
            "libzstd-dev",
        ]
    )
    if deps.returncode != 0:
        raise RuntimeError(f"apt-get build-deps failed: {deps.stderr.strip()}")

    with tempfile.TemporaryDirectory(prefix="gcobol_src_") as tmp_str:
        tmp_dir = pathlib.Path(tmp_str)
        tar_path = tmp_dir / f"gcc-{GCC_RELEASE_VERSION}.tar.xz"
        dl = runner(["curl", "-fsSL", "-o", str(tar_path), GCC_SOURCE_TARBALL_URL])
        if dl.returncode != 0:
            raise RuntimeError(
                f"downloading GCC {GCC_RELEASE_VERSION} failed: {dl.stderr.strip()}"
            )
        ex = runner(["tar", "-xf", str(tar_path), "-C", str(tmp_dir)])
        if ex.returncode != 0:
            raise RuntimeError(f"extracting GCC tarball failed: {ex.stderr.strip()}")
        if tar_path.is_file():
            tar_path.unlink()

        src_dir = tmp_dir / f"gcc-{GCC_RELEASE_VERSION}"
        bld_dir = tmp_dir / "build"
        bld_dir.mkdir(parents=True, exist_ok=True)
        jobs = str(max(1, os.cpu_count() or 2))

        cfg = runner(
            [
                "sh",
                "-c",
                (
                    f'cd "{bld_dir}" && CFLAGS="-O2 -g0" CXXFLAGS="-O2 -g0" "{src_dir}/configure" '
                    f'--prefix="{prefix}" '
                    "--enable-languages=c,c++,cobol "
                    "--disable-multilib "
                    "--disable-bootstrap "
                    "--disable-libsanitizer "
                    "--disable-libvtv "
                    "--disable-libgomp "
                    "--with-system-zlib"
                ),
            ]
        )
        if cfg.returncode != 0:
            raise RuntimeError(f"GCC configure failed: {cfg.stderr.strip()}")

        mk = runner(["make", "-C", str(bld_dir), f"-j{jobs}"])
        if mk.returncode != 0:
            raise RuntimeError(f"GCC make failed: {mk.stderr.strip()}")

        inst = runner(["make", "-C", str(bld_dir), "install-strip"])
        if inst.returncode != 0:
            raise RuntimeError(f"GCC install-strip failed: {inst.stderr.strip()}")


def export_github_env(
    resolved: GcobolResolvedPaths, env_file: pathlib.Path | None
) -> list[str]:
    """Formats and optionally appends `GCOBOL_*` exports to `$GITHUB_ENV`.

    Args:
        resolved: Verified `gcobol` binary and library directories.
        env_file: Optional `$GITHUB_ENV` file path.

    Returns:
        List of `KEY=VALUE` lines exported.
    """
    lines = [
        f"GCOBOL_BIN={resolved.gcobol_bin}",
        f"GCOBOL_EXTRA_PATH={resolved.bin_dir}",
    ]
    if resolved.lib_dirs:
        joined_ld = ":".join(str(p) for p in resolved.lib_dirs)
        lines.append(f"GCOBOL_LD_LIBRARY_PATH={joined_ld}")

    if env_file is not None:
        env_file.parent.mkdir(parents=True, exist_ok=True)
        with env_file.open("a", encoding="utf-8") as fh:
            for line in lines:
                fh.write(f"{line}\n")
    return lines


def provision_gcobol(
    spec: GcobolProvisionSpec,
    runner: CommandRunner,
    search_dirs: Sequence[pathlib.Path],
    downloader: Callable[[str, pathlib.Path], None],
) -> GcobolResolvedPaths:
    """Executes the multi-tier `gcobol` provisioning workflow for `spec`.

    Args:
        spec: Validated `GcobolProvisionSpec`.
        runner: Subprocess execution callback.
        search_dirs: System `PATH` directories searched for APT `gcobol` binaries.
        downloader: Callback downloading `(url, destination_file)`.

    Returns:
        Verified `GcobolResolvedPaths`.

    Raises:
        RuntimeError: If provisioning completes without producing a runnable `gcobol` + `libgcobol`.
    """
    cached = inspect_cached_prefix(spec.prefix)
    if cached is not None:
        export_github_env(cached, spec.github_env_file)
        return cached

    if spec.allow_apt:
        apt_hit = probe_apt_gcobol(runner, search_dirs)
        if apt_hit is not None:
            export_github_env(apt_hit, spec.github_env_file)
            return apt_hit

    if spec.tarball_url is not None:
        with tempfile.TemporaryDirectory(prefix="gcobol_dl_") as dl_tmp:
            archive = pathlib.Path(dl_tmp) / "gcobol.tar.gz"
            downloader(spec.tarball_url, archive)
            unpack_tarball_to_prefix(archive, spec.prefix)
    else:
        build_gcc_cobol_from_source(spec.prefix, runner)

    installed = inspect_cached_prefix(spec.prefix)
    if installed is None:
        raise RuntimeError(
            f"provisioning did not produce executable gcobol + libgcobol.so under `{spec.prefix}`"
        )
    export_github_env(installed, spec.github_env_file)
    return installed


def download_url_to_file(url: str, dest: pathlib.Path) -> None:
    """Downloads an HTTPS URL to `dest`.

    Args:
        url: Source HTTPS URL string.
        dest: Local file path to write.
    """
    with urllib.request.urlopen(url, timeout=300) as resp:
        dest.write_bytes(resp.read())


def build_spec_from_args(
    argv: Sequence[str], env: Mapping[str, str]
) -> tuple[GcobolProvisionSpec, bool]:
    """Parses CLI arguments and environment defaults into `(GcobolProvisionSpec, self_test)`.

    Args:
        argv: CLI argument sequence excluding `sys.argv[0]`.
        env: Process environment mapping.

    Returns:
        Tuple of `(spec, run_self_test_flag)`.
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--arch", default="x86_64", help="Target Linux arch (x86_64 or aarch64)."
    )
    parser.add_argument(
        "--prefix", default=None, help="Cache prefix (default: /opt/gcobol-15-<arch>)."
    )
    parser.add_argument(
        "--no-apt", action="store_true", help="Skip APT package probing."
    )
    parser.add_argument(
        "--tarball-url", default=None, help="Optional prebuilt tarball URL."
    )
    parser.add_argument(
        "--self-test", action="store_true", help="Run unit self-tests and exit."
    )
    parsed = parser.parse_args(list(argv))

    arch = normalize_linux_arch(str(parsed.arch))
    prefix = (
        pathlib.Path(str(parsed.prefix)).resolve()
        if parsed.prefix
        else pathlib.Path(f"/opt/gcobol-15-{arch}")
    )
    tarball_url = parsed.tarball_url or env.get("COBLANG_GCOBOL_TARBALL_URL") or None
    gh_env_raw = env.get("GITHUB_ENV", "").strip()
    gh_env = pathlib.Path(gh_env_raw) if gh_env_raw else None

    spec = GcobolProvisionSpec(
        arch=arch,
        prefix=prefix,
        allow_apt=not bool(parsed.no_apt),
        tarball_url=tarball_url,
        github_env_file=gh_env,
    )
    return spec, bool(parsed.self_test)


def _make_fake_prefix(root: pathlib.Path) -> None:
    """Populates a synthetic executable `bin/gcobol` and `lib64/libgcobol.so` under `root`.

    Args:
        root: Prefix directory to populate.
    """
    (root / "bin").mkdir(parents=True, exist_ok=True)
    (root / "lib64").mkdir(parents=True, exist_ok=True)
    bin_p = root / "bin" / "gcobol"
    bin_p.write_text("#!/bin/sh\necho gcobol 15.1.0\n", encoding="utf-8")
    bin_p.chmod(0o755)
    (root / "lib64" / "libgcobol.so.1").write_bytes(b"ELF")


def run_self_test() -> int:
    """Runs deterministic branch-complete unit tests for `provision_gcobol_linux`.

    Returns:
        Exit code `0` on success.

    Raises:
        AssertionError: If any self-test assertion fails.
    """
    assert normalize_linux_arch("amd64") == "x86_64"
    assert normalize_linux_arch("ARM64") == "aarch64"
    import contextlib
    import io
    import unittest
    import unittest.mock

    tc = unittest.TestCase()
    with tc.assertRaises(ValueError):
        normalize_linux_arch("sparc")

    echo_res = default_subprocess_runner([sys.executable, "-c", "print('ok')"])
    assert echo_res.returncode == 0

    with tempfile.TemporaryDirectory(prefix="gcobol_selftest_") as tmp_str:
        tmp = pathlib.Path(tmp_str)
        gh_env = tmp / "github.env"

        # 1. Cache miss when empty or missing libgcobol.so, then cache hit when complete.
        p1 = tmp / "cached_prefix"
        assert inspect_cached_prefix(p1) is None
        (p1 / "bin").mkdir(parents=True)
        (p1 / "bin" / "gcobol").write_text("#!/bin/sh\n", encoding="utf-8")
        (p1 / "bin" / "gcobol").chmod(0o755)
        assert inspect_cached_prefix(p1) is None
        _make_fake_prefix(p1)
        spec_cached = GcobolProvisionSpec("x86_64", p1, True, None, gh_env)
        hit = provision_gcobol(
            spec_cached, default_subprocess_runner, (), download_url_to_file
        )
        assert hit.gcobol_bin.name == "gcobol"
        assert "GCOBOL_LD_LIBRARY_PATH=" in gh_env.read_text(encoding="utf-8")

        # 2. APT pre-installed binary + APT install path.
        apt_dir = tmp / "apt_bin"
        apt_dir.mkdir()
        apt_lib = tmp / "apt_lib"
        apt_lib.mkdir()
        (apt_lib / "libgcobol.so").write_bytes(b"ELF")

        def apt_runner(cmd: Sequence[str]) -> subprocess.CompletedProcess[str]:
            """Simulates `apt-cache`, `sudo apt-get install`, and `ldconfig -p` for `gcobol-15`.

            Args:
                cmd: Command token sequence.

            Returns:
                Simulated `CompletedProcess`.
            """
            if cmd[0] == "apt-cache":
                return subprocess.CompletedProcess(
                    list(cmd), 0, "Package: gcobol-15\n", ""
                )
            if cmd[0] == "sudo":
                b = apt_dir / "gcobol-15"
                b.write_text("#!/bin/sh\n", encoding="utf-8")
                b.chmod(0o755)
                return subprocess.CompletedProcess(list(cmd), 0, "", "")
            return subprocess.CompletedProcess(
                list(cmd), 0, f"{apt_lib / 'libgcobol.so'}\n", ""
            )

        spec_apt = GcobolProvisionSpec("aarch64", tmp / "miss1", True, None, None)
        apt_resolved = provision_gcobol(
            spec_apt, apt_runner, (apt_dir,), download_url_to_file
        )
        assert apt_resolved.gcobol_bin.name == "gcobol-15"
        # Direct pre-existing APT binary hit:
        apt_direct = probe_apt_gcobol(
            lambda c: subprocess.CompletedProcess(list(c), 0, "libgcobol.so\n", ""),
            (apt_dir,),
        )
        assert apt_direct is not None and not apt_direct.lib_dirs

        # PPA fallback branch when initial apt-cache misses:
        ppa_dir = tmp / "ppa_bin"
        ppa_dir.mkdir()
        ppa_enabled = {"ok": False}

        def ppa_runner(cmd: Sequence[str]) -> subprocess.CompletedProcess[str]:
            """Simulates `add-apt-repository` PPA enablement followed by `apt-get install`.

            Args:
                cmd: Command token sequence.

            Returns:
                Simulated `CompletedProcess`.
            """
            if cmd[:2] == ["sudo", "add-apt-repository"]:
                ppa_enabled["ok"] = True
                return subprocess.CompletedProcess(list(cmd), 0, "", "")
            if cmd[0] == "apt-cache":
                out = "Package: gcobol-15\n" if ppa_enabled["ok"] else ""
                return subprocess.CompletedProcess(list(cmd), 0 if out else 1, out, "")
            if cmd[:3] == ["sudo", "apt-get", "install"]:
                b = ppa_dir / "gcobol-15"
                b.write_text("#!/bin/sh\n", encoding="utf-8")
                b.chmod(0o755)
                return subprocess.CompletedProcess(list(cmd), 0, "", "")
            return subprocess.CompletedProcess(list(cmd), 0, "libgcobol.so\n", "")

        ppa_hit = probe_apt_gcobol(ppa_runner, (ppa_dir,))
        assert ppa_hit is not None and ppa_hit.gcobol_bin.name == "gcobol-15"
        # APT install fail, missing bin after install, PPA fail, and nonexistent lib parent:
        assert (
            probe_apt_gcobol(
                lambda c: subprocess.CompletedProcess(
                    list(c),
                    0 if c[0] == "apt-cache" else 1,
                    "Package: x\n" if c[0] == "apt-cache" else "",
                    "",
                ),
                (tmp / "empty_apt_dir",),
            )
            is None
        )
        empty_search = tmp / "empty_search"
        empty_search.mkdir()
        assert (
            _try_apt_install_candidates(
                lambda c: subprocess.CompletedProcess(list(c), 0, "Package: x\n", ""),
                (empty_search,),
            )
            is None
        )
        no_lib_parent = discover_system_lib_dirs(
            ppa_hit.gcobol_bin,
            lambda c: subprocess.CompletedProcess(
                list(c), 0, str(tmp / "missing_lib_dir" / "libgcobol.so"), ""
            ),
        )
        assert not no_lib_parent.lib_dirs
        assert export_github_env(no_lib_parent, None) == [
            f"GCOBOL_BIN={no_lib_parent.gcobol_bin}",
            f"GCOBOL_EXTRA_PATH={no_lib_parent.bin_dir}",
        ]

        # 3. Tarball download & safe extraction (plus traversal guard).
        stage_src = tmp / "tar_src" / "gcobol-root"
        _make_fake_prefix(stage_src)
        (stage_src / "VERSION").write_text("15.1", encoding="utf-8")
        good_tar = tmp / "good.tar.gz"
        with tarfile.open(good_tar, "w:gz") as tf:
            tf.add(stage_src, arcname="gcobol-root")
        tar_prefix = tmp / "tar_prefix"
        _make_fake_prefix(tar_prefix)
        shutil.rmtree(tar_prefix / "lib64")
        (tar_prefix / "VERSION").write_text("old", encoding="utf-8")
        spec_tar = GcobolProvisionSpec(
            "x86_64", tar_prefix, False, "https://example.invalid/g.tar.gz", None
        )

        def copy_tar_downloader(_url: str, dest: pathlib.Path) -> None:
            """Copies `good_tar` into `dest` as a deterministic mock tarball download.

            Args:
                _url: Ignored source URL.
                dest: Destination archive file path.
            """
            shutil.copyfile(good_tar, dest)

        tar_res = provision_gcobol(
            spec_tar,
            default_subprocess_runner,
            (),
            copy_tar_downloader,
        )
        assert tar_res.gcobol_bin.is_file()

        bad_tar = tmp / "bad.tar.gz"
        with tarfile.open(bad_tar, "w:gz") as tf:
            info = tarfile.TarInfo(name="../escape")
            info.size = 0
            tf.addfile(info)
        with tc.assertRaises(ValueError):
            unpack_tarball_to_prefix(bad_tar, tmp / "escape_out")

        # 4. Source build success and failure branches + incomplete post-build check.
        src_prefix = tmp / "src_prefix"

        def ok_build_runner(cmd: Sequence[str]) -> subprocess.CompletedProcess[str]:
            """Simulates a successful GCC `--enable-languages=cobol` source build and `install-strip`.

            Args:
                cmd: Command token sequence.

            Returns:
                Simulated `CompletedProcess` with exit status `0`.
            """
            if cmd[0] == "curl":
                pathlib.Path(cmd[3]).write_bytes(b"tar")
            if "install-strip" in cmd:
                _make_fake_prefix(src_prefix)
            return subprocess.CompletedProcess(list(cmd), 0, "", "")

        spec_src = GcobolProvisionSpec("x86_64", src_prefix, True, None, None)
        assert provision_gcobol(
            spec_src,
            lambda c: (
                subprocess.CompletedProcess(list(c), 1, "", "")
                if c[0] == "apt-cache" or list(c[1:2]) == ["add-apt-repository"]
                else ok_build_runner(c)
            ),
            (),
            download_url_to_file,
        ).lib_dirs

        for fail_step in (0, 1, 2, 3, 4, 5):
            calls = {"n": 0}

            def step_fail_runner(
                cmd: Sequence[str],
                target_idx: int = fail_step,
                counter: dict[str, int] = calls,
            ) -> subprocess.CompletedProcess[str]:
                """Simulates a build subprocess failing at zero-based step `target_idx`.

                Args:
                    cmd: Command token sequence.
                    target_idx: Zero-based step index that should return exit `1`.
                    counter: Mutable call-count dictionary.

                Returns:
                    Simulated `CompletedProcess`.
                """
                idx = counter["n"]
                counter["n"] += 1
                rc = 1 if idx == target_idx else 0
                return subprocess.CompletedProcess(list(cmd), rc, "", "boom")

            with tc.assertRaises(RuntimeError):
                build_gcc_cobol_from_source(tmp / f"fail_{fail_step}", step_fail_runner)

        with tc.assertRaises(RuntimeError):
            provision_gcobol(
                GcobolProvisionSpec("x86_64", tmp / "empty_after", False, None, None),
                lambda c: subprocess.CompletedProcess(list(c), 0, "", ""),
                (),
                download_url_to_file,
            )

        dl_file = tmp / "dl.bin"
        with unittest.mock.patch(
            "urllib.request.urlopen",
            return_value=contextlib.closing(io.BytesIO(b"TARBYTES")),
        ):
            download_url_to_file("https://example.invalid/g.tar.xz", dl_file)
        assert dl_file.read_bytes() == b"TARBYTES"

        with (
            unittest.mock.patch.dict(
                os.environ, {"PATH": f"{tmp}{os.pathsep}"}, clear=True
            ),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            assert main(["--arch", "x86_64", "--prefix", str(p1)]) == 0
        with (
            unittest.mock.patch.dict(os.environ, {}, clear=True),
            contextlib.redirect_stderr(io.StringIO()),
        ):
            assert main(["--arch", "sparc"]) == 1

        parsed_spec, is_st = build_spec_from_args(
            ["--arch", "aarch64", "--no-apt", "--self-test"],
            {
                "GITHUB_ENV": str(gh_env),
                "COBLANG_GCOBOL_TARBALL_URL": "https://x.invalid/a.tgz",
            },
        )
        assert is_st and parsed_spec.arch == "aarch64" and not parsed_spec.allow_apt

    print("provision_gcobol_linux.py: self-test passed.")
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point for Linux `gcobol` provisioning.

    Args:
        argv: Optional CLI argument sequence excluding `sys.argv[0]`.

    Returns:
        Process exit status (`0` on success, `1` on failure).
    """
    raw = sys.argv[1:] if argv is None else argv
    try:
        spec, is_self_test = build_spec_from_args(raw, os.environ)
        if is_self_test:
            return run_self_test()
        search_dirs = [
            pathlib.Path(p) for p in os.environ.get("PATH", "").split(os.pathsep) if p
        ]
        resolved = provision_gcobol(
            spec, default_subprocess_runner, search_dirs, download_url_to_file
        )
        print(f"==> Provisioned gcobol: {resolved.gcobol_bin}")
    except (OSError, ValueError, RuntimeError) as exc:
        print(f"provision_gcobol_linux.py: error: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
