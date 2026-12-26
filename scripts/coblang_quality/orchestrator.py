# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Parallel pre-commit and 7-gate workspace quality orchestrator."""

from __future__ import annotations

import concurrent.futures
import os
import pathlib
import sys
from collections.abc import Sequence

import doc_coverage_audit

from coblang_quality.llvm_cov_gate import (
    resolve_llvm_cov_dir,
    run_coverage_gate,
    run_scoped_incremental_coverage_gate,
)
from coblang_quality.py_sh_ts_gates import (
    audit_python_doc_coverage,
    verify_python_and_shell_lints,
    verify_python_branch_coverage,
    verify_ts_esm_glue_quality,
)
from coblang_quality.rust_policy import (
    verify_core_rust_and_repo_policies,
    verify_file_size_and_suppression_ratchets,
)
from coblang_quality.shell_coverage import verify_shell_branch_coverage
from coblang_quality.toolchain_env import (
    compute_tree_fingerprint,
    detect_staged_change_domains,
    resolve_staged_cargo_packages,
    run_checked_step,
)


def verify_workspace_and_cleanroom_policies(
    repo_root: pathlib.Path,
    *,
    driver_script: pathlib.Path | None = None,
) -> list[str]:
    """Validates Gate 5: workspace parity, `CoblangError`, 5-way docs, linters, and Py/Sh/TS 100% coverage.

    Executes Python `--self-test` suites in a **single** `coverage.py --branch` pass rather than
    spawning 18 redundant sequential subprocesses ahead of `coverage.py`.

    Args:
        repo_root: Repository root directory.
        driver_script: Optional override path to `scripts/check_quality.py`.

    Returns:
        List of human-readable policy or coverage violations (`[]` when 100% compliant).
    """
    eff_driver = driver_script if driver_script is not None else repo_root / "scripts" / "check_quality.py"
    violations: list[str] = []
    violations.extend(verify_core_rust_and_repo_policies(repo_root))
    violations.extend(audit_python_doc_coverage(repo_root))
    _, _, c_cpp_doc_violations = doc_coverage_audit.audit_c_cpp_doc_coverage(repo_root)
    violations.extend(c_cpp_doc_violations)
    _, _, shell_doc_violations = doc_coverage_audit.audit_shell_doc_coverage(repo_root)
    violations.extend(shell_doc_violations)
    violations.extend(verify_python_and_shell_lints(repo_root))
    violations.extend(verify_ts_esm_glue_quality(repo_root))
    violations.extend(verify_python_branch_coverage(repo_root, eff_driver))
    violations.extend(verify_shell_branch_coverage(repo_root))
    return violations


def _build_rustdoc_env(env: dict[str, str]) -> dict[str, str]:
    """Returns a copy of `env` with strict private-item `RUSTDOCFLAGS` enabled.

    Args:
        env: Base subprocess environment dictionary.

    Returns:
        Environment dictionary configured for strict `cargo doc`.
    """
    doc_env = dict(env)
    doc_env["RUSTDOCFLAGS"] = (
        "-D warnings -D missing_docs -D rustdoc::broken_intra_doc_links -D rustdoc::private_intra_doc_links"
    )
    return doc_env


def _run_conformance_ratchet(
    repo_root: pathlib.Path,
    env: dict[str, str],
    jobs: int,
    *,
    cache_dir: pathlib.Path | None = None,
) -> None:
    """Builds `coblang-rt-abi` + CLI shims and runs the 2,586-test zero-XFAIL/zero-SKIP ratchet.

    Args:
        repo_root: Repository root directory.
        env: Subprocess environment dictionary.
        jobs: Worker concurrency passed to `coblang-test run -j`.
        cache_dir: Optional content-addressed result cache directory (`None` passes `--no-cache`).
    """
    run_checked_step(
        ["cargo", "build", "--quiet", "--locked", "-p", "coblang-rt-abi", "--lib"],
        repo_root,
        env,
    )
    run_checked_step(
        [
            "cargo",
            "build",
            "--quiet",
            "--locked",
            "-p",
            "coblang-scaffold-driver",
            "--bin",
            "coblang",
            "--bin",
            "cobc-shim",
            "--bin",
            "cobcrun-shim",
        ],
        repo_root,
        env,
    )
    cache_flags = ["--cache-dir", str(cache_dir)] if cache_dir is not None else ["--no-cache"]
    run_checked_step(
        [
            "cargo",
            "run",
            "--quiet",
            "--locked",
            "-p",
            "coblang-test-runner",
            "--bin",
            "coblang-test",
            "--",
            "run",
            *cache_flags,
            "--bundle-dir",
            "tests",
            "--baseline",
            "tests/expectations/baseline.toml",
            "--ratchet",
            "--require-all-pass",
            "-j",
            str(jobs),
        ],
        repo_root,
        env,
    )


