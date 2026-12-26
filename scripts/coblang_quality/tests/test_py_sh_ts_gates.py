# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Branch-complete unit tests for `py_sh_ts_gates` (`< 500` lines)."""

from __future__ import annotations

import json
import pathlib
import subprocess
import tempfile
import unittest
from typing import Protocol, TypedDict
from unittest import mock

from coblang_quality.py_sh_ts_gates import (
    audit_python_doc_coverage,
    execute_python_self_test_harness,
    verify_python_and_shell_lints,
    verify_python_branch_coverage,
    verify_ts_esm_glue_quality,
)
from coblang_quality.tests.test_toolchain_env import create_compliant_workspace


class SubprocessMockFn(Protocol):
    """Protocol for `subprocess.run` side-effect test callables without implicit `Any`."""

    def __call__(self, cmd: list[str], **_kw: object) -> subprocess.CompletedProcess[str]:
        """Simulates `subprocess.run`.

        Args:
            cmd: Command argv sequence.
            **_kw: Additional `subprocess.run` keyword arguments.

        Returns:
            Simulated `CompletedProcess[str]` outcome.
        """


class _CovSummaryDict(TypedDict):
    """Typed `coverage.py` per-file summary dictionary for unit tests.

    Attributes:
        num_statements: Total statement count.
        covered_lines: Executed statement count.
        num_branches: Total branch count.
        covered_branches: Executed branch count.
    """

    num_statements: int
    covered_lines: int
    num_branches: int
    covered_branches: int


class _CovEntryDict(TypedDict, total=False):
    """Typed `coverage.py` file entry dictionary for unit tests.

    Attributes:
        summary: Coverage metric totals.
        missing_lines: Uncovered line numbers.
        missing_branches: Uncovered branch arcs.
    """

    summary: _CovSummaryDict
    missing_lines: list[int]
    missing_branches: list[list[int]]


