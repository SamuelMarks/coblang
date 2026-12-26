# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Per-module `< 500`-line branch-complete unit test suites for `coblang_quality`."""

from __future__ import annotations

import pathlib
import tempfile
import unittest
from collections.abc import Callable
from unittest import mock

from coblang_quality.errors import CoblangToolError, CoblangToolErrorCode
from coblang_quality.tests.test_cov_and_orchestrator import CovAndOrchestratorTest
from coblang_quality.tests.test_py_sh_ts_gates import PyShTsGatesTest
from coblang_quality.tests.test_rust_policy_and_shell import RustPolicyAndShellCovTest
from coblang_quality.tests.test_staged_and_scoped import StagedAndScopedGatesTest
from coblang_quality.tests.test_toolchain_env import ToolchainEnvTest


def run_all_quality_self_tests(
    repo_root: pathlib.Path,
    cli_main: Callable[[list[str]], int],
) -> int:
    """Runs all `coblang_quality` unit tests plus `check_quality.py` CLI flag verification.

    Args:
        repo_root: Repository root directory.
        cli_main: `check_quality.main` callable.

    Returns:
        Exit status `0` on success, `1` on failure.
    """
    assert repo_root.is_dir()
    with tempfile.TemporaryDirectory() as tmp_str:
        tmp = pathlib.Path(tmp_str)
        tiny_py = tmp / "driver_ok.py"
        tiny_py.write_text("X = 1\n", encoding="utf-8")
        assert cli_main(["--pycov-driver", str(tiny_py)]) == 0
        bad_py = tmp / "driver_bad.py"
        bad_py.write_text(
            "import sys\nif __name__ == '__main__':\n    sys.exit(3)\n",
            encoding="utf-8",
        )
        assert cli_main(["--pycov-driver", str(bad_py)]) == 1

        with mock.patch("coblang_quality.verify_workspace_and_cleanroom_policies", return_value=[]):
            assert cli_main(["--policy-only", "--repo-root", str(tmp)]) == 0
        with mock.patch(
            "coblang_quality.verify_workspace_and_cleanroom_policies",
            return_value=["bad"],
        ):
            assert cli_main(["--policy-only", "--repo-root", str(tmp)]) == 1

        with (
            mock.patch("coblang_quality.configure_quality_env", return_value={}),
            mock.patch("coblang_quality.run_precommit_lint_pipeline", return_value=0),
            mock.patch("coblang_quality.run_precommit_test_pipeline", return_value=0),
            mock.patch("coblang_quality.run_full_7_gate_pipeline", return_value=0),
            mock.patch.dict("os.environ", {}, clear=False),
        ):
            assert cli_main(["--precommit-lint", "--repo-root", str(tmp)]) == 0
            assert cli_main(["--precommit-test", "--repo-root", str(tmp)]) == 0
            assert cli_main(["--repo-root", str(tmp), "--jobs", "2", "--clean-cov", "--no-cache"]) == 0

        with (
            mock.patch("coblang_quality.configure_quality_env", return_value={}),
            mock.patch(
                "coblang_quality.run_full_7_gate_pipeline",
                side_effect=CoblangToolError(CoblangToolErrorCode.SUBPROCESS_FAILED, "fmt", "boom"),
            ),
        ):
            assert cli_main(["--repo-root", str(tmp)]) == 1

    loader = unittest.defaultTestLoader
    suite = unittest.TestSuite(
        [
            loader.loadTestsFromTestCase(ToolchainEnvTest),
            loader.loadTestsFromTestCase(RustPolicyAndShellCovTest),
            loader.loadTestsFromTestCase(PyShTsGatesTest),
            loader.loadTestsFromTestCase(CovAndOrchestratorTest),
            loader.loadTestsFromTestCase(StagedAndScopedGatesTest),
        ]
    )
    result = unittest.TextTestRunner(verbosity=0).run(suite)
    print("check_quality.py: self-test and policy verification passed.")
    return 0 if result.wasSuccessful() else 1


__all__ = [
    "CovAndOrchestratorTest",
    "PyShTsGatesTest",
    "RustPolicyAndShellCovTest",
    "StagedAndScopedGatesTest",
    "ToolchainEnvTest",
    "run_all_quality_self_tests",
]
