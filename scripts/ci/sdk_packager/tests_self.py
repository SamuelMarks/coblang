# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Branch-complete unit self-tests for `sdk_packager` and `package_release_sdk.py`."""

from __future__ import annotations

import dataclasses
import os
import pathlib
import shutil
import subprocess
import tempfile
import unittest
import zipfile
from collections.abc import Sequence
from unittest import mock

import package_release_sdk

from sdk_packager.archive_builder import (
    create_sdk_archive,
    create_windows_pdb_archive,
    package_standalone_wasm_sdks,
    run_post_package_smoke_test,
    smoke_test_standalone_wasm_archives,
    stage_sdk_directory,
)
from sdk_packager.manifest_checksums import (
    SDK_BINARY_STEMS,
    ReleasePackageSpec,
    WasmStandalonePackageSpec,
    copy_common_sdk_metadata,
    discover_host_wasm_ld,
    embed_wasm_cross_sysroots,
    extract_tar_safely,
    find_optional_tool,
    is_relocatable_wasm_ld_compatible,
    parse_lld_major_version,
    prioritize_windows_msvc_path,
    query_rustc_llvm_info,
)


def main(argv: Sequence[str] | None = None) -> int:
    """Delegates CLI test invocations to `package_release_sdk.main`.

    Args:
        argv: CLI arguments under test.

    Returns:
        CLI exit status code.
    """
    return package_release_sdk.main(argv)


