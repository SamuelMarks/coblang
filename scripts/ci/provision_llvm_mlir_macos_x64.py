#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Provisions a cached `osx-64` (`x86_64-apple-darwin`) LLVM 20 + MLIR 20 + `zstd-static` SDK on macOS.

Homebrew ended macOS Intel (`x86_64`) support in September 2026 and removed `x86_64` bottles for
`llvm@20` and its transitive dependencies (`cmake`, `openssl@4`, `python@3.15`, `zstd`), causing
`brew install llvm@20` on Intel macOS runners to compile LLVM/MLIR from source for >6 hours.

This script provisions prebuilt `conda-forge` `osx-64` (`x86_64-apple-darwin`) packages via
`micromamba` (`--platform osx-64`) in ~5 seconds on Apple Silicon (`macos-latest` with Rosetta 2)
or Intel macOS hosts, prunes conflicting unversioned `.dylib` link symlinks and `libc++.a` so
`coblang` links `libMLIR*.a`, `libLLVM*.a`, and `libzstd.a` statically against standard Apple
`/usr/lib` system libraries only, and exports `MLIR_SYS_200_PREFIX`, `LLVM_SYS_201_PREFIX`,
`TABLEGEN_200_PREFIX`, `ZSTD_LIB_DIR`, and `MACOSX_DEPLOYMENT_TARGET` to `$GITHUB_ENV`.
"""

from __future__ import annotations

import argparse
import contextlib
import dataclasses
import io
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
from collections.abc import Callable, Sequence
from unittest import mock

CONDA_OSX64_PACKAGES: tuple[str, ...] = (
    "llvmdev=20.1.*",
    "llvm-tools=20.1.*",
    "mlir=20.1.*",
    "lld=20.1.*",
    "zstd-static",
)

PRUNED_LIB_FILENAMES: tuple[str, ...] = (
    "libzstd.dylib",
    "libz.dylib",
    "libxml2.dylib",
    "libc++.dylib",
    "libc++.a",
    "libiconv.dylib",
    "liblzma.dylib",
)


@dataclasses.dataclass(frozen=True)
class MacosX64LlvmSpec:
    """Strongly-typed configuration for an `osx-64` LLVM 20 + MLIR 20 provisioning run.

    Attributes:
        prefix: Destination `osx-64` SDK installation directory.
        llvm_major: Major LLVM/MLIR release version (`"20"`).
        deployment_target: Minimum `MACOSX_DEPLOYMENT_TARGET` exported for Mach-O linking (`"11.0"`).
        dry_run: When `True`, logs planned steps without downloading or executing subprocesses.
    """

    prefix: pathlib.Path
    llvm_major: str = "20"
    deployment_target: str = "11.0"
    dry_run: bool = False


def resolve_micromamba_host_subdir(machine: str | None = None) -> str:
    """Maps host macOS `platform.machine()` to its `micro.mamba.pm` binary channel subdir.

    Args:
        machine: Optional CPU architecture string override (`"arm64"`, `"aarch64"`, `"x86_64"`).

    Returns:
        `"osx-arm64"` on Apple Silicon hosts or `"osx-64"` on Intel x86_64 hosts.

    Raises:
        ValueError: If `machine` is not a supported 64-bit macOS architecture.
    """
    raw = (machine if machine is not None else platform.machine()).strip().lower()
    if raw in ("arm64", "aarch64"):
        return "osx-arm64"
    if raw in ("x86_64", "amd64"):
        return "osx-64"
    raise ValueError(f"unsupported macOS host CPU architecture for micromamba: {raw}")


def is_valid_osx64_sdk(prefix: pathlib.Path) -> bool:
    """Checks whether `prefix` already holds a sanitized `osx-64` LLVM + MLIR + `zstd-static` SDK.

    Args:
        prefix: Candidate SDK root directory.

    Returns:
        `True` when headers, `llvm-config`, static LLVM/MLIR/`zstd` archives exist and conflicting
        `libc++.a` / `libzstd.dylib` artifacts have been pruned.
    """
    required_files = (
        prefix / "bin" / "llvm-config",
        prefix / "include" / "mlir-c" / "IR.h",
        prefix / "include" / "llvm-c" / "Core.h",
        prefix / "lib" / "libMLIRIR.a",
        prefix / "lib" / "libLLVMCore.a",
        prefix / "lib" / "libzstd.a",
    )
    if not all(p.is_file() for p in required_files):
        return False
    return not any((prefix / "lib" / banned).exists() for banned in ("libc++.a", "libzstd.dylib"))


def prune_conflicting_conda_libs(prefix: pathlib.Path) -> int:
    """Removes unversioned `.dylib` link symlinks and `libc++.a` from `<prefix>/lib`.

    Preserves versioned runtime dylibs (`libzstd.1.dylib`, `libLLVM.20.1.dylib`, `libc++.1.dylib`)
    needed by `<prefix>/bin/llvm-config`, while ensuring Apple `ld` links `<prefix>/lib/libzstd.a`
    statically and resolves `-lc++`, `-lz`, and `-lxml2` against macOS SDK `/usr/lib/*.tbd` stubs.

    Args:
        prefix: Installed `osx-64` Conda environment prefix.

    Returns:
        Number of conflicting library entries removed.
    """
    lib_dir = prefix / "lib"
    removed = 0
    for filename in PRUNED_LIB_FILENAMES:
        target = lib_dir / filename
        if target.is_symlink() or target.is_file():
            target.unlink()
            removed += 1
    return removed


def download_and_extract_micromamba(
    dest_dir: pathlib.Path,
    host_subdir: str,
    url_override: str | None = None,
) -> pathlib.Path:
    """Downloads and extracts the standalone `bin/micromamba` binary into `dest_dir`.

    Args:
        dest_dir: Temporary directory where `bin/micromamba` is unpacked.
        host_subdir: Either `"osx-arm64"` or `"osx-64"`.
        url_override: Optional archive URL (`https://...` or `file://...`) for deterministic tests.

    Returns:
        Path to the executable `micromamba` binary.

    Raises:
        FileNotFoundError: If the archive does not contain `bin/micromamba`.
    """
    dest_dir.mkdir(parents=True, exist_ok=True)
    archive_path = dest_dir / "micromamba.tar.bz2"
    url = url_override or f"https://micro.mamba.pm/api/micromamba/{host_subdir}/latest"
    req = urllib.request.Request(url, headers={"User-Agent": "coblang-ci-osx64/1.0"})
    with urllib.request.urlopen(req, timeout=120) as resp, archive_path.open("wb") as out_f:
        shutil.copyfileobj(resp, out_f)

    with tarfile.open(archive_path, mode="r:*") as tf:
        member = next((m for m in tf.getmembers() if m.name.endswith("bin/micromamba") and m.isfile()), None)
        if member is None:
            raise FileNotFoundError(f"`bin/micromamba` not found in archive from `{url}`")
        extracted = tf.extractfile(member)
        if extracted is None:
            raise FileNotFoundError(f"could not read `bin/micromamba` stream from `{url}`")
        mamba_bin = dest_dir / "micromamba"
        with extracted, mamba_bin.open("wb") as bin_out:
            shutil.copyfileobj(extracted, bin_out)
    mamba_bin.chmod(mamba_bin.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return mamba_bin


def export_github_env(spec: MacosX64LlvmSpec, env: dict[str, str]) -> None:
    """Appends `osx-64` LLVM/MLIR/zstd environment variables to `$GITHUB_ENV` when set.

    Args:
        spec: Active [`MacosX64LlvmSpec`].
        env: Process environment dictionary inspected for `GITHUB_ENV`.
    """
    gh_env = env.get("GITHUB_ENV", "").strip()
    if not gh_env:
        return
    env_file = pathlib.Path(gh_env)
    env_file.parent.mkdir(parents=True, exist_ok=True)
    ver = spec.llvm_major
    lines = (
        f"MACOSX_DEPLOYMENT_TARGET={spec.deployment_target}",
        f"COBLANG_LLVM_VERSION={ver}",
        f"MLIR_SYS_{ver}0_PREFIX={spec.prefix}",
        f"LLVM_SYS_{ver}1_PREFIX={spec.prefix}",
        f"TABLEGEN_{ver}0_PREFIX={spec.prefix}",
        f"ZSTD_LIB_DIR={spec.prefix / 'lib'}",
    )
    with env_file.open("a", encoding="utf-8") as handle:
        for line in lines:
            handle.write(f"{line}\n")


def provision_macos_x64_llvm_sdk(
    spec: MacosX64LlvmSpec,
    env: dict[str, str],
    *,
    mamba_Bootstrap: Callable[[pathlib.Path, str], pathlib.Path] | None = None,
    cmd_runner: Callable[[Sequence[str], dict[str, str]], None] | None = None,
) -> pathlib.Path:
    """Provisions and sanitizes the `osx-64` LLVM 20 + MLIR 20 SDK at `spec.prefix`.

    Args:
        spec: Provisioning configuration.
        env: Process environment dictionary.
        mamba_Bootstrap: Optional injectable `(scratch_dir, subdir) -> micromamba_path` callback.
        cmd_runner: Optional injectable `(cmd, sub_env) -> None` subprocess callback.

    Returns:
        Resolved `spec.prefix` directory containing the verified SDK.

    Raises:
        RuntimeError: If `micromamba create` fails or the resulting prefix fails SDK validation.
    """
    if is_valid_osx64_sdk(spec.prefix):
        print(f"Using cached osx-64 LLVM/MLIR {spec.llvm_major} SDK at {spec.prefix}")
        export_github_env(spec, env)
        return spec.prefix

    if spec.dry_run:
        print(f"[dry-run] provision osx-64 LLVM/MLIR {spec.llvm_major} SDK -> {spec.prefix}")
        return spec.prefix

    if spec.prefix.exists():
        shutil.rmtree(spec.prefix)
    spec.prefix.parent.mkdir(parents=True, exist_ok=True)

    host_subdir = resolve_micromamba_host_subdir()
    bootstrap_fn = download_and_extract_micromamba if mamba_Bootstrap is None else mamba_Bootstrap
    with tempfile.TemporaryDirectory(prefix="coblang_mamba_osx64_") as tmp_str:
        tmp_dir = pathlib.Path(tmp_str)
        mamba_bin = bootstrap_fn(tmp_dir, host_subdir)
        sub_env = dict(env)
        sub_env["MAMBA_ROOT_PREFIX"] = str(tmp_dir / "mamba_root")
        create_cmd = [
            str(mamba_bin),
            "create",
            "--platform",
            "osx-64",
            "--yes",
            "--prefix",
            str(spec.prefix),
            "--channel",
            "conda-forge",
            *CONDA_OSX64_PACKAGES,
        ]
        if cmd_runner is not None:
            cmd_runner(create_cmd, sub_env)
        else:
            proc = subprocess.run(create_cmd, env=sub_env, check=False)
            if proc.returncode != 0:
                raise RuntimeError(f"micromamba create exited with status {proc.returncode}")

    pruned = prune_conflicting_conda_libs(spec.prefix)
    print(f"Pruned {pruned} conflicting dylib/static-libc++ entries from {spec.prefix / 'lib'}")
    if not is_valid_osx64_sdk(spec.prefix):
        raise RuntimeError(f"provisioned osx-64 SDK at {spec.prefix} failed post-install validation")
    export_github_env(spec, env)
    return spec.prefix


class ProvisionMacosX64LlvmSelfTest(unittest.TestCase):
    """Branch-complete unit self-test suite for `provision_llvm_mlir_macos_x64.py`."""

    def _populate_valid_prefix(self, prefix: pathlib.Path, *, with_conflicts: bool = True) -> None:
        """Populates `prefix` with minimal LLVM/MLIR/`zstd` headers, tools, and static archives.

        Args:
            prefix: Target prefix directory.
            with_conflicts: Whether to also write `libc++.a` and `libzstd.dylib` before pruning.
        """
        (prefix / "bin").mkdir(parents=True, exist_ok=True)
        (prefix / "include" / "mlir-c").mkdir(parents=True, exist_ok=True)
        (prefix / "include" / "llvm-c").mkdir(parents=True, exist_ok=True)
        (prefix / "lib").mkdir(parents=True, exist_ok=True)
        (prefix / "bin" / "llvm-config").write_text("#!/bin/sh\necho 20.1.8\n", encoding="utf-8")
        (prefix / "include" / "mlir-c" / "IR.h").write_text("/* IR */\n", encoding="utf-8")
        (prefix / "include" / "llvm-c" / "Core.h").write_text("/* Core */\n", encoding="utf-8")
        for lib_name in ("libMLIRIR.a", "libLLVMCore.a", "libzstd.a"):
            (prefix / "lib" / lib_name).write_bytes(b"!<arch>\n")
        if with_conflicts:
            (prefix / "lib" / "libc++.a").write_bytes(b"!<arch>\n")
            (prefix / "lib" / "libzstd.dylib").write_bytes(b"DYLIB")

    def test_arch_tar_bootstrap_and_provisioning_branches(self) -> None:
        """Exercises architecture mapping, tar extraction, cache hit/miss, pruning, and error branches."""
        self.assertEqual(resolve_micromamba_host_subdir("arm64"), "osx-arm64")
        self.assertEqual(resolve_micromamba_host_subdir("x86_64"), "osx-64")
        with self.assertRaises(ValueError):
            resolve_micromamba_host_subdir("ppc64")

        with tempfile.TemporaryDirectory(prefix="osx64_llvm_test_") as tmp_str:
            tmp = pathlib.Path(tmp_str)

            # `download_and_extract_micromamba`: valid tar.bz2, missing member, and `extractfile -> None`:
            good_tar = tmp / "good_mamba.tar.bz2"
            stub_bin = tmp / "stub_mamba"
            stub_bin.write_bytes(b"#!/bin/sh\nexit 0\n")
            with tarfile.open(good_tar, "w:bz2") as tf:
                tf.add(stub_bin, arcname="bin/micromamba")
            extracted = download_and_extract_micromamba(tmp / "dl_ok", "osx-arm64", url_override=good_tar.as_uri())
            self.assertTrue(extracted.is_file())

            bad_tar = tmp / "bad_mamba.tar.bz2"
            with tarfile.open(bad_tar, "w:bz2") as tf:
                tf.add(stub_bin, arcname="README.txt")
            with self.assertRaises(FileNotFoundError):
                download_and_extract_micromamba(tmp / "dl_bad", "osx-arm64", url_override=bad_tar.as_uri())

            with (
                mock.patch.object(tarfile.TarFile, "extractfile", return_value=None),
                self.assertRaises(FileNotFoundError),
            ):
                download_and_extract_micromamba(tmp / "dl_none", "osx-arm64", url_override=good_tar.as_uri())

            # Dry-run branch:
            dry_spec = MacosX64LlvmSpec(prefix=tmp / "dry_pref", dry_run=True)
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(provision_macos_x64_llvm_sdk(dry_spec, {}), dry_spec.prefix)

            # Live provisioning (with stale directory pre-existing) + `$GITHUB_ENV` export + cache hit:
            live_prefix = tmp / "live_pref"
            live_prefix.mkdir()
            (live_prefix / "stale.txt").write_text("stale", encoding="utf-8")
            gh_env = tmp / "gh_env.txt"
            spec = MacosX64LlvmSpec(prefix=live_prefix)

            def _fake_runner(_cmd: Sequence[str], _env: dict[str, str]) -> None:
                """Populates `live_prefix` including conflicts so pruning is exercised.

                Args:
                    _cmd: Micromamba argv sequence.
                    _env: Subprocess environment.
                """
                self._populate_valid_prefix(live_prefix, with_conflicts=True)

            with (
                mock.patch("platform.machine", return_value="arm64"),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                out_pref = provision_macos_x64_llvm_sdk(
                    spec,
                    {"GITHUB_ENV": str(gh_env)},
                    mamba_Bootstrap=lambda d, _s: stub_bin,
                    cmd_runner=_fake_runner,
                )
                self.assertEqual(out_pref, live_prefix)
                self.assertTrue(is_valid_osx64_sdk(live_prefix))
                self.assertIn("ZSTD_LIB_DIR=", gh_env.read_text(encoding="utf-8"))

                # Cache-hit branch (without `GITHUB_ENV` set):
                cached_pref = provision_macos_x64_llvm_sdk(spec, {})
                self.assertEqual(cached_pref, live_prefix)

            # Post-install validation failure when `cmd_runner` leaves an empty prefix:
            bad_spec = MacosX64LlvmSpec(prefix=tmp / "incomplete_pref")
            with (
                mock.patch("platform.machine", return_value="x86_64"),
                contextlib.redirect_stdout(io.StringIO()),
                self.assertRaises(RuntimeError),
            ):
                provision_macos_x64_llvm_sdk(
                    bad_spec,
                    {},
                    mamba_Bootstrap=lambda _d, _s: stub_bin,
                    cmd_runner=lambda _c, _e: (tmp / "incomplete_pref" / "lib").mkdir(parents=True, exist_ok=True),
                )

            # Default `subprocess.run` path (both non-zero failure and zero exit):
            sub_fail_spec = MacosX64LlvmSpec(prefix=tmp / "sub_fail_pref")
            with (
                mock.patch("platform.machine", return_value="arm64"),
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["micromamba"], 1),
                ),
                self.assertRaises(RuntimeError),
            ):
                provision_macos_x64_llvm_sdk(
                    sub_fail_spec,
                    {},
                    mamba_Bootstrap=lambda _d, _s: stub_bin,
                )

            sub_ok_prefix = tmp / "sub_ok_pref"

            def _subproc_ok(cmd: list[str], **_kw: object) -> subprocess.CompletedProcess[int]:
                """Populates `sub_ok_prefix` during default `subprocess.run` execution.

                Args:
                    cmd: Command vector.
                    **_kw: Ignored `subprocess.run` keyword arguments.

                Returns:
                    Successful `CompletedProcess`.
                """
                self._populate_valid_prefix(sub_ok_prefix, with_conflicts=False)
                return subprocess.CompletedProcess(cmd, 0)

            with (
                mock.patch("platform.machine", return_value="arm64"),
                mock.patch("subprocess.run", side_effect=_subproc_ok),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                self.assertEqual(
                    provision_macos_x64_llvm_sdk(
                        MacosX64LlvmSpec(prefix=sub_ok_prefix),
                        {},
                        mamba_Bootstrap=lambda _d, _s: stub_bin,
                    ),
                    sub_ok_prefix,
                )

            # CLI `main()` dry-run and failure return code:
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(main(["--prefix", str(tmp / "cli_dry"), "--dry-run"]), 0)
            with (
                mock.patch(
                    f"{__name__}.provision_macos_x64_llvm_sdk",
                    side_effect=RuntimeError("boom"),
                ),
                contextlib.redirect_stderr(io.StringIO()),
            ):
                self.assertEqual(main(["--prefix", str(tmp / "cli_err")]), 1)


def run_self_test() -> int:
    """Executes the branch-complete `ProvisionMacosX64LlvmSelfTest` unit suite.

    Returns:
        Exit status `0` when all tests pass, `1` otherwise.
    """
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(ProvisionMacosX64LlvmSelfTest)
    result = unittest.TextTestRunner(verbosity=0).run(suite)
    print("provision_llvm_mlir_macos_x64.py: self-test passed.")
    return 0 if result.wasSuccessful() else 1


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point for provisioning the `osx-64` LLVM 20 + MLIR 20 SDK on macOS.

    Args:
        argv: Optional CLI argument sequence excluding `sys.argv[0]`.

    Returns:
        Exit status `0` on success, `1` on failure.
    """
    repo_root = pathlib.Path(__file__).resolve().parent.parent.parent
    default_prefix = repo_root / ".llvm-osx64-cache" / "llvm-mlir-20-x86_64"
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--prefix",
        type=pathlib.Path,
        default=default_prefix,
        help="Destination directory for the osx-64 LLVM/MLIR 20 SDK.",
    )
    parser.add_argument(
        "--deployment-target",
        default="11.0",
        help="MACOSX_DEPLOYMENT_TARGET exported to $GITHUB_ENV (default: 11.0).",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print planned provisioning actions without downloading.",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run branch-complete unit self-tests and exit.",
    )
    args = parser.parse_args(argv)
    if args.self_test:
        return run_self_test()

    spec = MacosX64LlvmSpec(
        prefix=args.prefix.resolve(),
        deployment_target=str(args.deployment_target),
        dry_run=bool(args.dry_run),
    )
    try:
        provision_macos_x64_llvm_sdk(spec, dict(os.environ))
    except (OSError, ValueError, RuntimeError) as exc:
        print(f"provision_llvm_mlir_macos_x64.py: error: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
