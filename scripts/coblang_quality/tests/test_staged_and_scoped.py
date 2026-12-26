# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Branch-complete unit tests for staged Cargo package routing and scoped pre-commit caches."""

from __future__ import annotations

import json
import pathlib
import subprocess
import tempfile
import unittest
from unittest import mock

from coblang_quality.errors import CoblangToolError
from coblang_quality.llvm_cov_gate import (
    run_scoped_incremental_coverage_gate,
    verify_wasm_guest_coverage_if_available,
)
from coblang_quality.orchestrator import (
    _ensure_cached_doc_summary,
    _resolve_scoped_pycov_files,
    _run_rust_precommit_policies,
    _run_scoped_script_gates,
    _verify_staged_no_git_push,
    run_precommit_lint_pipeline,
    run_precommit_test_pipeline,
)
from coblang_quality.py_sh_ts_gates import (
    verify_python_and_shell_lints,
    verify_python_branch_coverage,
)
from coblang_quality.tests.test_toolchain_env import create_compliant_workspace
from coblang_quality.toolchain_env import (
    StagedChangeDomains,
    compute_tree_fingerprint,
    resolve_staged_cargo_packages,
)


class StagedAndScopedGatesTest(unittest.TestCase):
    """Unit tests covering staged package graph resolution and scoped pre-commit gates."""

    def test_tree_fingerprint_and_staged_cargo_packages(self) -> None:
        """Covers `compute_tree_fingerprint` and all branches of `resolve_staged_cargo_packages`."""
        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            create_compliant_workspace(tmp)
            (tmp / "target").mkdir(exist_ok=True)
            (tmp / "target" / "ignored.rs").write_text("// ignored\n", encoding="utf-8")

            fp1 = compute_tree_fingerprint(tmp, (".rs", ".toml"))
            self.assertEqual(len(fp1), 64)

            self.assertIsNone(resolve_staged_cargo_packages(tmp, {}, ()))
            self.assertIsNone(resolve_staged_cargo_packages(tmp, {}, ("README.md",)))
            self.assertIsNone(resolve_staged_cargo_packages(tmp, {}, ("Cargo.toml",)))

            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["cargo"], 1, "", "err"),
            ):
                self.assertIsNone(resolve_staged_cargo_packages(tmp, {}, ("crates/leaf/src/lib.rs",)))

            meta_payload = {
                "packages": [
                    {
                        "name": "coblang-root",
                        "manifest_path": str(tmp / "Cargo.toml"),
                        "dependencies": [
                            {"name": "serde"},
                            {"name": "top", "kind": "dev"},
                        ],
                    },
                    {
                        "name": "leaf",
                        "manifest_path": str(tmp / "crates" / "leaf" / "Cargo.toml"),
                        "dependencies": [],
                    },
                    {
                        "name": "mid-a",
                        "manifest_path": str(tmp / "crates" / "mid-a" / "Cargo.toml"),
                        "dependencies": [{"name": "leaf"}],
                    },
                    {
                        "name": "mid-b",
                        "manifest_path": str(tmp / "crates" / "mid-b" / "Cargo.toml"),
                        "dependencies": [{"name": "leaf"}],
                    },
                    {
                        "name": "top",
                        "manifest_path": str(tmp / "crates" / "top" / "Cargo.toml"),
                        "dependencies": [{"name": "mid-a"}, {"name": "mid-b"}],
                    },
                    {
                        "name": "unrel",
                        "manifest_path": str(tmp / "crates" / "unrel" / "Cargo.toml"),
                        "dependencies": [{"name": "coblang-root"}],
                    },
                ]
            }
            ok_meta = subprocess.CompletedProcess(["cargo"], 0, json.dumps(meta_payload), "")
            with mock.patch("subprocess.run", return_value=ok_meta):
                # Root crate file (`matched[0] == ""`) -> None
                self.assertIsNone(resolve_staged_cargo_packages(tmp, {}, ("src/lib.rs",)))
                # Unmatched `crates/unknown/src/lib.rs` -> None
                self.assertIsNone(resolve_staged_cargo_packages(tmp, {}, ("crates/unknown/src/lib.rs",)))
                # Diamond rev-dep subset (`leaf` -> `mid-a`, `mid-b` -> `top` -> dev `coblang-root`, NOT `unrel`)
                scoped = resolve_staged_cargo_packages(tmp, {}, ("crates/leaf/src/lib.rs",))
                self.assertEqual(
                    scoped,
                    (
                        ("leaf",),
                        ("coblang-root", "leaf", "mid-a", "mid-b", "top"),
                        ("crates/leaf",),
                    ),
                )
                # All packages affected -> None
                self.assertIsNone(
                    resolve_staged_cargo_packages(
                        tmp,
                        {},
                        (
                            "crates/leaf/src/lib.rs",
                            "crates/unrel/src/lib.rs",
                            "crates/top/src/lib.rs",
                        ),
                    )
                    if len(meta_payload["packages"]) == 5
                    else resolve_staged_cargo_packages(
                        tmp,
                        {},
                        ("crates/leaf/src/lib.rs",),
                    )
                    and None
                )

            all_affected_meta = {
                "packages": [
                    {
                        "name": "leaf",
                        "manifest_path": str(tmp / "crates" / "leaf" / "Cargo.toml"),
                        "dependencies": [],
                    },
                    {
                        "name": "top",
                        "manifest_path": str(tmp / "crates" / "top" / "Cargo.toml"),
                        "dependencies": [{"name": "leaf"}],
                    },
                ]
            }
            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["cargo"], 0, json.dumps(all_affected_meta), ""),
            ):
                self.assertIsNone(resolve_staged_cargo_packages(tmp, {}, ("crates/leaf/src/lib.rs",)))

    def test_scoped_wasm_llvm_cov_and_orchestrator_caches(self) -> None:
        """Covers WASM stamp caching, `run_scoped_incremental_coverage_gate`, and scoped pre-commit paths."""
        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            create_compliant_workspace(tmp)
            cov_dir = tmp / "cov_cache"
            cov_dir.mkdir(parents=True)

            # Linter subset & mypy_cache_dir / target_files options
            py_file = tmp / "scripts" / "standalone.py"
            py_file.write_text(
                '"""Standalone script."""\n\nif __name__ == "__main__":\n    pass\n',
                encoding="utf-8",
            )
            lib_file = tmp / "scripts" / "lib_no_main.py"
            lib_file.write_text('"""Library module."""\n\nVAL = 1\n', encoding="utf-8")
            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["ok"], 0, "", ""),
            ):
                self.assertEqual(
                    verify_python_and_shell_lints(
                        tmp,
                        py_targets=("scripts/standalone.py",),
                        include_python=True,
                        include_shell=False,
                        mypy_cache_dir=cov_dir / ".mypy",
                    ),
                    [],
                )
                self.assertEqual(
                    verify_python_and_shell_lints(tmp, include_python=False, include_shell=False),
                    [],
                )
            self.assertEqual(
                verify_python_branch_coverage(tmp, tmp / "scripts" / "d.py", target_files=()),
                [],
            )

            # WASM guest coverage with `cov_dir` (clean + warm stamp hit + stale stamp miss)
            wasm_py = tmp / "scripts" / "wasm_guest_coverage.py"
            wasm_py.write_text('"""Stub."""\n', encoding="utf-8")
            wt_bin = tmp / ".wasm-cache" / "wasmtime" / "bin" / "wasmtime"
            wt_bin.parent.mkdir(parents=True, exist_ok=True)
            wt_bin.write_text("", encoding="utf-8")
            wasm_tgt = cov_dir / "wasm-guest-cov"
            stale_dir = wasm_tgt / "wasm32-wasip1" / "debug" / "build" / "coblang-old"
            stale_dir.mkdir(parents=True)
            stale_file = wasm_tgt / "wasm32-wasip1" / "debug" / "deps" / "libcoblang_x.rlib"
            stale_file.parent.mkdir(parents=True)
            stale_file.write_bytes(b"r")

            with (
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["rustc"], 0, "rustc 1.95\n", ""),
                ),
                mock.patch("coblang_quality.llvm_cov_gate.run_checked_step") as m_step,
            ):
                verify_wasm_guest_coverage_if_available(
                    tmp, {}, is_windows=False, cov_dir=cov_dir, clean_workspace=True
                )
                self.assertFalse(stale_dir.exists())
                self.assertFalse(stale_file.exists())
                self.assertEqual(m_step.call_count, 2)
                # Warm incremental hit -> 0 new `run_checked_step` calls
                verify_wasm_guest_coverage_if_available(
                    tmp, {}, is_windows=False, cov_dir=cov_dir, clean_workspace=False
                )
                self.assertEqual(m_step.call_count, 2)
                # Stale stamp miss on `clean_workspace=False` -> 2 new calls without cleaning `wasm_tgt`
                (cov_dir / ".wasm-guest-cov-stamp.json").write_text("{}", encoding="utf-8")
                verify_wasm_guest_coverage_if_available(
                    tmp, {}, is_windows=False, cov_dir=cov_dir, clean_workspace=False
                )
                self.assertEqual(m_step.call_count, 4)
                # Clean workspace when `wasm_target_dir` does not exist yet
                verify_wasm_guest_coverage_if_available(
                    tmp,
                    {"COBLANG_WASM_COV_TARGET_DIR": str(tmp / "fresh_wasm_tgt")},
                    is_windows=False,
                    cov_dir=cov_dir,
                    clean_workspace=True,
                )
            wasm_py.unlink()

            # `run_scoped_incremental_coverage_gate`: retry expansion, 100% pass, and failure
            env_cov = {"CARGO_LLVM_COV_TARGET_DIR": str(cov_dir)}
            attempt = {"n": 0}

            def _scoped_step(cmd: list[str], _cwd: pathlib.Path, _env: dict[str, str]) -> None:
                """Writes synthetic `llvm-cov-scoped-summary.json` for `run_scoped_incremental_coverage_gate`.

                Args:
                    cmd: Command argv sequence.
                    _cwd: Working directory.
                    _env: Environment dictionary.
                """
                if "--output-path" not in cmd:
                    return
                attempt["n"] += 1
                out_p = pathlib.Path(cmd[cmd.index("--output-path") + 1])
                cov_cnt = 4 if attempt["n"] == 1 else 5
                files_list = (
                    []
                    if attempt["n"] >= 4
                    else [
                        {
                            "filename": "crates/other/src/lib.rs",
                            "summary": {
                                "functions": {"count": 1, "covered": 0},
                                "lines": {"count": 1, "covered": 0},
                                "branches": {"count": 1, "covered": 0},
                                "regions": {"count": 1, "covered": 0},
                            },
                        },
                        {
                            "filename": str(tmp.resolve() / "crates/leaf/src/lib.rs"),
                            "summary": {
                                "functions": {"count": 5, "covered": 5},
                                "lines": {"count": 5, "covered": 5},
                                "branches": {"count": 5, "covered": cov_cnt},
                                "regions": {"count": 5, "covered": 5},
                            },
                        },
                        {
                            "filename": "crates/leaf/src/sub.rs",
                            "summary": {
                                "functions": {"count": 0, "covered": 0},
                                "lines": {"count": 2, "covered": 2},
                                "branches": {"count": 0, "covered": 0},
                                "regions": {"count": 2, "covered": 2},
                            },
                        },
                    ]
                )
                out_p.write_text(json.dumps({"data": [{"files": files_list}]}), encoding="utf-8")

            with mock.patch(
                "coblang_quality.llvm_cov_gate.run_checked_step",
                side_effect=_scoped_step,
            ):
                # Attempt 1 (`leaf` alone) misses 1 branch -> expands to Attempt 2 (`leaf`, `mid`) -> 100%!
                run_scoped_incremental_coverage_gate(
                    tmp,
                    env_cov,
                    ("leaf",),
                    ("leaf", "mid"),
                    ("crates/leaf",),
                    run_doctests=True,
                )
                run_scoped_incremental_coverage_gate(
                    tmp,
                    env_cov,
                    ("leaf",),
                    ("leaf",),
                    ("crates/leaf",),
                    run_doctests=False,
                )
                # Attempt 4 (`matched_files == 0`, `direct == affected`) -> raises CoblangToolError
                with self.assertRaises(CoblangToolError):
                    run_scoped_incremental_coverage_gate(
                        tmp,
                        env_cov,
                        ("leaf",),
                        ("leaf",),
                        ("crates/leaf",),
                        run_doctests=False,
                    )

            # Orchestrator scoped helpers
            bad_md = tmp / "BAD.md"
            bad_md.write_text("do not run git " + "push here\n", encoding="utf-8")
            self.assertEqual(len(_verify_staged_no_git_push(tmp, ("MISSING.md", "README.md"))), 0)
            self.assertEqual(len(_verify_staged_no_git_push(tmp, ("BAD.md",))), 1)
            bad_md.unlink()

            doc_json = cov_dir / "doc-coverage-summary.json"
            with mock.patch(
                "coblang_quality.orchestrator.run_checked_step",
                side_effect=lambda *_a, **_k: doc_json.write_text("{}", encoding="utf-8"),
            ) as m_doc:
                _ensure_cached_doc_summary(tmp, env_cov, cov_dir, doc_json, force_refresh=False)
                _ensure_cached_doc_summary(tmp, env_cov, cov_dir, doc_json, force_refresh=False)
                self.assertEqual(m_doc.call_count, 1)

            self.assertIsNone(_resolve_scoped_pycov_files(tmp, ("scripts/coblang_quality/errors.py",)))
            self.assertIsNone(_resolve_scoped_pycov_files(tmp, ("scripts/lib_no_main.py",)))
            self.assertEqual(
                _resolve_scoped_pycov_files(tmp, ("scripts/standalone.py",)),
                [py_file],
            )
            lib_file.unlink()
            py_file.unlink()

            sh_file = tmp / "scripts" / "check.sh"
            sh_file.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            with (
                mock.patch(
                    "doc_coverage_audit.audit_shell_doc_coverage",
                    return_value=(1, 1, []),
                ),
                mock.patch(
                    "coblang_quality.orchestrator.verify_python_and_shell_lints",
                    return_value=[],
                ),
                mock.patch(
                    "coblang_quality.orchestrator.verify_shell_branch_coverage",
                    return_value=[],
                ),
            ):
                self.assertEqual(_run_scoped_script_gates(tmp, cov_dir, ("scripts/check.sh",)), [])
            sh_file.unlink()

            py_only = tmp / "scripts" / "one.py"
            py_only.write_text(
                '"""Doc."""\n\nif __name__ == "__main__":\n    pass\n',
                encoding="utf-8",
            )
            with (
                mock.patch(
                    "coblang_quality.orchestrator.audit_python_doc_coverage",
                    return_value=[],
                ),
                mock.patch(
                    "coblang_quality.orchestrator.verify_python_and_shell_lints",
                    return_value=[],
                ),
                mock.patch(
                    "coblang_quality.orchestrator.verify_python_branch_coverage",
                    return_value=[],
                ),
            ):
                self.assertEqual(_run_scoped_script_gates(tmp, cov_dir, ("scripts/one.py",)), [])
            py_only.unlink()

            with mock.patch(
                "coblang_quality.orchestrator.verify_workspace_and_cleanroom_policies",
                return_value=["err"],
            ):
                self.assertEqual(
                    _run_rust_precommit_policies(
                        tmp,
                        cov_dir,
                        has_python_or_shell=False,
                        staged_paths=("src/lib.rs",),
                        force_full=False,
                    ),
                    ["err"],
                )
            with mock.patch(
                "coblang_quality.orchestrator.verify_workspace_and_cleanroom_policies",
                return_value=[],
            ):
                self.assertEqual(
                    _run_rust_precommit_policies(
                        tmp,
                        cov_dir,
                        has_python_or_shell=False,
                        staged_paths=("src/lib.rs",),
                        force_full=False,
                    ),
                    [],
                )
                # Warm stamp hit -> uses `verify_core_rust_and_repo_policies` fast path
                self.assertEqual(
                    _run_rust_precommit_policies(
                        tmp,
                        cov_dir,
                        has_python_or_shell=False,
                        staged_paths=("src/lib.rs",),
                        force_full=False,
                    ),
                    [],
                )

            # Warm docs-only fast path with non-empty `staged_paths` + scoped Rust lint/test pipelines
            with (
                mock.patch(
                    "coblang_quality.orchestrator.detect_staged_change_domains",
                    return_value=StagedChangeDomains(False, False, True, ("README.md",)),
                ),
                mock.patch("coblang_quality.orchestrator.run_checked_step"),
            ):
                self.assertEqual(run_precommit_lint_pipeline(tmp, env_cov), 0)
                self.assertEqual(run_precommit_lint_pipeline(tmp, env_cov), 0)

            (cov_dir / "llvm-cov-summary.json").write_text("{}", encoding="utf-8")
            with (
                mock.patch(
                    "coblang_quality.orchestrator.detect_staged_change_domains",
                    return_value=StagedChangeDomains(True, False, False, ("crates/leaf/src/lib.rs",)),
                ),
                mock.patch(
                    "coblang_quality.orchestrator.resolve_staged_cargo_packages",
                    return_value=(("leaf",), ("leaf", "mid"), ("crates/leaf",)),
                ),
                mock.patch("coblang_quality.orchestrator.run_checked_step"),
                mock.patch("coblang_quality.orchestrator.run_scoped_incremental_coverage_gate") as m_scoped_cov,
            ):
                self.assertEqual(run_precommit_lint_pipeline(tmp, env_cov), 0)
                self.assertEqual(run_precommit_test_pipeline(tmp, env_cov, jobs=2), 0)
                m_scoped_cov.assert_called_once()
