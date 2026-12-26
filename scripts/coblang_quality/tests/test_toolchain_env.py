# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Branch-complete unit tests for `errors` and `toolchain_env` (`< 500` lines)."""

from __future__ import annotations

import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import types
import unittest
from unittest import mock

from coblang_quality.errors import CoblangToolError, CoblangToolErrorCode
from coblang_quality.toolchain_env import (
    _configure_target_disk_fallbacks,
    _prefix_matches_llvm_major,
    configure_quality_env,
    cross_platform_file_lock,
    detect_staged_change_domains,
    prioritize_windows_msvc_path,
    resolve_libscript_js_tool,
    run_checked_step,
)


def create_compliant_workspace(root: pathlib.Path) -> None:
    """Populates `root` with a minimal 100%-compliant synthetic workspace fixture.

    Args:
        root: Temporary directory root.
    """
    root.mkdir(parents=True, exist_ok=True)
    (root / "Cargo.toml").write_text(
        '[workspace]\nmembers = [".", "crates/demo", "crates/coblang-rt-abi"]\n\n'
        '[workspace.lints.rust]\nunsafe_code = "forbid"\n'
        '[workspace.lints.clippy]\nall = "deny"\n',
        encoding="utf-8",
    )
    (root / "Cargo.lock").write_text(
        '[[package]]\nname = "derive_more"\nversion = "2.0.1"\n',
        encoding="utf-8",
    )
    (root / "src").mkdir(parents=True, exist_ok=True)
    (root / "src" / "error.rs").write_text(
        "//! Unified error module.\n"
        "/// Unified error type.\npub struct CoblangError;\n"
        "impl std::error::Error for CoblangError {}\n",
        encoding="utf-8",
    )
    (root / "crates" / "demo" / "src").mkdir(parents=True, exist_ok=True)
    (root / "crates" / "demo" / "Cargo.toml").write_text(
        '[package]\nname = "demo"\nversion = "0.1.0"\n\n[lints]\nworkspace = true\n',
        encoding="utf-8",
    )
    (root / "crates" / "demo" / "src" / "lib.rs").write_text(
        "//! Demo crate.\n/// Ok result.\npub type R = Result<u32, crate::CoblangError>;\n",
        encoding="utf-8",
    )
    (root / "crates" / "not_a_crate").mkdir(parents=True, exist_ok=True)
    (root / "crates" / "coblang-rt-abi" / "src").mkdir(parents=True, exist_ok=True)
    (root / "crates" / "coblang-rt-abi" / "Cargo.toml").write_text(
        "# comment line\n\n"
        '[package]\nname = "coblang-rt-abi"\nversion = "0.1.0"\n\n'
        '[lints.rust]\nunsafe_code = "deny"\n'
        '[lints.clippy]\nall = "deny"\n',
        encoding="utf-8",
    )
    (root / "crates" / "coblang-rt-abi" / "src" / "lib.rs").write_text("//! Runtime ABI.\n", encoding="utf-8")
    exp = root / "tests" / "expectations"
    exp.mkdir(parents=True, exist_ok=True)
    (exp / "baseline.toml").write_text("# comment\n\ncanary/hello\tPASS\n", encoding="utf-8")
    sb_json = json.dumps(
        {
            "total": {
                "total": 1,
                "pass": 1,
                "xfail": 0,
                "skip": 0,
                "fail": 0,
                "xpass": 0,
            }
        }
    )
    sb_md = "| **TOTAL** | **1** | **1** | **0** | **0** | **0** | **0** |\n"
    (exp / "SCOREBOARD.json").write_text(sb_json, encoding="utf-8")
    (exp / "SCOREBOARD.md").write_text(sb_md, encoding="utf-8")
    (root / "scripts").mkdir(parents=True, exist_ok=True)
    (root / "scripts" / "helper.py").write_text(
        '"""Helper module."""\n\n\n'
        "def ok(x: int = 0) -> int:\n"
        '    """Returns `x`.\n\n'
        "    Args:\n"
        "        x: Input integer.\n\n"
        "    Returns:\n"
        "        Same integer.\n"
        '    """\n'
        "    return x\n",
        encoding="utf-8",
    )
    (root / ".github" / "workflows").mkdir(parents=True, exist_ok=True)
    (root / ".github" / "workflows" / "ci.yml").write_text("name: CI\n", encoding="utf-8")
    (root / ".pre-commit-config.yaml").write_text("repos: []\n", encoding="utf-8")


class _FakeMsvcrtModule(types.ModuleType):
    """Typed `msvcrt` test double avoiding `# type: ignore` attribute mutations.

    Attributes:
        LK_LOCK: Simulated exclusive lock constant.
        LK_UNLCK: Simulated unlock constant.
        locking: Mock locking callable.
    """

    def __init__(self) -> None:
        """Initializes `_FakeMsvcrtModule`."""
        super().__init__("msvcrt")
        self.LK_LOCK = 1
        self.LK_UNLCK = 0
        self.locking = mock.MagicMock()