def _verify_staged_no_git_push(
    repo_root: pathlib.Path,
    staged_paths: Sequence[str],
) -> list[str]:
    """Checks staged text files for forbidden remote upload commands.

    Args:
        repo_root: Repository root directory.
        staged_paths: Repository-relative staged file paths.

    Returns:
        List of forbidden remote upload command violations (`[]` when clean).
    """
    needle = "git " + "push"
    errs: list[str] = []
    for rel in staged_paths:
        fpath = repo_root / rel
        if fpath.is_file() and needle in fpath.read_text(encoding="utf-8", errors="ignore"):
            errs.append(f"Forbidden `{needle}` command detected in {rel}")
    return errs


def _ensure_cached_doc_summary(
    repo_root: pathlib.Path,
    env: dict[str, str],
    cache_dir: pathlib.Path,
    doc_summary_out: pathlib.Path,
    *,
    force_refresh: bool,
) -> None:
    """Refreshes `doc-coverage-summary.json` whenever Rust/C/manifest files changed or cache is cold.

    Args:
        repo_root: Repository root directory.
        env: Subprocess environment dictionary.
        cache_dir: Pre-commit cache directory.
        doc_summary_out: Output path for `doc-coverage-summary.json`.
        force_refresh: Always re-run `update-readme-shields.py --metric doc` when `True`.
    """
    cache_dir.mkdir(parents=True, exist_ok=True)
    stamp_file = cache_dir / "doc-summary-rust-c.stamp"
    rust_c_stamp = compute_tree_fingerprint(repo_root, (".rs", ".c", ".cpp", ".h", ".hpp", ".toml", ".lock"))
    if (
        not force_refresh
        and doc_summary_out.is_file()
        and stamp_file.is_file()
        and stamp_file.read_text(encoding="utf-8").strip() == rust_c_stamp
    ):
        return
    run_checked_step(
        [
            sys.executable,
            str(repo_root / "scripts" / "update-readme-shields.py"),
            "--metric",
            "doc",
            "--verify-strict-100",
            "--trust-prior-clippy",
            "--write-doc-summary-json",
            str(doc_summary_out),
        ],
        repo_root,
        env,
    )
    stamp_file.write_text(f"{rust_c_stamp}\n", encoding="utf-8")


def _resolve_scoped_pycov_files(
    repo_root: pathlib.Path,
    staged_py: Sequence[str],
) -> list[pathlib.Path] | None:
    """Returns standalone `.py` paths for fast per-script coverage, or `None` when shared packages changed.

    Args:
        repo_root: Repository root directory.
        staged_py: Staged repository-relative `.py` paths.

    Returns:
        List of standalone `.py` `Path` objects, or `None` to run full-repository Python coverage.
    """
    resolved: list[pathlib.Path] = []
    for rel in staged_py:
        parent_parts = pathlib.Path(rel).parts[:-1]
        if any(p.startswith("coblang_") or p == "sdk_packager" for p in parent_parts):
            return None
        candidate = repo_root / rel
        if "__main__" not in candidate.read_text(encoding="utf-8"):
            return None
        resolved.append(candidate)
    return resolved


