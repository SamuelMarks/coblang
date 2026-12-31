# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Branch-complete unit tests for `llvm_cov_gate` and `orchestrator` (`< 500` lines)."""

from __future__ import annotations

import json
import os
import pathlib
import subprocess
import tempfile
import unittest
from unittest import mock

from coblang_quality.errors import CoblangToolError
from coblang_quality.llvm_cov_gate import (
    _discover_windows_clang_profile_lib_dir,
    _resolve_clang_llvm_cov_tools,
    resolve_llvm_cov_dir,
    run_coverage_gate,
    verify_c_ffi_llvm_cov_harness,
    verify_wasm_guest_coverage_if_available,
)
from coblang_quality.orchestrator import (
    default_conformance_jobs,
    run_full_7_gate_pipeline,
    run_precommit_lint_pipeline,
    run_precommit_test_pipeline,
    verify_workspace_and_cleanroom_policies,
)
from coblang_quality.tests.test_py_sh_ts_gates import SubprocessMockFn
from coblang_quality.tests.test_toolchain_env import create_compliant_workspace
from coblang_quality.toolchain_env import StagedChangeDomains


class CovAndOrchestratorTest(unittest.TestCase):
    """Unit tests covering `llvm_cov_gate` and `orchestrator`."""

    def test_llvm_cov_c_ffi_and_orchestrator_pipelines(self) -> None:
        """Covers `llvm_cov_gate` (clean + incremental `--no-clean`) and `orchestrator`."""
        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            create_compliant_workspace(tmp)

            c1 = resolve_llvm_cov_dir(tmp, {"CARGO_LLVM_COV_TARGET_DIR": str(tmp / "c1")})
            self.assertTrue((c1 / "CACHEDIR.TAG").is_file())
            self.assertEqual(
                resolve_llvm_cov_dir(tmp, {"CARGO_TARGET_DIR": str(tmp / "t2")}),
                tmp / "t2" / "llvm-cov-coblang",
            )
            with (
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["c"], 1, "", "e"),
                ),
                self.assertRaises(CoblangToolError),
            ):
                resolve_llvm_cov_dir(tmp, {})
            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(
                    ["c"], 0, json.dumps({"target_directory": str(tmp / "t3")}), ""
                ),
            ):
                self.assertEqual(resolve_llvm_cov_dir(tmp, {}), tmp / "t3" / "llvm-cov-coblang")

            cov_dir = tmp / "cov_run"
            (cov_dir / "debug" / "build" / "coblang-stale").mkdir(parents=True)
            (cov_dir / "debug" / "coblang_old").write_bytes(b"X")
            (cov_dir / "stale.profraw").write_bytes(b"P")

            def _cov_gate_run(full_100: bool) -> SubprocessMockFn:
                """Creates a `subprocess.run` mock writing an `llvm-cov` summary JSON.

                Args:
                    full_100: `True` for 100% coverage, `False` for an uncovered branch.

                Returns:
                    `subprocess.run` side-effect callable.
                """

                def _runner(cmd: list[str], **_kw: object) -> subprocess.CompletedProcess[str]:
                    """Writes `llvm-cov-summary.json` when `--output-path` is present.

                    Args:
                        cmd: Command argv list.
                        **_kw: Ignored keyword options.

                    Returns:
                        Simulated `CompletedProcess[str]`.
                    """
                    if "--output-path" in cmd:
                        out_p = pathlib.Path(cmd[cmd.index("--output-path") + 1])
                        cov_b = 10 if full_100 else 9
                        payload = {
                            "data": [
                                {
                                    "totals": {
                                        "functions": {
                                            "count": 0,
                                            "covered": 0,
                                            "percent": 100.0,
                                        },
                                        "lines": {
                                            "count": 20,
                                            "covered": 20,
                                            "percent": 100.0,
                                        },
                                        "branches": {
                                            "count": 10,
                                            "covered": cov_b,
                                            "percent": cov_b * 10.0,
                                        },
                                        "regions": {
                                            "count": 30,
                                            "covered": 30,
                                            "percent": 100.0,
                                        },
                                    },
                                    "files": [
                                        {
                                            "filename": "src/ok.rs",
                                            "summary": {"branches": {"count": 5, "covered": 5}},
                                        },
                                        {
                                            "filename": "src/miss.rs",
                                            "summary": {
                                                "branches": {
                                                    "count": 5,
                                                    "covered": 5 if full_100 else 4,
                                                }
                                            },
                                        },
                                    ],
                                }
                            ]
                        }
                        out_p.write_text(json.dumps(payload), encoding="utf-8")
                    return subprocess.CompletedProcess(cmd, 0, "", "")

                return _runner

            with (
                mock.patch("subprocess.run", side_effect=_cov_gate_run(True)),
                mock.patch("coblang_quality.llvm_cov_gate.verify_c_ffi_llvm_cov_harness"),
                mock.patch("coblang_quality.llvm_cov_gate.verify_wasm_guest_coverage_if_available"),
            ):
                run_coverage_gate(
                    tmp,
                    {"CARGO_LLVM_COV_TARGET_DIR": str(cov_dir)},
                    clean_workspace=False,
                    run_doctests=False,
                )
                self.assertTrue((cov_dir / ".cov-toolchain-stamp.json").is_file())
                (cov_dir / "stale.profraw").write_bytes(b"P")
                run_coverage_gate(
                    tmp,
                    {"CARGO_LLVM_COV_TARGET_DIR": str(cov_dir)},
                    clean_workspace=False,
                    run_doctests=True,
                )
                self.assertFalse((cov_dir / "stale.profraw").exists())
                (tmp / "Cargo.lock").write_text("# lock\n", encoding="utf-8")
                run_coverage_gate(
                    tmp,
                    {"CARGO_LLVM_COV_TARGET_DIR": str(cov_dir)},
                    clean_workspace=True,
                    run_doctests=False,
                )
                (tmp / "Cargo.lock").unlink()

            with (
                mock.patch("subprocess.run", side_effect=_cov_gate_run(False)),
                self.assertRaises(CoblangToolError),
            ):
                run_coverage_gate(tmp, {"CARGO_LLVM_COV_TARGET_DIR": str(cov_dir)})

            verify_wasm_guest_coverage_if_available(tmp, {}, is_windows=False)
            wasm_py = tmp / "scripts" / "wasm_guest_coverage.py"
            wasm_py.write_text("# stub\n", encoding="utf-8")
            verify_wasm_guest_coverage_if_available(tmp, {}, is_windows=True)
            verify_wasm_guest_coverage_if_available(tmp, {"PATH": ""}, is_windows=False)
            cached_ad = tmp / ".wasm-cache" / "adapters" / "wasi_snapshot_preview1.command.wasm"
            cached_ad.parent.mkdir(parents=True)
            cached_ad.write_text("", encoding="utf-8")
            with mock.patch("shutil.which", return_value=None):
                verify_wasm_guest_coverage_if_available(tmp, {"PATH": ""}, is_windows=False)
            with (
                mock.patch("shutil.which", return_value="/usr/bin/wasmtime"),
                mock.patch("coblang_quality.llvm_cov_gate.run_checked_step") as m_ad_step,
            ):
                verify_wasm_guest_coverage_if_available(tmp, {}, is_windows=False)
                m_ad_step.assert_called_once()
            cached_wt = tmp / ".wasm-cache" / "wasmtime" / "bin" / "wasmtime"
            cached_wt.parent.mkdir(parents=True)
            cached_wt.write_text("", encoding="utf-8")
            with mock.patch("coblang_quality.llvm_cov_gate.run_checked_step") as m_step:
                verify_wasm_guest_coverage_if_available(tmp, {}, is_windows=False)
                m_step.assert_called_once()
            wasm_py.unlink()

            with self.assertRaises(CoblangToolError):
                verify_c_ffi_llvm_cov_harness(tmp, {})
            harness_file = tmp / "tests" / "c_ffi_coverage" / "src" / "c_ffi_coverage_harness.c"
            harness_file.parent.mkdir(parents=True, exist_ok=True)
            harness_file.write_text("int main(void) { return 0; }\n", encoding="utf-8")
            fake_llvm = tmp / "llvm_win"
            (fake_llvm / "bin").mkdir(parents=True)
            for tool in ("clang.exe", "llvm-profdata.exe", "llvm-cov.exe"):
                (fake_llvm / "bin" / tool).write_text("", encoding="utf-8")
            fake_llvm_unix = tmp / "llvm_unix"
            (fake_llvm_unix / "bin").mkdir(parents=True)
            for tool in ("clang", "llvm-profdata", "llvm-cov"):
                (fake_llvm_unix / "bin" / tool).write_text("", encoding="utf-8")
            fake_llvm_prof = tmp / "llvm_win_with_prof"
            (fake_llvm_prof / "bin").mkdir(parents=True)
            for tool in ("clang.exe", "llvm-profdata.exe", "llvm-cov.exe"):
                (fake_llvm_prof / "bin" / tool).write_text("", encoding="utf-8")
            prof_alt_dir = fake_llvm_prof / "lib" / "clang" / "20" / "lib" / "windows"
            prof_alt_dir.mkdir(parents=True)
            (prof_alt_dir / "clang_rt.profile-x86_64.lib").write_bytes(b"LIB")
            with (
                mock.patch("coblang_quality.llvm_cov_gate._DEFAULT_LLVM_STATIC_PREFIXES", ()),
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["c"], 1, "", ""),
                ),
            ):
                self.assertTrue(
                    _resolve_clang_llvm_cov_tools({"MLIR_SYS_230_PREFIX": str(fake_llvm)}, is_windows=True)[0].endswith(
                        "clang.exe"
                    )
                )
                self.assertEqual(
                    _resolve_clang_llvm_cov_tools(
                        {
                            "MLIR_SYS_230_PREFIX": str(fake_llvm),
                            "MLIR_SYS_200_PREFIX": str(fake_llvm_prof),
                        },
                        is_windows=True,
                    )[0],
                    str(fake_llvm_prof / "bin" / "clang.exe"),
                )
                self.assertTrue(
                    _resolve_clang_llvm_cov_tools(
                        {"llvmX64": str(fake_llvm / "bin"), "VCINSTALLDIR": str(tmp / "vc_none")},
                        is_windows=True,
                    )[0].endswith("clang.exe")
                )
            with (
                mock.patch.object(pathlib.Path, "is_file", return_value=False),
                mock.patch(
                    "shutil.which",
                    side_effect=[
                        "/bin/clang",
                        "/bin/llvm-profdata",
                        "/bin/llvm-cov",
                    ],
                ),
            ):
                self.assertEqual(
                    _resolve_clang_llvm_cov_tools({"PATH": "/bin"}, is_windows=False)[0],
                    "/bin/clang",
                )
            with (
                mock.patch.object(pathlib.Path, "is_file", return_value=False),
                mock.patch("shutil.which", return_value=None),
                self.assertRaises(CoblangToolError),
            ):
                _resolve_clang_llvm_cov_tools({"PATH": r"C:\mingw64\bin;C:\llvm\bin"}, is_windows=True)

            clang_exe_str = str(fake_llvm / "bin" / "clang.exe")
            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["c"], 1, "", ""),
            ):
                self.assertIsNone(_discover_windows_clang_profile_lib_dir(clang_exe_str))
            res_root = tmp / "clang_res"
            (res_root / "lib" / "windows").mkdir(parents=True)
            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["c"], 0, f"{res_root}\n", ""),
            ):
                self.assertIsNone(
                    _discover_windows_clang_profile_lib_dir(
                        str(tmp / "no_a" / "no_b" / "bin" / "clang.exe"),
                        {"VCINSTALLDIR": "", "VCToolsInstallDir": ""},
                    )
                )
            vc_tools_dir = tmp / "vctools_mock"
            (vc_tools_dir / "lib" / "x64").mkdir(parents=True)
            (vc_tools_dir / "lib" / "x64" / "clang_rt.profile-x86_64.lib").write_bytes(b"LIB")
            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["c"], 1, "", ""),
            ):
                self.assertEqual(
                    _discover_windows_clang_profile_lib_dir(
                        str(tmp / "no_a" / "no_b" / "bin" / "clang.exe"),
                        {
                            "VCINSTALLDIR": str(tmp / "vc_empty"),
                            "VCToolsInstallDir": str(vc_tools_dir),
                        },
                    ),
                    str(vc_tools_dir / "lib" / "x64"),
                )
            prof_win_dir = fake_llvm / "lib" / "clang" / "20" / "lib" / "windows"
            prof_win_dir.mkdir(parents=True)
            (prof_win_dir / "clang_rt.profile-x86_64.lib").write_bytes(b"LIB")
            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["c"], 1, "", ""),
            ):
                self.assertEqual(_discover_windows_clang_profile_lib_dir(clang_exe_str), str(prof_win_dir))

            env_win = {"MLIR_SYS_230_PREFIX": str(fake_llvm)}
            env_unix = {"MLIR_SYS_230_PREFIX": str(fake_llvm_unix)}
            with (
                mock.patch("coblang_quality.llvm_cov_gate._DEFAULT_LLVM_STATIC_PREFIXES", ()),
                mock.patch("coblang_quality.llvm_cov_gate.run_checked_step"),
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["c"], 1, "", "err"),
                ),
                self.assertRaises(CoblangToolError),
            ):
                verify_c_ffi_llvm_cov_harness(tmp, env_win, is_windows=True)
            (prof_win_dir / "clang_rt.profile-x86_64.lib").unlink()

            bad_c_json = json.dumps(
                {
                    "data": [
                        {
                            "files": [
                                {
                                    "filename": "crates/coblang-rt-abi/include/libcob.h",
                                    "summary": {
                                        "functions": {"count": 5, "covered": 5},
                                        "lines": {"count": 10, "covered": 9},
                                        "branches": {"count": 4, "covered": 4},
                                        "regions": {"count": 8, "covered": 8},
                                    },
                                }
                            ]
                        }
                    ]
                }
            )
            with (
                mock.patch("coblang_quality.llvm_cov_gate._DEFAULT_LLVM_STATIC_PREFIXES", ()),
                mock.patch("coblang_quality.llvm_cov_gate.run_checked_step"),
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["c"], 0, bad_c_json, ""),
                ),
                self.assertRaises(CoblangToolError),
            ):
                verify_c_ffi_llvm_cov_harness(tmp, env_win, is_windows=True)

            ok_c_json = json.dumps(
                {
                    "data": [
                        {
                            "files": [
                                {
                                    "filename": "/ws/crates/coblang-rt-abi/include/libcob.h",
                                    "summary": {
                                        "functions": {"count": 5, "covered": 5},
                                        "lines": {"count": 10, "covered": 10},
                                        "branches": {"count": 4, "covered": 4},
                                        "regions": {"count": 8, "covered": 8},
                                    },
                                },
                                {
                                    "filename": "/ws/tools/scaffold-driver/src/sigterm_shim_core.c",
                                    "summary": {
                                        "functions": {"count": 2, "covered": 2},
                                        "lines": {"count": 6, "covered": 6},
                                        "branches": {"count": 2, "covered": 2},
                                        "regions": {"count": 4, "covered": 4},
                                    },
                                },
                            ]
                        }
                    ]
                }
            )
            with (
                mock.patch("coblang_quality.llvm_cov_gate._DEFAULT_LLVM_STATIC_PREFIXES", ()),
                mock.patch("coblang_quality.llvm_cov_gate.run_checked_step"),
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["c"], 0, ok_c_json, ""),
                ),
            ):
                verify_c_ffi_llvm_cov_harness(tmp, env_unix, is_windows=False)

            harness_file.unlink()
            with (
                mock.patch(
                    "coblang_quality.orchestrator.verify_python_and_shell_lints",
                    return_value=[],
                ),
                mock.patch(
                    "coblang_quality.orchestrator.verify_python_branch_coverage",
                    return_value=[],
                ),
                mock.patch(
                    "coblang_quality.orchestrator.verify_shell_branch_coverage",
                    return_value=[],
                ),
            ):
                self.assertEqual(verify_workspace_and_cleanroom_policies(tmp), [])
                self.assertEqual(
                    verify_workspace_and_cleanroom_policies(tmp, driver_script=tmp / "d.py"),
                    [],
                )

            with mock.patch.dict(os.environ, {"COBLANG_TEST_JOBS": "6"}):
                self.assertEqual(default_conformance_jobs(), 6)
            with mock.patch.dict(os.environ, {"COBLANG_TEST_JOBS": ""}):
                self.assertGreaterEqual(default_conformance_jobs(), 1)

            env_p = {"CARGO_LLVM_COV_TARGET_DIR": str(cov_dir)}
            with (
                mock.patch(
                    "coblang_quality.orchestrator.detect_staged_change_domains",
                    return_value=StagedChangeDomains(False, False, True),
                ),
                mock.patch("coblang_quality.orchestrator.run_checked_step"),
                mock.patch(
                    "coblang_quality.orchestrator.verify_core_rust_and_repo_policies",
                    return_value=[],
                ),
            ):
                self.assertEqual(run_precommit_lint_pipeline(tmp, env_p), 0)
            with (
                mock.patch(
                    "coblang_quality.orchestrator.detect_staged_change_domains",
                    return_value=StagedChangeDomains(False, False, True),
                ),
                mock.patch("coblang_quality.orchestrator.run_checked_step"),
                mock.patch(
                    "coblang_quality.orchestrator.verify_core_rust_and_repo_policies",
                    return_value=["bad"],
                ),
            ):
                self.assertEqual(run_precommit_lint_pipeline(tmp, env_p), 1)

            with (
                mock.patch(
                    "coblang_quality.orchestrator.detect_staged_change_domains",
                    return_value=StagedChangeDomains(False, True, False),
                ),
                mock.patch("coblang_quality.orchestrator.run_checked_step"),
                mock.patch(
                    "coblang_quality.orchestrator.verify_workspace_and_cleanroom_policies",
                    return_value=[],
                ),
            ):
                self.assertEqual(run_precommit_lint_pipeline(tmp, env_p), 0)
            with (
                mock.patch(
                    "coblang_quality.orchestrator.detect_staged_change_domains",
                    return_value=StagedChangeDomains(False, True, False),
                ),
                mock.patch("coblang_quality.orchestrator.run_checked_step"),
                mock.patch(
                    "coblang_quality.orchestrator.verify_workspace_and_cleanroom_policies",
                    return_value=["py fail"],
                ),
            ):
                self.assertEqual(run_precommit_lint_pipeline(tmp, env_p), 1)

            with (
                mock.patch(
                    "coblang_quality.orchestrator.detect_staged_change_domains",
                    return_value=StagedChangeDomains(True, False, False),
                ),
                mock.patch("coblang_quality.orchestrator.run_checked_step"),
                mock.patch(
                    "coblang_quality.orchestrator.verify_workspace_and_cleanroom_policies",
                    return_value=[],
                ),
            ):
                self.assertEqual(run_precommit_lint_pipeline(tmp, env_p), 0)
            with (
                mock.patch(
                    "coblang_quality.orchestrator.detect_staged_change_domains",
                    return_value=StagedChangeDomains(True, False, False),
                ),
                mock.patch("coblang_quality.orchestrator.run_checked_step"),
                mock.patch(
                    "coblang_quality.orchestrator.verify_workspace_and_cleanroom_policies",
                    return_value=["pol fail"],
                ),
            ):
                self.assertEqual(run_precommit_lint_pipeline(tmp, env_p), 1)

            (cov_dir / "llvm-cov-summary.json").write_text("{}", encoding="utf-8")
            with mock.patch(
                "coblang_quality.orchestrator.detect_staged_change_domains",
                return_value=StagedChangeDomains(False, True, False),
            ):
                self.assertEqual(run_precommit_test_pipeline(tmp, env_p, jobs=2), 0)
            with (
                mock.patch(
                    "coblang_quality.orchestrator.detect_staged_change_domains",
                    return_value=StagedChangeDomains(True, False, False),
                ),
                mock.patch("coblang_quality.orchestrator.run_coverage_gate"),
                mock.patch("coblang_quality.orchestrator.run_checked_step"),
            ):
                self.assertEqual(run_precommit_test_pipeline(tmp, env_p, jobs=2), 0)

            with (
                mock.patch("coblang_quality.orchestrator.run_checked_step"),
                mock.patch(
                    "coblang_quality.orchestrator.verify_workspace_and_cleanroom_policies",
                    return_value=[],
                ),
                mock.patch("coblang_quality.orchestrator.run_coverage_gate"),
            ):
                self.assertEqual(run_full_7_gate_pipeline(tmp, env_p, jobs=2), 0)
                self.assertEqual(run_full_7_gate_pipeline(tmp, env_p, jobs=2, no_cache=False), 0)
            with (
                mock.patch("coblang_quality.orchestrator.run_checked_step"),
                mock.patch(
                    "coblang_quality.orchestrator.verify_workspace_and_cleanroom_policies",
                    return_value=["g5"],
                ),
            ):
                self.assertEqual(run_full_7_gate_pipeline(tmp, env_p, jobs=2), 1)