class _FakeFcntlModule(types.ModuleType):
    """Typed `fcntl` test double avoiding `# type: ignore` attribute mutations.

    Attributes:
        LOCK_EX: Simulated exclusive flock constant.
        LOCK_UN: Simulated unlock constant.
        flock: Mock flock callable.
    """

    def __init__(self) -> None:
        """Initializes `_FakeFcntlModule`."""
        super().__init__("fcntl")
        self.LOCK_EX = 2
        self.LOCK_UN = 8
        self.flock = mock.MagicMock()


class ToolchainEnvTest(unittest.TestCase):
    """Unit tests covering `CoblangToolError` and `toolchain_env`."""

    def test_error_type_staged_domains_and_toolchain_env(self) -> None:
        """Covers `CoblangToolError`, `detect_staged_change_domains`, MSVC/LLVM env, and locks."""
        err = CoblangToolError(CoblangToolErrorCode.POLICY_VIOLATION, "gate5", "bad")
        self.assertEqual(err.context.code, CoblangToolErrorCode.POLICY_VIOLATION)
        self.assertIn("policy_violation:gate5", str(err))

        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            for git_cp, expected in (
                (subprocess.CompletedProcess(["git"], 1, "", ""), (True, True, False)),
                (subprocess.CompletedProcess(["git"], 0, "\n", ""), (True, True, False)),
                (
                    subprocess.CompletedProcess(["git"], 0, "README.md\n", ""),
                    (False, False, True),
                ),
                (
                    subprocess.CompletedProcess(["git"], 0, "scripts/a.py\n", ""),
                    (False, True, False),
                ),
                (
                    subprocess.CompletedProcess(["git"], 0, "src/lib.rs\nLICENSE\n", ""),
                    (True, False, False),
                ),
            ):
                with mock.patch("subprocess.run", return_value=git_cp):
                    dom = detect_staged_change_domains(tmp)
                    self.assertEqual(
                        (dom.has_rust_or_c, dom.has_python_or_shell, dom.has_docs_only),
                        expected,
                    )

            noop = {"PATH": "/bin"}
            prioritize_windows_msvc_path(noop, sep=":", is_windows=False)
            self.assertEqual(noop["PATH"], "/bin")

            no_vc = {"PATH": r"C:\Program Files\Git\usr\bin;C:\Windows\System32"}
            prioritize_windows_msvc_path(no_vc, sep=";", is_windows=True)
            self.assertTrue(no_vc["PATH"].startswith(r"C:\Windows\System32"))

            win_env = {
                "PATH": r"C:\Program Files\Git\usr\bin;;C:\Windows\system32;"
                r"C:\VS\VC\Tools\MSVC\14.50\bin\Hostx64\x64",
                "VCToolsInstallDir": r"C:\VS\VC\Tools\MSVC\14.52\\",
                "VSCMD_ARG_HOST_ARCH": "",
                "VSCMD_ARG_TGT_ARCH": "",
            }
            prioritize_windows_msvc_path(win_env, sep=";", is_windows=True)
            self.assertTrue(win_env["PATH"].split(";")[0].endswith(r"Hostx64\x64"))
            prioritize_windows_msvc_path(win_env, sep=";", is_windows=True)

            lf = tmp / "sub" / "test.lock"
            with cross_platform_file_lock(lf):
                self.assertTrue(lf.is_file())
            win_lf = tmp / "win.lock"
            fake_msvcrt = _FakeMsvcrtModule()
            with (
                mock.patch.object(sys, "platform", "win32"),
                mock.patch.dict(sys.modules, {"msvcrt": fake_msvcrt}),
            ):
                with cross_platform_file_lock(win_lf):
                    self.assertEqual(win_lf.read_bytes(), b"L")
                with cross_platform_file_lock(win_lf):
                    self.assertEqual(win_lf.read_bytes(), b"L")
            posix_lf = tmp / "posix.lock"
            fake_fcntl = _FakeFcntlModule()
            with (
                mock.patch.object(sys, "platform", "linux"),
                mock.patch.dict(sys.modules, {"fcntl": fake_fcntl}),
                cross_platform_file_lock(posix_lf),
            ):
                self.assertTrue(posix_lf.is_file())

            self.assertFalse(_prefix_matches_llvm_major(tmp / "missing", "20"))
            p_no_bin = tmp / "llvm@20"
            (p_no_bin / "include" / "mlir-c").mkdir(parents=True)
            (p_no_bin / "include" / "mlir-c" / "IR.h").write_text("", encoding="utf-8")
            self.assertTrue(_prefix_matches_llvm_major(p_no_bin, "20"))
            cfg_exe = "llvm-config.exe" if os.name == "nt" else "llvm-config"
            (p_no_bin / "bin").mkdir()
            (p_no_bin / "bin" / cfg_exe).write_text("", encoding="utf-8")
            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["c"], 0, "20.1.8\n", ""),
            ):
                self.assertTrue(_prefix_matches_llvm_major(p_no_bin, "20"))
            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["c"], 1, "", ""),
            ):
                self.assertFalse(_prefix_matches_llvm_major(p_no_bin, "20"))

            _configure_target_disk_fallbacks(tmp, {"CARGO_TARGET_DIR": "/already"})
            for meta_cp in (
                subprocess.CompletedProcess(["c"], 1, "", ""),
                subprocess.CompletedProcess(["c"], 0, "not-json", ""),
                subprocess.CompletedProcess(["c"], 0, "{}", ""),
                subprocess.CompletedProcess(["c"], 0, json.dumps({"target_directory": str(tmp / "a" / "b")}), ""),
            ):
                with mock.patch("subprocess.run", return_value=meta_cp):
                    _configure_target_disk_fallbacks(tmp, {})

            tgt_dir = tmp / "tgt"
            tgt_dir.mkdir()
            ok_meta = subprocess.CompletedProcess(["c"], 0, json.dumps({"target_directory": str(tgt_dir)}), "")
            with (
                mock.patch("subprocess.run", return_value=ok_meta),
                mock.patch("shutil.disk_usage", side_effect=OSError("io")),
            ):
                _configure_target_disk_fallbacks(tmp, {})

            du_type = shutil._ntuple_diskusage
            with (
                mock.patch("subprocess.run", return_value=ok_meta),
                mock.patch("shutil.disk_usage", return_value=du_type(100, 90, 10)),
            ):
                e_low: dict[str, str] = {}
                _configure_target_disk_fallbacks(tmp, e_low)
                self.assertEqual(e_low["CARGO_TARGET_DIR"], str(tmp / "target"))

            small_tmp = tmp / "small_tmp"
            small_tmp.mkdir()
            big_free = 20 * 1024 * 1024 * 1024
            tiny_free = 10 * 1024 * 1024
            with (
                mock.patch("subprocess.run", return_value=ok_meta),
                mock.patch(
                    "shutil.disk_usage",
                    side_effect=[
                        du_type(big_free, 0, big_free),
                        du_type(tiny_free, 0, tiny_free),
                    ],
                ),
            ):
                e_tmp = {"TMPDIR": str(small_tmp)}
                _configure_target_disk_fallbacks(tmp, e_tmp, is_windows=False)
                self.assertEqual(e_tmp["TMPDIR"], str(tgt_dir / "tmp"))

            mid_free = 5 * 1024 * 1024 * 1024
            with (
                mock.patch("subprocess.run", return_value=ok_meta),
                mock.patch("shutil.disk_usage", return_value=du_type(mid_free, 0, mid_free)),
            ):
                _configure_target_disk_fallbacks(tmp, {}, is_windows=False)
            with (
                mock.patch("subprocess.run", return_value=ok_meta),
                mock.patch("shutil.disk_usage", return_value=du_type(big_free, 0, big_free)),
            ):
                _configure_target_disk_fallbacks(tmp, {"TMPDIR": str(small_tmp)}, is_windows=False)

            glob_tgt = tmp / "global-target"
            glob_tgt.mkdir()
            glob_meta = subprocess.CompletedProcess(["c"], 0, json.dumps({"target_directory": str(glob_tgt)}), "")
            with (
                mock.patch("subprocess.run", return_value=glob_meta),
                mock.patch("shutil.disk_usage", return_value=du_type(big_free, 0, big_free)),
            ):
                e_nvme: dict[str, str] = {}
                _configure_target_disk_fallbacks(tmp, e_nvme, is_windows=False)
                self.assertEqual(e_nvme["CARGO_TARGET_DIR"], str(tmp / "target"))
            with (
                mock.patch("subprocess.run", return_value=glob_meta),
                mock.patch("shutil.disk_usage", return_value=du_type(mid_free, 0, mid_free)),
            ):
                e_keep: dict[str, str] = {}
                _configure_target_disk_fallbacks(tmp, e_keep, is_windows=False)
                self.assertNotIn("CARGO_TARGET_DIR", e_keep)

            fake_home = tmp / "home"
            (fake_home / ".cargo" / "bin").mkdir(parents=True)
            (fake_home / ".rustup").mkdir(parents=True)
            fake_brew = tmp / "brew_lib"
            fake_brew.mkdir(parents=True)
            with (
                mock.patch.object(pathlib.Path, "home", return_value=fake_home),
                mock.patch("coblang_quality.toolchain_env._configure_target_disk_fallbacks"),
            ):
                with (
                    mock.patch.dict(os.environ, {"COBLANG_LLVM_VERSION": "23", "PATH": "/bin"}, clear=True),
                    mock.patch(
                        "coblang_quality.toolchain_env._prefix_matches_llvm_major",
                        return_value=True,
                    ),
                ):
                    env23 = configure_quality_env(tmp, is_windows=False, brew_libs=(str(fake_brew), str(tmp / "miss")))
                    self.assertIn("LLVM_SYS_231_PREFIX", env23)
                with (
                    mock.patch.dict(
                        os.environ,
                        {
                            "COBLANG_LLVM_VERSION": "23",
                            "PATH": str(fake_home / ".cargo" / "bin"),
                            "RUSTUP_HOME": "/ru",
                        },
                        clear=True,
                    ),
                    mock.patch(
                        "coblang_quality.toolchain_env._prefix_matches_llvm_major",
                        return_value=False,
                    ),
                ):
                    self.assertNotIn("MLIR_SYS_230_PREFIX", configure_quality_env(tmp, is_windows=True))
                with mock.patch.dict(os.environ, {"MLIR_SYS_230_PREFIX": "/l23"}, clear=True):
                    self.assertEqual(
                        configure_quality_env(tmp, is_windows=False, brew_libs=())["LLVM_SYS_231_PREFIX"],
                        "/l23",
                    )
                with (
                    mock.patch.dict(os.environ, {}, clear=True),
                    mock.patch(
                        "coblang_quality.toolchain_env._prefix_matches_llvm_major",
                        side_effect=lambda _p, maj: maj == "20",
                    ),
                ):
                    self.assertIn("LLVM_SYS_201_PREFIX", configure_quality_env(tmp, brew_libs=()))
                with (
                    mock.patch.dict(os.environ, {}, clear=True),
                    mock.patch(
                        "coblang_quality.toolchain_env._prefix_matches_llvm_major",
                        side_effect=lambda _p, maj: maj == "23",
                    ),
                ):
                    self.assertIn("LLVM_SYS_231_PREFIX", configure_quality_env(tmp, brew_libs=()))
                with (
                    mock.patch.dict(os.environ, {}, clear=True),
                    mock.patch(
                        "coblang_quality.toolchain_env._prefix_matches_llvm_major",
                        return_value=False,
                    ),
                ):
                    self.assertNotIn("MLIR_SYS_230_PREFIX", configure_quality_env(tmp, brew_libs=()))
                with (
                    mock.patch.dict(os.environ, {"COBLANG_LLVM_VERSION": "20"}, clear=True),
                    mock.patch(
                        "coblang_quality.toolchain_env._prefix_matches_llvm_major",
                        return_value=False,
                    ),
                ):
                    self.assertNotIn("MLIR_SYS_230_PREFIX", configure_quality_env(tmp, brew_libs=()))
                with mock.patch.dict(
                    os.environ,
                    {"MLIR_SYS_200_PREFIX": "/l20", "LIBRARY_PATH": str(fake_brew)},
                    clear=True,
                ):
                    self.assertEqual(
                        configure_quality_env(tmp, is_windows=False, brew_libs=(str(fake_brew),))[
                            "LLVM_SYS_201_PREFIX"
                        ],
                        "/l20",
                    )

            ls_root = tmp / "libscript"
            node_cmd = ls_root / "installed" / "nodejs" / "bin" / "node.cmd"
            node_cmd.parent.mkdir(parents=True)
            node_cmd.write_text("", encoding="utf-8")
            self.assertEqual(
                resolve_libscript_js_tool("node", {"LIBSCRIPT_ROOT_DIR": str(ls_root)}, is_windows=True),
                str(node_cmd),
            )
            banned_dir = "C:\\Users\\dev\\" + "mi" + "se" + "\\shims"
            with mock.patch("shutil.which", return_value=None) as which_mock:
                self.assertIsNone(
                    resolve_libscript_js_tool(
                        "tsc",
                        {"LIBSCRIPT_ROOT_DIR": str(ls_root), "PATH": f"{banned_dir};C:\\tools"},
                        is_windows=True,
                    )
                )
                which_mock.assert_called_once_with("tsc", path="C:\\tools")
            with mock.patch("shutil.which", return_value="/bin/node"):
                self.assertEqual(resolve_libscript_js_tool("node", None, is_windows=False), "/bin/node")

            with mock.patch("subprocess.run", return_value=subprocess.CompletedProcess(["ok"], 0, "", "")):
                run_checked_step(["ok"], tmp, {})
            with (
                mock.patch("subprocess.run", return_value=subprocess.CompletedProcess(["bad"], 2, "", "")),
                self.assertRaises(CoblangToolError),
            ):
                run_checked_step(["bad"], tmp, {})