def _run_scoped_script_gates(
    repo_root: pathlib.Path,
    cache_dir: pathlib.Path,
    staged_paths: Sequence[str],
) -> list[str]:
    """Runs parallel 100% doc, lint, policy, and branch-coverage gates for staged Python or Shell edits.

    Args:
        repo_root: Repository root directory.
        cache_dir: Pre-commit cache directory storing incremental `.mypy_cache`.
        staged_paths: Normalized repository-relative staged paths.

    Returns:
        List of human-readable violations (`[]` when 100% compliant).
    """
    staged_py = [p for p in staged_paths if p.endswith(".py") and (repo_root / p).is_file()]
    staged_sh = [p for p in staged_paths if p.endswith(".sh") and (repo_root / p).is_file()]
    staged_other = [p for p in staged_paths if not p.endswith((".py", ".sh", ".md"))]

    if staged_sh and not staged_py and not staged_other:
        with concurrent.futures.ThreadPoolExecutor(max_workers=4) as sh_pool:
            f_sh_doc = sh_pool.submit(doc_coverage_audit.audit_shell_doc_coverage, repo_root)
            f_sh_ratchet = sh_pool.submit(verify_file_size_and_suppression_ratchets, repo_root)
            f_sh_lint = sh_pool.submit(
                verify_python_and_shell_lints,
                repo_root,
                include_python=False,
                include_shell=True,
            )
            f_sh_cov = sh_pool.submit(verify_shell_branch_coverage, repo_root)
            _, _, sh_doc_v = f_sh_doc.result()
            return [
                *sh_doc_v,
                *f_sh_ratchet.result(),
                *_verify_staged_no_git_push(repo_root, staged_paths),
                *f_sh_lint.result(),
                *f_sh_cov.result(),
            ]

    if staged_py and not staged_sh and not staged_other:
        driver_py = repo_root / "scripts" / "check_quality.py"
        scoped_targets = _resolve_scoped_pycov_files(repo_root, staged_py)
        with concurrent.futures.ThreadPoolExecutor(max_workers=4) as py_pool:
            f_py_doc = py_pool.submit(audit_python_doc_coverage, repo_root)
            f_py_ratchet = py_pool.submit(verify_file_size_and_suppression_ratchets, repo_root)
            f_py_lint = py_pool.submit(
                verify_python_and_shell_lints,
                repo_root,
                py_targets=staged_py,
                include_shell=False,
                mypy_cache_dir=cache_dir / ".mypy_cache",
            )
            f_py_cov = py_pool.submit(
                verify_python_branch_coverage,
                repo_root,
                driver_py,
                target_files=scoped_targets,
            )
            return [
                *f_py_doc.result(),
                *f_py_ratchet.result(),
                *_verify_staged_no_git_push(repo_root, staged_paths),
                *f_py_lint.result(),
                *f_py_cov.result(),
            ]

    return verify_workspace_and_cleanroom_policies(repo_root)


def _run_rust_precommit_policies(
    repo_root: pathlib.Path,
    cache_dir: pathlib.Path,
    *,
    has_python_or_shell: bool,
    staged_paths: Sequence[str],
    force_full: bool,
) -> list[str]:
    """Runs Gate 5 policy checks during Rust pre-commit, skipping unchanged Py/Sh/TS suites when stamped.

    Args:
        repo_root: Repository root directory.
        cache_dir: Pre-commit cache directory.
        has_python_or_shell: Whether staged changes touch `.py`, `.sh`, `.mjs`, or YAML files.
        staged_paths: Normalized repository-relative staged paths.
        force_full: Force full Python/Shell/TS suite execution when `True`.

    Returns:
        List of policy violations (`[]` when compliant).
    """
    py_sh_stamp_file = cache_dir / "py-sh-ts-suite.stamp"
    py_sh_stamp = compute_tree_fingerprint(repo_root, (".py", ".sh", ".mjs", ".txt", ".toml", ".yml", ".yaml"))
    touches_ts_bindgen = any(p.endswith("ts_bindgen.rs") for p in staged_paths)
    if (
        not force_full
        and bool(staged_paths)
        and not has_python_or_shell
        and not touches_ts_bindgen
        and py_sh_stamp_file.is_file()
        and py_sh_stamp_file.read_text(encoding="utf-8").strip() == py_sh_stamp
    ):
        _, _, c_doc_v = doc_coverage_audit.audit_c_cpp_doc_coverage(repo_root)
        return [*verify_core_rust_and_repo_policies(repo_root), *c_doc_v]

    violations = verify_workspace_and_cleanroom_policies(repo_root)
    if not violations:
        cache_dir.mkdir(parents=True, exist_ok=True)
        py_sh_stamp_file.write_text(f"{py_sh_stamp}\n", encoding="utf-8")
    return violations