class PackageReleaseSdkSelfTest(unittest.TestCase):
    """Branch-complete self-test suite for `package_release_sdk.py`."""

    def _populate_fake_releases(self, tmp: pathlib.Path) -> tuple[pathlib.Path, pathlib.Path, pathlib.Path]:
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
                    verify_standalone=False,
                ),
                pref_ld,
            )

            with (
                mock.patch.object(pathlib.Path, "is_file", return_value=False),
                mock.patch("shutil.which", return_value=None),
            ):
                self.assertIsNone(discover_host_wasm_ld(None, False, {"PATH": ""}, verify_standalone=False))
            with mock.patch("shutil.which", return_value=str(explicit_ld)):
                self.assertEqual(
                    discover_host_wasm_ld(
                        None,
                        False,
                        {"PATH": str(tmp)},
                        verify_standalone=False,
                        std_dirs=(),
                    ),
                    explicit_ld,
                )

            # Standalone `wasm-ld` validation & `rustc` LLVM major compatibility branches:
            self.assertEqual(parse_lld_major_version("LLD 23.1.8 (compatible with GNU linkers)"), 23)
            self.assertIsNone(parse_lld_major_version("unknown version"))

            fake_sysroot = tmp / "rust_sys"
            rl_bin = fake_sysroot / "lib" / "rustlib" / "host-triple" / "bin"
            rl_bin.mkdir(parents=True)
            rl_lld = rl_bin / ("rust-lld.exe" if os.name == "nt" else "rust-lld")
            rl_lld.write_bytes(b"LLD23")

            with mock.patch("subprocess.run", side_effect=OSError("no rustc")):
                self.assertEqual(query_rustc_llvm_info({}), (None, None))
                self.assertFalse(is_relocatable_wasm_ld_compatible(rl_lld, os.name == "nt", 23, {}))

            def _rustc_info_mock(cmd: list[str], **_kw: object) -> subprocess.CompletedProcess[str]:
                """Simulates `rustc -vV` and `rustc --print sysroot` responses.

                Args:
                    cmd: Command vector.
                    **_kw: Ignored keyword options.

                Returns:
                    Simulated `CompletedProcess[str]`.
                """
                if "-vV" in cmd:
                    return subprocess.CompletedProcess(cmd, 0, "rustc 1.101.0\nLLVM version: 23.1.8\n", "")
                return subprocess.CompletedProcess(cmd, 0, f"{fake_sysroot}\n", "")

            with mock.patch("subprocess.run", side_effect=_rustc_info_mock):
                self.assertEqual(query_rustc_llvm_info({}), (23, fake_sysroot))

            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["rustc"], 1, "", ""),
            ):
                self.assertEqual(query_rustc_llvm_info({}), (None, None))

            empty_sysroot = tmp / "no_dir_sysroot"

            def _rustc_bad_sys_mock(cmd: list[str], **_kw: object) -> subprocess.CompletedProcess[str]:
                """Simulates `rustc -vV` without LLVM line and nonexistent sysroot path.

                Args:
                    cmd: Command vector.
                    **_kw: Ignored keyword options.

                Returns:
                    Simulated `CompletedProcess[str]`.
                """
                if "-vV" in cmd:
                    return subprocess.CompletedProcess(cmd, 0, "rustc 1.101.0\nhost: x\n", "")
                return subprocess.CompletedProcess(cmd, 0, f"{empty_sysroot}\n", "")

            with mock.patch("subprocess.run", side_effect=_rustc_bad_sys_mock):
                self.assertEqual(query_rustc_llvm_info({}), (None, None))

            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["wasm-ld"], 134, "", "dyld error"),
            ):
                self.assertFalse(is_relocatable_wasm_ld_compatible(rl_lld, True, 23, {}))
            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["wasm-ld"], 0, "LLD 20.1.8\n", ""),
            ):
                self.assertFalse(is_relocatable_wasm_ld_compatible(rl_lld, False, 23, {}))
                self.assertTrue(
                    is_relocatable_wasm_ld_compatible(
                        rl_lld,
                        False,
                        None,
                        {"SYSTEMROOT": "C:/Windows", "PATH": "C:/unbundled"},
                    )
                )
                self.assertTrue(is_relocatable_wasm_ld_compatible(rl_lld, False, 20, {}))

            with (
                mock.patch(
                    "sdk_packager.manifest_checksums.query_rustc_llvm_info",
                    return_value=(23, fake_sysroot),
                ),
                mock.patch(
                    "sdk_packager.manifest_checksums.is_relocatable_wasm_ld_compatible",
                    return_value=True,
                ),
            ):
                self.assertEqual(discover_host_wasm_ld(None, os.name == "nt", {"PATH": ""}), rl_lld)

            bare_sysroot = tmp / "bare_rust_sys"
            bare_sysroot.mkdir()
            with (
                mock.patch(
                    "sdk_packager.manifest_checksums.query_rustc_llvm_info",
                    return_value=(23, bare_sysroot),
                ),
                mock.patch(
                    "sdk_packager.manifest_checksums.is_relocatable_wasm_ld_compatible",
                    return_value=False,
                ),
                mock.patch("shutil.which", return_value=None),
            ):
                self.assertIsNone(discover_host_wasm_ld(None, os.name == "nt", {"PATH": ""}))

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
            cache_tool = tmp / ".wasm-cache" / "bin" / ("node.exe" if os.name == "nt" else "node")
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
        repo_root = pathlib.Path(__file__).resolve().parent.parent.parent.parent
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
            (fake_wsys / "lib" / "coblang" / "wasm32-wasip1" / "libcoblang_rt.a").write_bytes(b"!<arch>\n")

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
        repo_root = pathlib.Path(__file__).resolve().parent.parent.parent.parent
        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            win_rel, unix_rel, dist_dir = self._populate_fake_releases(tmp)
            fake_wsys = tmp / "wsys"
            (fake_wsys / "lib" / "coblang" / "wasm32-wasip1").mkdir(parents=True)
            (fake_wsys / "lib" / "coblang" / "wasm32-wasip1" / "libcoblang_rt.a").write_bytes(b"!<arch>\n")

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
                        return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="boom")
                    if "-o" in cmd:
                        out_p = pathlib.Path(cmd[cmd.index("-o") + 1])
                        if out_p.suffix == ".wasm":
                            out_p.write_bytes(wasm_magic)
                        else:
                            out_p.write_bytes(b"BIN")
                            if emit_pdb and "hello_dbg" in out_p.name and cwd is not None:
                                (cwd / "hello_dbg.pdb").write_bytes(b"PDB")
                    if "--version" in cmd:
                        return subprocess.CompletedProcess(cmd, 0, stdout="coblang 0.0.2\n", stderr="")
                    if any("SUBMOD" == a for a in cmd):
                        return subprocess.CompletedProcess(cmd, 0, stdout="SUBMOD_SMOKE_OK\n", stderr="")
                    return subprocess.CompletedProcess(cmd, 0, stdout="HELLO_SMOKE_OK\n", stderr="")

                return _fake_run

            fake_wt = tmp / "wasmtime"
            fake_wt.write_bytes(b"WT")
            with (
                mock.patch("subprocess.run", side_effect=make_runner()),
                mock.patch("sdk_packager.archive_builder.find_optional_tool", return_value=fake_wt),
            ):
                run_post_package_smoke_test(win_zip, "x86_64-pc-windows-msvc")
                run_post_package_smoke_test(unix_tgz, "x86_64-unknown-linux-gnu")

            # Exercise `wasmtime` absent branch on embedded WASM smoke test
            with (
                mock.patch("subprocess.run", side_effect=make_runner()),
                mock.patch("sdk_packager.archive_builder.find_optional_tool", return_value=None),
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
                mock.patch("subprocess.run", side_effect=make_runner(wasm_magic=b"BADMAGIC")),
                self.assertRaises(RuntimeError),
            ):
                run_post_package_smoke_test(win_zip, "x86_64-pc-windows-msvc")

            # Steps 1..8 failing in sequence (`--version`, `-x -O3`, `hello`, `-m -O2`, `cobcrun`, `-x -g`, wasm cross, wasmtime)
            for bad_idx in range(1, 9):
                with (
                    mock.patch("subprocess.run", side_effect=make_runner(fail_step=bad_idx)),
                    mock.patch("sdk_packager.archive_builder.find_optional_tool", return_value=fake_wt),
                    self.assertRaises(RuntimeError),
                ):
                    run_post_package_smoke_test(win_zip, "x86_64-pc-windows-msvc")

    def test_standalone_wasm_sdks_and_main_cli(self) -> None:
        """Covers `package_standalone_wasm_sdks`, `stage_browser_js_ts_glue`, `smoke_test_standalone_wasm_archives`, and `main`."""
        repo_root = pathlib.Path(__file__).resolve().parent.parent.parent.parent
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
            (adapters_dir / "wasi_snapshot_preview1.command.wasm").write_bytes(b"\x00asm\x01\x00\x00\x00")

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

            def _standalone_run(cmd: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
                """Simulates `wasm-tools`, `coblang-wasm`, `wasmtime`, and `node` invocations.

                Args:
                    cmd: Command argument vector.
                    **_kwargs: Ignored `subprocess.run` keyword arguments.

                Returns:
                    Simulated `CompletedProcess[str]`.
                """
                if "component" in cmd and "-o" in cmd:
                    pathlib.Path(cmd[cmd.index("-o") + 1]).write_bytes(b"\x00asm\x0d\x00\x01\x00")
                if "emit-js-glue" in cmd:
                    out_d = pathlib.Path(cmd[cmd.index("--out-dir") + 1])
                    (out_d / "coblang.mjs").write_text("export {};\n", encoding="utf-8")
                    (out_d / "coblang.d.ts").write_text("export {};\n", encoding="utf-8")
                return subprocess.CompletedProcess(cmd, 0, stdout="NODE_WASM_SDK_OK\n", stderr="")

            full_spec = dataclasses.replace(base_spec, host_coblang_wasm_bin=host_wbin, run_smoke_test=True)
            with (
                mock.patch("subprocess.run", side_effect=_standalone_run),
                mock.patch("sdk_packager.archive_builder.find_optional_tool", return_value=fake_tool),
            ):
                built = package_standalone_wasm_sdks(full_spec, {"PATH": ""})
                self.assertEqual(len(built), 3)

            # Re-run when `emit-js-glue` fails -> falls back to bundled templates, and tools are `None`
            (fake_wsys / "lib" / "coblang" / "wasm32-unknown-unknown" / "coblang_rt.wasm").write_bytes(
                b"\x00asm\x01\x00\x00\x00"
            )
            (fake_wsys / "lib" / "coblang" / "wasm32-wasip1" / "libcoblang_rt_lto.a").write_bytes(b"!<arch>\n")
            (fake_wsys / "lib" / "coblang" / "wasm32-wasip2" / "libcoblang_rt_lto.a").write_bytes(b"!<arch>\n")
            (fake_wsys / "lib" / "coblang" / "wasm32-unknown-unknown" / "libcoblang_rt_lto.a").write_bytes(b"!<arch>\n")
            (u_rel / "coblang_wasm.wasm").write_bytes(b"\x00asm\x01\x00\x00\x00")
            shutil.rmtree(adapters_dir)
            with (
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["x"], 1, "", "err"),
                ),
                mock.patch("sdk_packager.archive_builder.find_optional_tool", return_value=None),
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
                        "sdk_packager.archive_builder.find_optional_tool",
                        side_effect=lambda name, _e, ft=fail_tool: fake_tool if name == ft else None,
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
            with mock.patch("sdk_packager.archive_builder.find_optional_tool", return_value=None):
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
                "package_release_sdk.package_standalone_wasm_sdks",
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
            with mock.patch("package_release_sdk.run_post_package_smoke_test"):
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
    print("package_release_sdk.py: self-test passed.")
    return 0 if result.wasSuccessful() else 1