class PyShTsGatesTest(unittest.TestCase):
    """Unit tests covering `py_sh_ts_gates`."""

    def test_python_docs_lints_ts_glue_and_pycov(self) -> None:
        """Covers Python AST doc checks, `mypy`/`ruff`/`shellcheck`, TS glue, and `coverage.py`."""
        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            ok_ws = tmp / "ok"
            create_compliant_workspace(ok_ws)

            bad_py_ws = tmp / "bad_py"
            (bad_py_ws / "scripts").mkdir(parents=True)
            (bad_py_ws / "scripts" / ".venv").mkdir()
            (bad_py_ws / "scripts" / ".venv" / "ign.py").write_text("x=1\n", encoding="utf-8")
            (bad_py_ws / "scripts" / "dir.py").mkdir()
            (bad_py_ws / "scripts" / "undoc.py").write_text(
                "class UndocCls:\n    pass\n\n"
                "class DocCls:\n    '''Doc.\n\n    Attributes:\n        ok_field: Documented field.\n    '''\n"
                "    ok_field: int\n"
                "    missing_field: str\n"
                "    _priv_field: int\n"
                "    def m(self, a: int, /, b: int, *args: int, **kwargs: int) -> int:\n"
                "        '''Missing param/return/raises docs.'''\n"
                "        def inner() -> None:\n            raise KeyError('ignored')\n"
                "        if a == 1:\n            raise ValueError('v')\n"
                "        if a == 2:\n            raise self.CustomErr()\n"
                "        if a == 3:\n            raise (1)()\n"
                "        if a == 4:\n            raise\n"
                "        return b\n\n"
                "def no_doc() -> None:\n    pass\n",
                encoding="utf-8",
            )
            self.assertGreaterEqual(len(audit_python_doc_coverage(bad_py_ws)), 9)

            empty_ws = tmp / "empty"
            empty_ws.mkdir()
            driver_stub = tmp / "driver.py"
            self.assertEqual(verify_python_and_shell_lints(empty_ws), [])
            self.assertEqual(verify_python_branch_coverage(empty_ws, driver_stub), [])

            (ok_ws / "scripts" / "check.sh").write_text("#!/bin/sh\n", encoding="utf-8")
            with (
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["x"], 1, "", ""),
                ),
                mock.patch("shutil.which", return_value=None),
            ):
                self.assertEqual(verify_python_and_shell_lints(ok_ws), [])
            with (
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["x"], 0, "", ""),
                ),
                mock.patch("shutil.which", return_value="/bin/shellcheck"),
            ):
                self.assertEqual(verify_python_and_shell_lints(ok_ws), [])

            def _lint_fail(cmd: list[str], **_kw: object) -> subprocess.CompletedProcess[str]:
                """Simulates `--version` succeeding and lint invocations failing.

                Args:
                    cmd: Command argv list.
                    **_kw: Ignored keyword options.

                Returns:
                    Simulated `CompletedProcess[str]`.
                """
                return subprocess.CompletedProcess(cmd, 0 if "--version" in cmd else 1, "o", "e")

            with (
                mock.patch("subprocess.run", side_effect=_lint_fail),
                mock.patch("shutil.which", return_value="/bin/shellcheck"),
            ):
                self.assertEqual(len(verify_python_and_shell_lints(ok_ws)), 3)

            # TS/ESM glue gate
            self.assertEqual(verify_ts_esm_glue_quality(tmp, {}), [])
            wasm_src_dir = tmp / "crates" / "coblang-wasm" / "src"
            wasm_src_dir.mkdir(parents=True)
            (wasm_src_dir / "js_runtime_preamble.mjs.txt").write_text("export class MemoryVfs {}\n", encoding="utf-8")
            (wasm_src_dir / "js_instantiate_body.mjs.txt").write_text("export async function f() {\n", encoding="utf-8")
            (tmp / "scripts").mkdir(parents=True, exist_ok=True)
            (tmp / "scripts" / "test_wasm_js_glue.mjs").write_text("// test\n", encoding="utf-8")
            (wasm_src_dir / "ts_bindgen.rs").write_text("// malformed\n", encoding="utf-8")
            self.assertEqual(len(verify_ts_esm_glue_quality(tmp, {})), 1)
            (wasm_src_dir / "ts_bindgen.rs").write_text(
                'const DTS_HEADER_TYPES: &str = r#"export interface CoblangWasmExports {\n"#;\n'
                'fn f() {\n  out.push_str(r"}\nexport interface CoblangWasmInstance {\n");\n'
                '  out.push_str(r"}\n");\n}\n',
                encoding="utf-8",
            )
            with mock.patch(
                "coblang_quality.py_sh_ts_gates.resolve_libscript_js_tool",
                return_value=None,
            ):
                self.assertEqual(verify_ts_esm_glue_quality(tmp, {}), [])
            with (
                mock.patch(
                    "coblang_quality.py_sh_ts_gates.resolve_libscript_js_tool",
                    side_effect=lambda name, _e=None: f"/bin/{name}",
                ),
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["x"], 0, "", ""),
                ),
            ):
                self.assertEqual(verify_ts_esm_glue_quality(tmp, {}), [])
            with (
                mock.patch(
                    "coblang_quality.py_sh_ts_gates.resolve_libscript_js_tool",
                    side_effect=lambda name, _e=None: f"/bin/{name}",
                ),
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["x"], 1, "o", "e"),
                ),
            ):
                self.assertEqual(len(verify_ts_esm_glue_quality(tmp, {})), 2)

            # `execute_python_self_test_harness`
            tiny_lib = tmp / "tiny_lib.py"
            tiny_lib.write_text("X = 1\n", encoding="utf-8")
            tiny_main_ok = tmp / "tiny_main_ok.py"
            tiny_main_ok.write_text(
                "import sys\nif __name__ == '__main__':\n    sys.exit(0)\n",
                encoding="utf-8",
            )
            tiny_main_ret = tmp / "tiny_main_ret.py"
            tiny_main_ret.write_text("if __name__ == '__main__':\n    Y = 2\n", encoding="utf-8")
            execute_python_self_test_harness([tiny_lib, tiny_main_ok, tiny_main_ret])

            tiny_bad = tmp / "tiny_bad.py"
            tiny_bad.write_text(
                "import sys\nif __name__ == '__main__':\n    sys.exit(2)\n",
                encoding="utf-8",
            )
            with self.assertRaises(RuntimeError):
                execute_python_self_test_harness([tiny_bad])
            with (
                mock.patch("importlib.util.spec_from_file_location", return_value=None),
                self.assertRaises(RuntimeError),
            ):
                execute_python_self_test_harness([tiny_main_ok])

            # `verify_python_branch_coverage`
            (ok_ws / "scripts" / "check.sh").unlink()
            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["c"], 1, "", ""),
            ):
                self.assertEqual(len(verify_python_branch_coverage(ok_ws, driver_stub)), 1)
            with mock.patch(
                "subprocess.run",
                side_effect=[
                    subprocess.CompletedProcess(["c"], 0, "7.0", ""),
                    subprocess.CompletedProcess(["c"], 1, "", "run fail"),
                ],
            ):
                self.assertEqual(len(verify_python_branch_coverage(ok_ws, driver_stub)), 1)
            with mock.patch(
                "subprocess.run",
                side_effect=[
                    subprocess.CompletedProcess(["c"], 0, "7.0", ""),
                    subprocess.CompletedProcess(["c"], 0, "", ""),
                    subprocess.CompletedProcess(["c"], 1, "", "json fail"),
                ],
            ):
                self.assertEqual(len(verify_python_branch_coverage(ok_ws, driver_stub)), 1)

            helper_resolved = str((ok_ws / "scripts" / "helper.py").resolve())

            def _make_cov_mock(
                files_dict: dict[str, _CovEntryDict],
            ) -> SubprocessMockFn:
                """Creates a `subprocess.run` mock writing `files_dict` on `coverage json`.

                Args:
                    files_dict: Synthetic per-file coverage payload.

                Returns:
                    `subprocess.run` side-effect callable.
                """

                def _side_effect(cmd: list[str], **_kw: object) -> subprocess.CompletedProcess[str]:
                    """Writes `pycov.json` when `-o` is present.

                    Args:
                        cmd: Command argv list.
                        **_kw: Ignored keyword options.

                    Returns:
                        Simulated `CompletedProcess[str]`.
                    """
                    if "-o" in cmd:
                        out_f = pathlib.Path(cmd[cmd.index("-o") + 1])
                        out_f.write_text(json.dumps({"files": files_dict}), encoding="utf-8")
                    return subprocess.CompletedProcess(cmd, 0, "", "")

                return _side_effect

            with mock.patch(
                "subprocess.run",
                side_effect=_make_cov_mock(
                    {
                        helper_resolved: {
                            "summary": {
                                "num_statements": 3,
                                "covered_lines": 3,
                                "num_branches": 2,
                                "covered_branches": 2,
                            }
                        }
                    }
                ),
            ):
                self.assertEqual(verify_python_branch_coverage(ok_ws, driver_stub), [])
            with mock.patch("subprocess.run", side_effect=_make_cov_mock({})):
                self.assertEqual(len(verify_python_branch_coverage(ok_ws, driver_stub)), 1)
            with mock.patch(
                "subprocess.run",
                side_effect=_make_cov_mock(
                    {
                        helper_resolved: {
                            "summary": {
                                "num_statements": 3,
                                "covered_lines": 2,
                                "num_branches": 2,
                                "covered_branches": 1,
                            },
                            "missing_lines": [5, 7],
                            "missing_branches": [[3, 5]],
                        }
                    }
                ),
            ):
                self.assertEqual(len(verify_python_branch_coverage(ok_ws, driver_stub)), 1)
            extra_fn_py = ok_ws / "scripts" / "extra_fn.py"
            extra_fn_py.write_text(
                '"""Extra module."""\n\n'
                "def doc_only() -> None:\n"
                '    """Docstring-only function body."""\n\n'
                "def plain_fn() -> int:\n"
                "    return 1\n",
                encoding="utf-8",
            )
            extra_resolved = str(extra_fn_py.resolve())
            with mock.patch(
                "subprocess.run",
                side_effect=_make_cov_mock(
                    {
                        helper_resolved: {
                            "summary": {
                                "num_statements": 3,
                                "covered_lines": 3,
                                "num_branches": 2,
                                "covered_branches": 2,
                            },
                        },
                        extra_resolved: {
                            "summary": {
                                "num_statements": 2,
                                "covered_lines": 1,
                                "num_branches": 0,
                                "covered_branches": 0,
                            },
                            "missing_lines": [7],
                        },
                    }
                ),
            ):
                self.assertEqual(len(verify_python_branch_coverage(ok_ws, driver_stub)), 1)
            extra_fn_py.unlink()