def run_precommit_lint_pipeline(
    repo_root: pathlib.Path,
    env: dict[str, str],
    *,
    force_full: bool = False,
) -> int:
    """Executes the accelerated pre-commit static lint gate with staged-diff routing and parallel steps.

    Writes `doc-coverage-summary.json` into `COBLANG_PRECOMMIT_CACHE_DIR` so the subsequent
    `readme-doc-coverage-shield` hook updates `README.md` without re-scanning or re-running Clippy.

    Args:
        repo_root: Repository root directory.
        env: Configured toolchain environment dictionary.
        force_full: When `True`, disables staged-diff fast-path routing.

    Returns:
        Exit code (`0` on success, `1` on any lint, doc, or policy failure).
    """
    domains = detect_staged_change_domains(repo_root)
    cache_dir = pathlib.Path(env.get("COBLANG_PRECOMMIT_CACHE_DIR") or str(resolve_llvm_cov_dir(repo_root, env)))
    doc_summary_out = cache_dir / "doc-coverage-summary.json"

    if not force_full and domains.has_docs_only:
        print("==> [pre-commit fast-path] Docs-only diff detected; running cached doc & policy check...")
        _ensure_cached_doc_summary(repo_root, env, cache_dir, doc_summary_out, force_refresh=False)
        code_stamp_file = cache_dir / "core-policy-tree.stamp"
        code_stamp = compute_tree_fingerprint(
            repo_root,
            (".rs", ".c", ".cpp", ".h", ".hpp", ".py", ".sh", ".mjs", ".toml", ".lock", ".yml", ".yaml"),
        )
        if (
            domains.staged_paths
            and code_stamp_file.is_file()
            and code_stamp_file.read_text(encoding="utf-8").strip() == code_stamp
        ):
            core_v = _verify_staged_no_git_push(repo_root, domains.staged_paths)
        else:
            core_v = verify_core_rust_and_repo_policies(repo_root)
            if not core_v:
                code_stamp_file.write_text(f"{code_stamp}\n", encoding="utf-8")
        if core_v:
            for item in core_v:
                print(item, file=sys.stderr)
            return 1
        return 0

    if not force_full and not domains.has_rust_or_c:
        print("==> [pre-commit fast-path] Script/config diff detected; running Python/Shell/TS & cached doc gates...")
        _ensure_cached_doc_summary(repo_root, env, cache_dir, doc_summary_out, force_refresh=False)
        violations = _run_scoped_script_gates(repo_root, cache_dir, domains.staged_paths)
        if violations:
            for item in violations:
                print(item, file=sys.stderr)
            return 1
        return 0

    print("==> [1/2] Running parallel Clippy, Rustdoc, cached 5-way Doc Audit, & Gate 5 Policies...")
    doc_env = _build_rustdoc_env(env)
    scoped = None if force_full else resolve_staged_cargo_packages(repo_root, env, domains.staged_paths)
    clippy_scope = [tok for p in scoped[1] for tok in ("-p", p)] if scoped is not None else ["--workspace"]
    rustdoc_scope = [tok for p in scoped[0] for tok in ("-p", p)] if scoped is not None else ["--workspace"]
    with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
        fut_clippy = pool.submit(
            run_checked_step,
            ["cargo", "clippy", *clippy_scope, "--all-targets", "--locked", "--", "-D", "warnings"],
            repo_root,
            env,
        )
        fut_doc_audit = pool.submit(
            _ensure_cached_doc_summary,
            repo_root,
            env,
            cache_dir,
            doc_summary_out,
            force_refresh=force_full,
        )
        fut_policy = pool.submit(
            _run_rust_precommit_policies,
            repo_root,
            cache_dir,
            has_python_or_shell=domains.has_python_or_shell,
            staged_paths=domains.staged_paths,
            force_full=force_full,
        )
        fut_clippy.result()
        fut_doc_audit.result()
        policy_violations = fut_policy.result()

    print("==> [2/2] Checking strict Rustdoc (including private items)...")
    run_checked_step(
        ["cargo", "doc", *rustdoc_scope, "--no-deps", "--document-private-items", "--quiet"],
        repo_root,
        doc_env,
    )

    if policy_violations:
        for item in policy_violations:
            print(item, file=sys.stderr)
        return 1
    return 0


def run_precommit_test_pipeline(
    repo_root: pathlib.Path,
    env: dict[str, str],
    *,
    jobs: int,
    force_full: bool = False,
    clean_cov: bool = False,
    no_cache: bool = False,
) -> int:
    """Executes the single-pass incremental `llvm-cov --no-clean` + 2,586-test conformance gate.

    Skips redundant Rust recompilation and execution when staged changes affect only Markdown,
    Python, or Shell files and an existing `llvm-cov-summary.json` is already present.

    Args:
        repo_root: Repository root directory.
        env: Configured toolchain environment dictionary.
        jobs: Worker concurrency for `coblang-test run -j` (defaults to full hardware CPU count).
        force_full: When `True`, disables staged-diff skip and forces full Rust test execution.
        clean_cov: When `True`, forces a clean-slate `llvm-cov clean --workspace` build.
        no_cache: When `True`, disables the `coblang-test` content-addressed result cache.

    Returns:
        Exit code (`0` when 100% coverage and 2,586-test ratchet pass).
    """
    domains = detect_staged_change_domains(repo_root)
    cov_dir = resolve_llvm_cov_dir(repo_root, env)
    summary_json = cov_dir / "llvm-cov-summary.json"
    if not force_full and not clean_cov and not no_cache and not domains.has_rust_or_c and summary_json.is_file():
        print("==> [pre-commit fast-path] No Rust/C/bundle changes staged; reusing verified llvm-cov summary.")
        return 0

    scoped = (
        None
        if force_full or clean_cov or not summary_json.is_file()
        else resolve_staged_cargo_packages(repo_root, env, domains.staged_paths)
    )
    print("==> [1/2] Running single-pass incremental 100% fn/line/branch llvm-cov + doctests...")
    if scoped is not None:
        run_scoped_incremental_coverage_gate(repo_root, env, scoped[0], scoped[1], scoped[2], run_doctests=True)
    else:
        run_coverage_gate(repo_root, env, clean_workspace=clean_cov, run_doctests=True)

    print(f"==> [2/2] Running 2,586-test conformance ratchet (0 XFAIL / 0 SKIP, -j {jobs})...")
    ratchet_cache = None if (force_full or no_cache) else (cov_dir / ".coblang-test-cache")
    _run_conformance_ratchet(repo_root, env, jobs, cache_dir=ratchet_cache)
    return 0


