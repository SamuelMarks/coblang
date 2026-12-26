# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Python 5-way AST doc audit, Python/Shell linters, single-pass `coverage.py`, and TS/ESM glue gates."""

from __future__ import annotations

import ast
import importlib.util
import json
import os
import pathlib
import re
import runpy
import shutil
import subprocess
import sys
import tempfile
from collections.abc import Mapping, Sequence

from coblang_doc_audit.rust_lexer import EXCLUDED_REPO_DIRS
from coblang_doc_audit.shell_auditor import discover_shell_files

from coblang_quality.toolchain_env import resolve_libscript_js_tool


def discover_repository_python_files(repo_root: pathlib.Path) -> list[pathlib.Path]:
    """Discovers all repository `*.py` files recursively, excluding cache and build trees.

    Args:
        repo_root: Repository root directory.

    Returns:
        Sorted list of repository `.py` file paths.
    """
    found: list[pathlib.Path] = []
    for py_path in sorted(repo_root.rglob("*.py")):
        rel_parts = py_path.relative_to(repo_root).parts
        if any(part in EXCLUDED_REPO_DIRS for part in rel_parts):
            continue
        if py_path.is_file():
            found.append(py_path)
    return found


def _collect_direct_raised_exceptions(
    fn_node: ast.FunctionDef | ast.AsyncFunctionDef,
) -> set[str]:
    """Collects exception names directly raised inside `fn_node` (excluding nested defs/classes).

    Args:
        fn_node: AST function or method definition node.

    Returns:
        Set of raised exception or variable identifiers.
    """
    raised: set[str] = set()
    stack: list[ast.AST] = list(fn_node.body)
    while stack:
        cur = stack.pop()
        if isinstance(cur, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            continue
        if isinstance(cur, ast.Raise) and cur.exc is not None:
            exc = cur.exc.func if isinstance(cur.exc, ast.Call) else cur.exc
            if isinstance(exc, ast.Name):
                raised.add(exc.id)
            elif isinstance(exc, ast.Attribute):
                raised.add(exc.attr)
        stack.extend(ast.iter_child_nodes(cur))
    return raised


def _check_function_docstring_args(fn_node: ast.FunctionDef | ast.AsyncFunctionDef, rel_label: str) -> list[str]:
    """Verifies that `fn_node` has a docstring documenting parameters, `Returns:`/`Yields:`, and `Raises:`.

    Args:
        fn_node: AST function or method definition node.
        rel_label: Repository-relative path label for violation messages.

    Returns:
        List of docstring/argument/return/raises coverage violations for `fn_node`.
    """
    errs: list[str] = []
    doc = ast.get_docstring(fn_node)
    if not doc or not doc.strip():
        return [f"Python doc violation in {rel_label}:{fn_node.lineno}: `{fn_node.name}` lacks docstring"]

    params: list[str] = []
    for arg in [
        *fn_node.args.posonlyargs,
        *fn_node.args.args,
        *fn_node.args.kwonlyargs,
    ]:
        if arg.arg not in ("self", "cls"):
            params.append(arg.arg)
    if fn_node.args.vararg is not None:
        params.append(fn_node.args.vararg.arg)
    if fn_node.args.kwarg is not None:
        params.append(fn_node.args.kwarg.arg)

    for pname in params:
        if not re.search(rf"(?m)^\s*\**{re.escape(pname)}\s*:", doc):
            errs.append(
                f"Python doc violation in {rel_label}:{fn_node.lineno}: "
                f"`{fn_node.name}` does not document parameter `{pname}`"
            )

    ret = fn_node.returns
    is_non_none_ret = ret is not None and not (isinstance(ret, ast.Constant) and ret.value is None)
    if is_non_none_ret and "Returns:" not in doc and "Yields:" not in doc:
        errs.append(
            f"Python doc violation in {rel_label}:{fn_node.lineno}: "
            f"`{fn_node.name}` lacks `Returns:` / `Yields:` section"
        )

    raised = _collect_direct_raised_exceptions(fn_node)
    if raised and "Raises:" not in doc:
        errs.append(
            f"Python doc violation in {rel_label}:{fn_node.lineno}: "
            f"`{fn_node.name}` raises {sorted(raised)} without `Raises:` section"
        )
    return errs


def audit_python_doc_coverage(repo_root: pathlib.Path) -> list[str]:
    """Recursively AST-audits all repository Python files for 100% module, class, fn, and `Args:` docs.

    Args:
        repo_root: Repository root directory.

    Returns:
        List of docstring coverage violations (`[]` when 100% covered).
    """
    violations: list[str] = []
    for py_path in discover_repository_python_files(repo_root):
        rel = str(py_path.relative_to(repo_root))
        tree = ast.parse(py_path.read_text(encoding="utf-8"), filename=rel)
        mod_doc = ast.get_docstring(tree)
        if not mod_doc or not mod_doc.strip():
            violations.append(f"Python doc violation in {rel}:1: missing module docstring")
        for node in ast.walk(tree):
            if isinstance(node, ast.ClassDef):
                cls_doc = ast.get_docstring(node)
                if not cls_doc or not cls_doc.strip():
                    violations.append(
                        f"Python doc violation in {rel}:{node.lineno}: class `{node.name}` lacks docstring"
                    )
                else:
                    for stmt in node.body:
                        if (
                            isinstance(stmt, ast.AnnAssign)
                            and isinstance(stmt.target, ast.Name)
                            and not stmt.target.id.startswith("_")
                            and not re.search(rf"(?m)^\s*{re.escape(stmt.target.id)}\s*:", cls_doc)
                        ):
                            violations.append(
                                f"Python doc violation in {rel}:{stmt.lineno}: "
                                f"class `{node.name}` does not document field `{stmt.target.id}` in `Attributes:`"
                            )
            elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                violations.extend(_check_function_docstring_args(node, rel))
    return violations


def verify_python_and_shell_lints(
    repo_root: pathlib.Path,
    *,
    py_targets: Sequence[str] | None = None,
    include_python: bool = True,
    include_shell: bool = True,
    mypy_cache_dir: pathlib.Path | None = None,
) -> list[str]:
    """Runs `mypy --strict --disallow-any-explicit`, `ruff check`, and `shellcheck` across scripts.

    Args:
        repo_root: Repository root directory.
        py_targets: Optional subset of repo-relative `.py` paths (defaults to all repository `.py` files).
        include_python: Whether to run `mypy` and `ruff` checks.
        include_shell: Whether to run `shellcheck` checks.
        mypy_cache_dir: Optional `.mypy_cache` directory path for incremental `mypy` reuse.

    Returns:
        List of linter violations (`[]` when all installed linters pass).
    """
    violations: list[str] = []
    eff_py_targets = (
        list(py_targets)
        if py_targets is not None
        else [str(p.relative_to(repo_root)) for p in discover_repository_python_files(repo_root)]
    )
    if include_python and eff_py_targets:
        probe_mypy = subprocess.run(
            [sys.executable, "-m", "mypy", "--version"],
            cwd=repo_root,
            capture_output=True,
            text=True,
            check=False,
        )
        if probe_mypy.returncode == 0:
            mypy_env = dict(os.environ)
            mypy_env["MYPYPATH"] = os.pathsep.join([str(repo_root / "scripts"), str(repo_root / "scripts" / "ci")])
            cache_args = ["--cache-dir", str(mypy_cache_dir)] if mypy_cache_dir is not None else []
            res_mypy = subprocess.run(
                [
                    sys.executable,
                    "-m",
                    "mypy",
                    "--strict",
                    "--disallow-any-explicit",
                    "--disallow-any-generics",
                    "--warn-unreachable",
                    *cache_args,
                    *eff_py_targets,
                ],
                cwd=repo_root,
                env=mypy_env,
                capture_output=True,
                text=True,
                check=False,
            )
            if res_mypy.returncode != 0:
                violations.append(f"mypy --strict failed:\n{(res_mypy.stdout + res_mypy.stderr).strip()}")
        probe_ruff = subprocess.run(
            [sys.executable, "-m", "ruff", "--version"],
            cwd=repo_root,
            capture_output=True,
            text=True,
            check=False,
        )
        if probe_ruff.returncode == 0:
            res_ruff = subprocess.run(
                [sys.executable, "-m", "ruff", "check", *eff_py_targets],
                cwd=repo_root,
                capture_output=True,
                text=True,
                check=False,
            )
            if res_ruff.returncode != 0:
                violations.append(f"ruff check failed:\n{(res_ruff.stdout + res_ruff.stderr).strip()}")
    shellcheck_bin = shutil.which("shellcheck") if include_shell else None
    sh_targets = [str(p.relative_to(repo_root)) for p in discover_shell_files(repo_root)] if include_shell else []
    if shellcheck_bin and sh_targets:
        res_sh = subprocess.run(
            [
                shellcheck_bin,
                "--enable=all",
                "--severity=style",
                "-x",
                *sh_targets,
            ],
            cwd=repo_root,
            capture_output=True,
            text=True,
            check=False,
        )
        if res_sh.returncode != 0:
            violations.append(f"shellcheck failed:\n{(res_sh.stdout + res_sh.stderr).strip()}")
    return violations


def _extract_dts_template_parts(bindgen_text: str) -> tuple[str, str, str] | None:
    """Extracts the 3 `.d.ts` template blocks from `crates/coblang-wasm/src/ts_bindgen.rs`.

    Args:
        bindgen_text: Raw Rust source of `ts_bindgen.rs`.

    Returns:
        Tuple `(dts_header, instance_body, footer_decl)`, or `None` if markers are missing.
    """
    hdr_match = re.search(r'const DTS_HEADER_TYPES: &str = r#"(.*?)"#;', bindgen_text, re.DOTALL)
    raw_blocks = re.findall(r'out\.push_str\(\s*r"(.*?)"\s*,?\s*\);', bindgen_text, re.DOTALL)
    if hdr_match is None or len(raw_blocks) < 2:
        return None
    return hdr_match.group(1), raw_blocks[0], raw_blocks[1]


def verify_ts_esm_glue_quality(
    repo_root: pathlib.Path,
    env: Mapping[str, str] | None = None,
) -> list[str]:
    """Verifies 100.00% `node --test --experimental-test-coverage` and strict `tsc` on generated ESM/TS glue.

    Args:
        repo_root: Repository root directory.
        env: Optional environment dictionary used for `libscript` tool discovery.

    Returns:
        List of TypeScript/ESM coverage or strict type-checking violations (`[]` when compliant).
    """
    wasm_src = repo_root / "crates" / "coblang-wasm" / "src"
    preamble_p = wasm_src / "js_runtime_preamble.mjs.txt"
    body_p = wasm_src / "js_instantiate_body.mjs.txt"
    bindgen_p = wasm_src / "ts_bindgen.rs"
    harness_p = repo_root / "scripts" / "test_wasm_js_glue.mjs"
    if not (preamble_p.is_file() and body_p.is_file() and bindgen_p.is_file() and harness_p.is_file()):
        return []

    parts = _extract_dts_template_parts(bindgen_p.read_text(encoding="utf-8"))
    if parts is None:
        return ["Malformed TypeScript bindgen template in crates/coblang-wasm/src/ts_bindgen.rs"]
    dts_hdr, dts_mid, dts_tail = parts

    mjs_source = (
        "/**\n * @fileoverview Zero-dependency ESM WebAssembly host glue for `cov_sample.wasm`.\n */\n"
        + preamble_p.read_text(encoding="utf-8")
        + "\n"
        + body_p.read_text(encoding="utf-8")
        + "    /**\n     * Invokes the `wizer.initialize` build-time pre-initialization export if present.\n"
        + "     * @returns {void}\n     */\n"
        + '    wizerInitialize() {\n      const wiz = exports["wizer.initialize"];\n'
        + '      if (typeof wiz === "function") wiz();\n    },\n'
        + "    /**\n     * Invokes exported COBOL entrypoint `CALC_TAX`.\n"
        + "     * @param {number} arg0 - Guest pointer or scalar `BY VALUE` argument.\n"
        + "     * @returns {number} Signed 32-bit `RETURN-CODE`.\n     */\n"
        + "    calcTax(arg0) {\n"
        + '      if (typeof exports._initialize === "function" && !state.reactorInit) {\n'
        + "        state.reactorInit = true;\n        exports._initialize();\n      }\n"
        + '      const fn = exports["CALC_TAX"];\n'
        + '      if (typeof fn !== "function") throw new Error("Missing COBOL WASM export `CALC_TAX`");\n'
        + "      return Number(fn(arg0)) | 0;\n    },\n"
        + "  };\n  for (const [p, b] of vfs.entries()) api.mountFile(p, b);\n  return api;\n}\n"
    )
    dts_source = (
        "/**\n * @fileoverview Strict TypeScript host declarations for `cov_sample.wasm`.\n */\n"
        + dts_hdr
        + '  /** Build-time Wizer pre-initialization export. */\n  readonly "wizer.initialize"?: (() => void) | undefined;\n'
        + '  /** Raw WebAssembly export `CALC_TAX`. */\n  readonly "CALC_TAX"?: ((arg0: CoblangGuestPtr | number) => number) | undefined;\n'
        + dts_mid
        + "  /**\n   * Invokes the `wizer.initialize` pre-initialization export if present.\n"
        + "   * @returns Nothing.\n   */\n  wizerInitialize(): void;\n"
        + "  /**\n   * Invokes exported COBOL entrypoint `CALC_TAX`.\n"
        + "   * @param arg0 - Guest pointer or scalar `BY VALUE` argument.\n"
        + "   * @returns Signed 32-bit `RETURN-CODE`.\n   */\n"
        + "  calcTax(arg0: CoblangGuestPtr | number): number;\n"
        + dts_tail
    )
    consumer_source = (
        'import { MemoryVfs, instantiateCoblangModule, type CoblangInstantiateOptions, type CoblangGuestPtr } from "./cov_sample.js";\n'
        "export async function useGlue(src: Uint8Array): Promise<number> {\n"
        '  const opts: CoblangInstantiateOptions = { vfs: new MemoryVfs(), args: undefined, env: { K: "1", U: undefined } };\n'
        "  const inst = await instantiateCoblangModule(src, opts);\n"
        "  const p: CoblangGuestPtr = inst.alloc(8);\n"
        "  const rc = inst.calcTax(p);\n"
        "  inst.dealloc(p, 8);\n"
        "  return rc;\n"
        "}\n"
    )

    violations: list[str] = []
    with tempfile.TemporaryDirectory(prefix="coblang_ts_cov_") as tmp_str:
        tmp_dir = pathlib.Path(tmp_str)
        (tmp_dir / "cov_sample.mjs").write_text(mjs_source, encoding="utf-8")
        (tmp_dir / "cov_sample.d.ts").write_text(dts_source, encoding="utf-8")
        standalone_mjs = tmp_dir / "cov_sample_standalone.mjs"
        standalone_mjs.write_text(mjs_source, encoding="utf-8")
        consumer_ts = tmp_dir / "consumer.ts"
        consumer_ts.write_text(consumer_source, encoding="utf-8")

        node_bin = resolve_libscript_js_tool("node", env)
        if node_bin is not None:
            node_env = dict(os.environ if env is None else env)
            node_env["COBLANG_TEST_GLUE_MJS"] = str(standalone_mjs)
            node_proc = subprocess.run(
                [
                    node_bin,
                    "--test",
                    "--experimental-test-coverage",
                    "--test-coverage-lines=100",
                    "--test-coverage-branches=100",
                    "--test-coverage-functions=100",
                    "--test-coverage-exclude=**/test_wasm_js_glue.mjs",
                    str(harness_p),
                ],
                cwd=repo_root,
                env=node_env,
                capture_output=True,
                text=True,
                check=False,
            )
            if node_proc.returncode != 0:
                violations.append(f"ESM glue 100% coverage failed:\n{(node_proc.stdout + node_proc.stderr).strip()}")

        tsc_bin = resolve_libscript_js_tool("tsc", env)
        if tsc_bin is not None:
            tsc_proc = subprocess.run(
                [
                    tsc_bin,
                    "--noEmit",
                    "--strict",
                    "--exactOptionalPropertyTypes",
                    "--noUncheckedIndexedAccess",
                    "--allowJs",
                    "--checkJs",
                    "--target",
                    "es2022",
                    "--module",
                    "node16",
                    "--moduleResolution",
                    "node16",
                    str(standalone_mjs),
                    str(consumer_ts),
                ],
                cwd=repo_root,
                capture_output=True,
                text=True,
                check=False,
            )
            if tsc_proc.returncode != 0:
                violations.append(f"tsc --strict check failed:\n{(tsc_proc.stdout + tsc_proc.stderr).strip()}")
    return violations


def execute_python_self_test_harness(py_files: Sequence[pathlib.Path]) -> None:
    """Imports every module in `py_files` and executes `--self-test` on scripts defining `__main__`.

    Executes all Python self-tests in a single in-process pass under `coverage.py --branch`,
    avoiding spawning 18+ redundant standalone Python subprocesses while skipping duplicate
    `runpy` execution on pure package library modules without `__main__` guards.

    Args:
        py_files: Ordered sequence of `.py` file paths to import and test.

    Raises:
        RuntimeError: If module specification loading fails or `--self-test` exits non-zero.
    """
    for idx, raw_path in enumerate(py_files):
        target = raw_path.resolve()
        src_text = target.read_text(encoding="utf-8")
        has_main_guard = "__main__" in src_text
        if has_main_guard:
            mod_name = f"_cov_{idx}_{target.stem.replace('.', '_').replace('-', '_')}"
            spec = importlib.util.spec_from_file_location(mod_name, target)
            if spec is None or spec.loader is None:
                raise RuntimeError(f"failed to load Python module spec for {target}")
            mod = importlib.util.module_from_spec(spec)
            sys.modules[mod_name] = mod
            spec.loader.exec_module(mod)

            saved_argv = sys.argv[:]
            sys.argv = [str(target), "--self-test"]
            try:
                runpy.run_path(str(target), run_name="__main__")
            except SystemExit as exc:
                if exc.code not in (0, None):
                    raise RuntimeError(f"Python self-test `{target}` exited with status {exc.code}") from exc
            finally:
                sys.argv = saved_argv


def _find_uncovered_functions(py_path: pathlib.Path, missing_lines: set[int]) -> list[str]:
    """Identifies functions/methods in `py_path` whose first executable body line was not executed.

    Args:
        py_path: Python source file path.
        missing_lines: Set of 1-based uncovered statement line numbers from `coverage.py`.

    Returns:
        Sorted list of uncovered function names (`[]` when 100% of functions executed).
    """
    if not missing_lines:
        return []
    tree = ast.parse(py_path.read_text(encoding="utf-8"), filename=str(py_path))
    uncovered: list[str] = []
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            body_stmts = list(node.body)
            if (
                body_stmts
                and isinstance(body_stmts[0], ast.Expr)
                and isinstance(body_stmts[0].value, ast.Constant)
                and isinstance(body_stmts[0].value.value, str)
            ):
                body_stmts = body_stmts[1:]
            if body_stmts and body_stmts[0].lineno in missing_lines:
                uncovered.append(f"{node.name}@L{node.lineno}")
    return sorted(uncovered)


def verify_python_branch_coverage(
    repo_root: pathlib.Path,
    driver_script: pathlib.Path,
    *,
    target_files: Sequence[pathlib.Path] | None = None,
) -> list[str]:
    """Enforces 100.00% function, line, and branch coverage across repository `.py` files in one pass.

    Args:
        repo_root: Repository root directory.
        driver_script: Path to `scripts/check_quality.py` accepting `--pycov-driver`.
        target_files: Optional subset of `.py` file paths to execute and audit (`None` audits all `.py` files).

    Returns:
        List of Python coverage violations (`[]` when every audited `.py` file is at 100.00%).
    """
    py_files = list(target_files) if target_files is not None else discover_repository_python_files(repo_root)
    if not py_files:
        return []
    probe_cov = subprocess.run(
        [sys.executable, "-m", "coverage", "--version"],
        cwd=repo_root,
        capture_output=True,
        text=True,
        check=False,
    )
    if probe_cov.returncode != 0:
        return ["python3 -m coverage is not installed (required for 100% Python branch coverage gate)"]

    with tempfile.TemporaryDirectory(prefix="coblang_pycov_") as tmp_str:
        tmp_dir = pathlib.Path(tmp_str)
        data_file = tmp_dir / ".coverage"
        json_file = tmp_dir / "pycov.json"
        file_args = [str(p.resolve()) for p in py_files]
        include_spec = ",".join(file_args)
        pycov_env = dict(os.environ)
        pycov_env.pop("COBLANG_NO_QUALITY_CACHE", None)
        run_proc = subprocess.run(
            [
                sys.executable,
                "-m",
                "coverage",
                "run",
                f"--data-file={data_file}",
                "--branch",
                f"--include={include_spec}",
                str(driver_script.resolve()),
                "--pycov-driver",
                *file_args,
            ],
            cwd=repo_root,
            env=pycov_env,
            capture_output=True,
            text=True,
            check=False,
        )
        if run_proc.returncode != 0:
            return [f"Python coverage run failed:\n{(run_proc.stdout + run_proc.stderr).strip()}"]
        json_proc = subprocess.run(
            [
                sys.executable,
                "-m",
                "coverage",
                "json",
                f"--data-file={data_file}",
                "-o",
                str(json_file),
                *file_args,
            ],
            cwd=repo_root,
            capture_output=True,
            text=True,
            check=False,
        )
        if json_proc.returncode != 0 or not json_file.is_file():
            return [f"Python coverage json export failed:\n{(json_proc.stdout + json_proc.stderr).strip()}"]
        payload = json.loads(json_file.read_text(encoding="utf-8"))

    raw_files = payload.get("files", {})
    by_resolved = {str(pathlib.Path(k).resolve()): v for k, v in raw_files.items()}
    violations: list[str] = []
    for py_path in py_files:
        rel = py_path.relative_to(repo_root).as_posix()
        entry = by_resolved.get(str(py_path.resolve()))
        if entry is None:
            violations.append(f"Python coverage missing report entry for {rel}")
            continue
        summary = entry.get("summary", {})
        stmts = int(summary.get("num_statements", 0))
        cov_stmts = int(summary.get("covered_lines", 0))
        branches = int(summary.get("num_branches", 0))
        cov_branches = int(summary.get("covered_branches", 0))
        miss_l = [int(x) for x in entry.get("missing_lines", [])]
        miss_fns = _find_uncovered_functions(py_path, set(miss_l))
        if cov_stmts != stmts or cov_branches != branches or miss_fns:
            miss_b = entry.get("missing_branches", [])
            violations.append(
                f"Python coverage below 100% in {rel}: "
                f"uncovered_functions={miss_fns}, "
                f"lines {cov_stmts}/{stmts} (missing {miss_l}), "
                f"branches {cov_branches}/{branches} (missing {miss_b})"
            )
    return violations