def default_conformance_jobs() -> int:
    """Computes full hardware core concurrency for `coblang-test` (uncapped on >=8-core Unix hosts).

    Returns:
        Positive worker thread count.
    """
    env_override = os.environ.get("COBLANG_TEST_JOBS", "").strip()
    if env_override.isdigit() and int(env_override) > 0:
        return int(env_override)
    detected = os.cpu_count() or 4
    return max(1, min(8, detected) if os.name == "nt" else detected)


def run_full_7_gate_pipeline(
    repo_root: pathlib.Path,
    env: dict[str, str],
    *,
    jobs: int,
    clean_cov: bool = True,
    no_cache: bool = True,
) -> int:
    """Executes all 7 workspace quality gates end-to-end (`./scripts/check-quality.sh`).

    Args:
        repo_root: Repository root directory.
        env: Configured toolchain environment dictionary.
        jobs: Worker concurrency passed to `coblang-test run -j`.
        clean_cov: Whether Gate 6 performs a clean-slate `llvm-cov clean --workspace` build.
        no_cache: Whether Gate 7 disables the `coblang-test` result cache (`True` by default).

    Returns:
        Exit status (`0` when all 7 gates succeed, `1` on failure).
    """
    print("==> [1/7] Checking rustfmt...")
    run_checked_step(["cargo", "fmt", "--all", "--", "--check"], repo_root, env)

    print("==> [2/7] Checking strictest Clippy lints (workspace, all targets)...")
    run_checked_step(
        ["cargo", "clippy", "--workspace", "--all-targets", "--", "-D", "warnings"],
        repo_root,
        env,
    )

    print("==> [3/7] Checking Rustdoc (including private items)...")
    run_checked_step(
        [
            "cargo",
            "doc",
            "--workspace",
            "--no-deps",
            "--document-private-items",
            "--quiet",
        ],
        repo_root,
        _build_rustdoc_env(env),
    )

    print("==> [4/7] Checking 5-way doc coverage (file, module, struct/enum/trait, fn, & # Arguments)...")
    shields_py = str(repo_root / "scripts" / "update-readme-shields.py")
    run_checked_step(
        [
            sys.executable,
            shields_py,
            "--metric",
            "doc",
            "--verify-strict-100",
            "--trust-prior-clippy",
        ],
        repo_root,
        env,
    )

    print("==> [5/7] Checking workspace members, error policy, no-push policy, Py/Sh/TS 100% coverage & clean-room...")
    violations = verify_workspace_and_cleanroom_policies(repo_root)
    if violations:
        for violation in violations:
            print(violation, file=sys.stderr)
        return 1

    print("==> [6/7] Running 100% function, line & branch coverage gate...")
    run_coverage_gate(repo_root, env, clean_workspace=clean_cov)
    cov_summary_json = resolve_llvm_cov_dir(repo_root, env) / "llvm-cov-summary.json"
    run_checked_step(
        [
            sys.executable,
            shields_py,
            "--metric",
            "test",
            "--verify-strict-100",
            "--summary-json",
            str(cov_summary_json),
        ],
        repo_root,
        env,
    )

    print(
        "==> [7/7] Running full 2,586-test conformance suite (gcobol + gnucobol + nist85 + standards + canary) with ratchet..."
    )
    ratchet_cache = None if no_cache else (resolve_llvm_cov_dir(repo_root, env) / ".coblang-test-cache")
    _run_conformance_ratchet(repo_root, env, jobs, cache_dir=ratchet_cache)
    print(
        "All 7 quality gates passed "
        "(100% docs, strict lints, clean-room, 100% fn/line/branch coverage, full-suite ratchet)."
    )
    return 0
