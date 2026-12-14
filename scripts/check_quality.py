#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Cross-platform 7-gate workspace quality, policy, coverage, and conformance suite.

Executes identically across Windows PowerShell / MSVC (`x86_64-pc-windows-msvc` &
`aarch64-pc-windows-msvc`), Linux, and macOS without requiring POSIX `bash` or `fcntl`:
1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo doc --workspace --no-deps --document-private-items` with `-D warnings -D missing_docs`
4. `scripts/update-readme-shields.py --metric doc --verify-strict-100` (5-way 100% docs)
5. Workspace member parity, unified `CoblangError` (`derive_more`) policy, remote-upload ban,
   and GPLv3 clean-room boundary checks
6. `cargo +nightly llvm-cov --workspace --branch` enforcing `100.00%` functions, lines, & branches
7. Full 2,527-test conformance ratchet (`coblang-test run ... --ratchet`)
"""

from __future__ import annotations

import argparse
import ast
import contextlib
import glob
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
from collections.abc import Iterator, Sequence


def prioritize_windows_msvc_path(
    env: dict[str, str], sep: str = os.pathsep, is_windows: bool = os.name == "nt"
) -> None:
    """Places MSVC `VC\\Tools\\MSVC\\*\\bin\\Host*` ahead of Git/MSYS2 `/usr/bin` on Windows.

    Git for Windows (`C:\\Program Files\\Git\\bin\\bash.exe`) prepends `/usr/bin` (`C:\\Program Files\\Git\\usr\\bin`)
    to `PATH`, shadowing Microsoft's PE/COFF `link.exe` with GNU coreutils `/usr/bin/link.exe`.
    Reordering `PATH` ensures `rustc` and `cc` always invoke MSVC `link.exe`.

    Args:
        env: Mutable subprocess environment dictionary updated in place.
        sep: Path list separator (`';'` on Windows).
        is_windows: Whether Windows `PATH` sanitization is active.
    """
    if not is_windows:
        return
    parts = [p for p in env.get("PATH", "").split(sep) if p]
    vc_tools = env.get("VCToolsInstallDir", "").strip().rstrip("/\\")
    if vc_tools:
        host_arch = env.get("VSCMD_ARG_HOST_ARCH", "x64").strip() or "x64"
        tgt_arch = env.get("VSCMD_ARG_TGT_ARCH", host_arch).strip() or host_arch
        synthesized = f"{vc_tools}\\bin\\Host{host_arch}\\{tgt_arch}"
        norm_existing = {p.replace("/", "\\").rstrip("\\").lower() for p in parts}
        if synthesized.replace("/", "\\").lower() not in norm_existing and (
            pathlib.Path(synthesized).is_dir() or sep == ";"
        ):
            parts.insert(0, synthesized)

    msvc_bins: list[str] = []
    normal_bins: list[str] = []
    coreutils_bins: list[str] = []
    for entry in parts:
        norm = entry.replace("\\", "/").rstrip("/").lower()
        if "/vc/tools/msvc/" in norm and "/bin/host" in norm:
            msvc_bins.append(entry)
        elif norm == "/usr/bin" or norm.endswith(
            ("/git/usr/bin", "/msys64/usr/bin", "/msys32/usr/bin")
        ):
            coreutils_bins.append(entry)
        else:
            normal_bins.append(entry)
    env["PATH"] = sep.join([*msvc_bins, *normal_bins, *coreutils_bins])


def configure_quality_env(repo_root: pathlib.Path) -> dict[str, str]:
    """Builds a cross-platform Cargo/LLVM/MLIR subprocess environment.

    Args:
        repo_root: Repository root directory.

    Returns:
        Configured environment dictionary for all Cargo, Clippy, Rustdoc, and `llvm-cov` steps.
    """
    env = dict(os.environ)
    cargo_bin = str(pathlib.Path.home() / ".cargo" / "bin")
    path_parts = [p for p in env.get("PATH", "").split(os.pathsep) if p]
    if pathlib.Path(cargo_bin).is_dir() and cargo_bin not in path_parts:
        path_parts.insert(0, cargo_bin)
        env["PATH"] = os.pathsep.join(path_parts)
    prioritize_windows_msvc_path(env)

    rustup_dir = pathlib.Path.home() / ".rustup"
    if not env.get("RUSTUP_HOME") and rustup_dir.exists():
        env["RUSTUP_HOME"] = str(rustup_dir.resolve())

    want_ver = env.get("COBLANG_LLVM_VERSION", "").strip().lower()
    cand_23 = (
        "C:/llvm-mlir-23",
        "C:/llvm-mlir-23-x64",
        "C:/llvm-mlir-23-arm64",
        "C:/Program Files/LLVM",
        "/opt/homebrew/opt/llvm@23",
        "/opt/homebrew/opt/llvm",
        "/usr/local/opt/llvm@23",
        "/usr/local/opt/llvm",
        "/usr/lib/llvm-23",
    )
    cand_20 = (
        "C:/llvm-mlir-20",
        "C:/llvm-mlir-20-x64",
        "C:/llvm-mlir-20-arm64",
        "C:/Program Files/LLVM",
        "/opt/homebrew/opt/llvm@20",
        "/usr/local/opt/llvm@20",
        "/usr/lib/llvm-20",
    )
    if (
        want_ver in ("23", "llvm-23", "mlir-23")
        or env.get("MLIR_SYS_230_PREFIX")
        or env.get("LLVM_SYS_231_PREFIX")
    ):
        if not env.get("MLIR_SYS_230_PREFIX"):
            for cand in cand_23:
                if _prefix_matches_llvm_major(pathlib.Path(cand), "23"):
                    env["MLIR_SYS_230_PREFIX"] = cand
                    break
        if env.get("MLIR_SYS_230_PREFIX"):
            env.setdefault("LLVM_SYS_231_PREFIX", env["MLIR_SYS_230_PREFIX"])
            env.setdefault("TABLEGEN_230_PREFIX", env["MLIR_SYS_230_PREFIX"])
    else:
        if not env.get("MLIR_SYS_200_PREFIX"):
            for cand in cand_20:
                if _prefix_matches_llvm_major(pathlib.Path(cand), "20"):
                    env["MLIR_SYS_200_PREFIX"] = cand
                    break
        if env.get("MLIR_SYS_200_PREFIX"):
            env.setdefault("LLVM_SYS_201_PREFIX", env["MLIR_SYS_200_PREFIX"])
            env.setdefault("TABLEGEN_200_PREFIX", env["MLIR_SYS_200_PREFIX"])
        elif not want_ver:
            for cand in cand_23:
                if _prefix_matches_llvm_major(pathlib.Path(cand), "23"):
                    env["MLIR_SYS_230_PREFIX"] = cand
                    env.setdefault("LLVM_SYS_231_PREFIX", cand)
                    env.setdefault("TABLEGEN_230_PREFIX", cand)
                    break

    if os.name != "nt":
        lib_parts = [p for p in env.get("LIBRARY_PATH", "").split(os.pathsep) if p]
        for brew_lib in ("/opt/homebrew/lib", "/usr/local/lib"):
            if pathlib.Path(brew_lib).is_dir() and brew_lib not in lib_parts:
                lib_parts.insert(0, brew_lib)
        if lib_parts:
            env["LIBRARY_PATH"] = os.pathsep.join(lib_parts)

    _configure_target_disk_fallbacks(repo_root, env)
    return env


def _prefix_matches_llvm_major(prefix: pathlib.Path, major: str) -> bool:
    """Checks whether `prefix` contains an LLVM + MLIR installation matching `major`.

    Args:
        prefix: Candidate installation directory.
        major: Expected LLVM major version string (`"20"` or `"23"`).

    Returns:
        `True` if `prefix` ships `include/mlir-c/IR.h` and its `llvm-config` matches `major`.
    """
    if not prefix.is_dir() or not (prefix / "include" / "mlir-c" / "IR.h").is_file():
        return False
    exe_name = "llvm-config.exe" if os.name == "nt" else "llvm-config"
    cfg_bin = prefix / "bin" / exe_name
    if not cfg_bin.is_file():
        return f"@{major}" in str(prefix) or f"-{major}" in str(prefix)
    proc = subprocess.run(
        [str(cfg_bin), "--version"],
        capture_output=True,
        text=True,
        check=False,
    )
    return proc.returncode == 0 and proc.stdout.strip().startswith(f"{major}.")


def _configure_target_disk_fallbacks(
    repo_root: pathlib.Path, env: dict[str, str]
) -> None:
    """Checks free disk space on the default Cargo target directory and adjusts `CARGO_TARGET_DIR`/`TMPDIR`.

    Args:
        repo_root: Repository root directory.
        env: Mutable environment dictionary.
    """
    if env.get("CARGO_TARGET_DIR"):
        return
    meta = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=repo_root,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    if meta.returncode != 0:
        return
    try:
        default_tgt_str = str(json.loads(meta.stdout).get("target_directory", ""))
    except json.JSONDecodeError:
        return
    if not default_tgt_str:
        return
    default_tgt = pathlib.Path(default_tgt_str)
    probe_dir = default_tgt if default_tgt.is_dir() else default_tgt.parent
    if not probe_dir.is_dir():
        return
    try:
        avail_bytes = shutil.disk_usage(probe_dir).free
    except OSError:
        return
    if avail_bytes < 1024 * 1024 * 1024:
        env["CARGO_TARGET_DIR"] = str(repo_root / "target")
    elif (
        os.name != "nt"
        and avail_bytes > 10 * 1024 * 1024 * 1024
        and default_tgt.is_dir()
    ):
        tmp_probe = pathlib.Path(env.get("TMPDIR", "/tmp"))
        if tmp_probe.is_dir() and shutil.disk_usage(tmp_probe).free < 512 * 1024 * 1024:
            alt_tmp = default_tgt / "tmp"
            alt_tmp.mkdir(parents=True, exist_ok=True)
            env["TMPDIR"] = str(alt_tmp)


@contextlib.contextmanager
def cross_platform_file_lock(lock_path: pathlib.Path) -> Iterator[None]:
    """Acquires an exclusive advisory lock using `msvcrt` on Windows or `fcntl` on POSIX.

    Args:
        lock_path: Path to the lockfile to open and lock exclusively.

    Yields:
        Control while the exclusive lock is held.
    """
    lock_path.parent.mkdir(parents=True, exist_ok=True)
    with lock_path.open("a+b") as handle:
        if sys.platform == "win32":
            import msvcrt

            handle.seek(0)
            if handle.tell() == 0:
                handle.write(b"L")
                handle.flush()
            handle.seek(0)
            msvcrt.locking(handle.fileno(), msvcrt.LK_LOCK, 1)
            try:
                yield
            finally:
                handle.seek(0)
                msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
        else:
            import fcntl

            fcntl.flock(handle.fileno(), fcntl.LOCK_EX)
            try:
                yield
            finally:
                fcntl.flock(handle.fileno(), fcntl.LOCK_UN)


def verify_workspace_and_cleanroom_policies(repo_root: pathlib.Path) -> list[str]:
    """Validates workspace membership, unified `CoblangError` policy, remote-upload ban, and GPLv3 boundary.

    Args:
        repo_root: Repository root directory.

    Returns:
        List of human-readable policy violation strings (`[]` when 100% compliant).
    """
    violations: list[str] = []
    cargo_text = (repo_root / "Cargo.toml").read_text(encoding="utf-8")
    members_match = re.search(
        r"(?ms)^\[workspace\]\s.*?^members\s*=\s*\[(.*?)\]", cargo_text
    )
    configured_members = (
        set(re.findall(r'"([^"]+)"', members_match.group(1)))
        if members_match
        else set()
    )
    discovered_members = {"."}
    for container_name in ("crates", "tools"):
        container = repo_root / container_name
        if container.is_dir():
            for child in sorted(container.iterdir()):
                if child.is_dir() and (child / "Cargo.toml").is_file():
                    discovered_members.add(f"{container_name}/{child.name}")
    if configured_members != discovered_members:
        missing = sorted(discovered_members - configured_members)
        stale = sorted(configured_members - discovered_members)
        violations.append(
            f"Workspace member mismatch in Cargo.toml: missing={missing}, stale={stale}"
        )

    forbidden_deps_re = re.compile(
        r"^\s*(?:anyhow|thiserror|eyre|miette|snafu)\b", re.MULTILINE
    )
    toml_paths = [
        repo_root / "Cargo.toml",
        *sorted((repo_root / "crates").glob("*/Cargo.toml")),
        *sorted((repo_root / "tools").glob("*/Cargo.toml")),
    ]
    for toml_path in toml_paths:
        if toml_path.is_file() and forbidden_deps_re.search(
            toml_path.read_text(encoding="utf-8")
        ):
            violations.append(
                f"Policy violation in {toml_path.relative_to(repo_root)}: "
                "forbidden error crate detected (use unified CoblangError with derive_more)"
            )

    forbidden_upload_re = re.compile(r"\bgit" + r"\s+" + r"push\b")
    script_candidates = [
        p
        for p in sorted((repo_root / "scripts").rglob("*"))
        if p.is_file() and "__pycache__" not in p.parts and p.suffix != ".pyc"
    ]
    workflow_candidates = sorted((repo_root / ".github" / "workflows").glob("*.yml"))
    for wf_path in [*script_candidates, *workflow_candidates]:
        if wf_path.is_file():
            text = wf_path.read_text(encoding="utf-8", errors="replace")
            if forbidden_upload_re.search(text):
                violations.append(
                    f"Policy violation in {wf_path.relative_to(repo_root)}: "
                    "forbidden remote upload command detected"
                )

    forbidden_embed_re = re.compile(r"include_(?:str|bytes)!\s*\([^)]*ported/")
    dyn_err_re = re.compile(r"Box<\s*dyn\s+(?:std::error::|core::error::)?Error\b")
    res_str_re = re.compile(r"\bResult\s*<\s*[^<>]+,\s*String\s*>")
    for base_name in ("src", "tools", "crates"):
        base = repo_root / base_name
        if not base.exists():
            continue
        for rs_path in sorted(base.rglob("*.rs")):
            content = rs_path.read_text(encoding="utf-8")
            rel = rs_path.relative_to(repo_root)
            if forbidden_embed_re.search(content):
                violations.append(
                    f"Clean-room violation in {rel}: compiler/tooling embeds ported GPLv3 test data"
                )
            for line_no, raw_ln in enumerate(content.splitlines(), 1):
                if raw_ln.lstrip().startswith("//"):
                    continue
                if dyn_err_re.search(raw_ln) or res_str_re.search(raw_ln):
                    violations.append(
                        f"Error-policy violation in {rel}:{line_no}: "
                        "use CoblangError instead of Box<dyn Error> or Result<T, String>"
                    )

    violations.extend(audit_python_doc_coverage(repo_root))
    violations.extend(verify_python_self_tests(repo_root))
    return violations


def _check_function_docstring_args(
    fn_node: ast.FunctionDef | ast.AsyncFunctionDef, rel_label: str
) -> list[str]:
    """Verifies that `fn_node` has a docstring documenting every non-`self`/`cls` parameter.

    Args:
        fn_node: AST function or method definition node.
        rel_label: Repository-relative path label for violation messages.

    Returns:
        List of docstring/argument coverage violations for `fn_node`.
    """
    errs: list[str] = []
    doc = ast.get_docstring(fn_node)
    if not doc or not doc.strip():
        return [
            f"Python doc violation in {rel_label}:{fn_node.lineno}: `{fn_node.name}` lacks docstring"
        ]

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
    return errs


def audit_python_doc_coverage(repo_root: pathlib.Path) -> list[str]:
    """AST-audits all repository Python scripts for 100% module, class, function, and `Args:` coverage.

    Args:
        repo_root: Repository root directory.

    Returns:
        List of docstring coverage violations (`[]` when 100% covered).
    """
    violations: list[str] = []
    py_files = [
        *sorted((repo_root / "benchmarks").glob("*.py")),
        *sorted((repo_root / "scripts").glob("*.py")),
        *sorted((repo_root / "scripts" / "ci").glob("*.py")),
    ]
    for py_path in py_files:
        if not py_path.is_file():
            continue
        rel = str(py_path.relative_to(repo_root))
        tree = ast.parse(py_path.read_text(encoding="utf-8"), filename=rel)
        mod_doc = ast.get_docstring(tree)
        if not mod_doc or not mod_doc.strip():
            violations.append(
                f"Python doc violation in {rel}:1: missing module docstring"
            )
        for node in tree.body:
            if isinstance(node, ast.ClassDef):
                cls_doc = ast.get_docstring(node)
                if not cls_doc or not cls_doc.strip():
                    violations.append(
                        f"Python doc violation in {rel}:{node.lineno}: class `{node.name}` lacks docstring"
                    )
                for item in node.body:
                    if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)):
                        violations.extend(_check_function_docstring_args(item, rel))
            elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                violations.extend(_check_function_docstring_args(node, rel))
    return violations


def verify_python_self_tests(repo_root: pathlib.Path) -> list[str]:
    """Runs `--self-test` across benchmark and CI Python scripts to verify branch-complete unit suites.

    Args:
        repo_root: Repository root directory.

    Returns:
        List of failed `--self-test` invocations (`[]` when all pass).
    """
    violations: list[str] = []
    scripts_with_self_tests = (
        repo_root / "benchmarks" / "run_benchmarks.py",
        repo_root / "scripts" / "build_pgo.py",
        repo_root / "scripts" / "build_wasm_sysroot.py",
        repo_root / "scripts" / "coblang_gdb.py",
        repo_root / "scripts" / "coblang_lldb.py",
        repo_root / "scripts" / "fetch_upstream_tests.py",
        repo_root / "scripts" / "ci" / "provision_gcobol_linux.py",
        repo_root / "scripts" / "ci" / "provision_gnucobol_windows.py",
        repo_root / "scripts" / "ci" / "provision_hyperfine_windows.py",
        repo_root / "scripts" / "ci" / "provision_llvm_mlir_msvc.py",
        repo_root / "scripts" / "ci" / "provision_wasm_toolchain.py",
        repo_root / "scripts" / "ci" / "render_github_release_body.py",
        repo_root / "scripts" / "ci" / "package_release_sdk.py",
        repo_root / "scripts" / "ci" / "validate_distro_manifests.py",
    )
    for script_path in scripts_with_self_tests:
        if not script_path.is_file():
            continue
        proc = subprocess.run(
            [sys.executable, str(script_path), "--self-test"],
            cwd=repo_root,
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode != 0:
            rel = script_path.relative_to(repo_root)
            violations.append(
                f"Python self-test failed in {rel}: {proc.stderr.strip()}"
            )
    return violations


def resolve_llvm_cov_dir(repo_root: pathlib.Path, env: dict[str, str]) -> pathlib.Path:
    """Resolves `CARGO_LLVM_COV_TARGET_DIR` and marks it with `CACHEDIR.TAG`.

    Args:
        repo_root: Repository root directory.
        env: Subprocess environment dictionary.

    Returns:
        Initialized `llvm-cov` target directory path.

    Raises:
        RuntimeError: If `cargo metadata` fails when probing the base target directory.
    """
    existing = env.get("CARGO_LLVM_COV_TARGET_DIR")
    if existing:
        cov_dir = pathlib.Path(existing)
    elif env.get("CARGO_TARGET_DIR"):
        cov_dir = pathlib.Path(env["CARGO_TARGET_DIR"]) / "llvm-cov-coblang"
    else:
        proc = subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--no-deps"],
            cwd=repo_root,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode != 0:
            raise RuntimeError(f"cargo metadata failed: {proc.stderr.strip()}")
        target_dir = pathlib.Path(str(json.loads(proc.stdout)["target_directory"]))
        cov_dir = target_dir / "llvm-cov-coblang"

    cov_dir.mkdir(parents=True, exist_ok=True)
    (cov_dir / "CACHEDIR.TAG").write_text(
        "Signature: 8a477f597d28d172789f06886806bc55\n", encoding="utf-8"
    )
    return cov_dir


def run_coverage_gate(repo_root: pathlib.Path, env: dict[str, str]) -> None:
    """Executes Gate 6 (`cargo +nightly llvm-cov --workspace --branch`) verifying 100.00% coverage.

    Args:
        repo_root: Repository root directory.
        env: Subprocess environment dictionary.

    Raises:
        RuntimeError: If `llvm-cov` fails or any function, line, or branch is uncovered.
    """
    cov_dir = resolve_llvm_cov_dir(repo_root, env)
    cov_env = dict(env)
    cov_env["CARGO_LLVM_COV_TARGET_DIR"] = str(cov_dir)
    lock_path = cov_dir / ".check-quality.lock"

    cleanup_patterns = (
        "debug/build/coblang-*",
        "debug/deps/libcoblang*",
        "debug/deps/coblang*",
        "debug/libcoblang_rt*",
        "debug/coblang_rt*",
        "debug/coblang*",
        "debug/cobc*",
        "debug/gcobol*",
    )
    with cross_platform_file_lock(lock_path):
        for pattern in cleanup_patterns:
            for entry in glob.glob(str(cov_dir / pattern)):
                entry_path = pathlib.Path(entry)
                if entry_path.is_dir() and not entry_path.is_symlink():
                    shutil.rmtree(entry_path, ignore_errors=True)
                else:
                    try:
                        entry_path.unlink()
                    except OSError:
                        pass

        summary_json = cov_dir / "llvm-cov-summary.json"
        subprocess.run(
            ["cargo", "+nightly", "llvm-cov", "clean", "--workspace"],
            cwd=repo_root,
            env=cov_env,
            check=True,
        )
        subprocess.run(
            [
                "cargo",
                "+nightly",
                "llvm-cov",
                "--workspace",
                "--branch",
                "--json",
                "--summary-only",
                "--output-path",
                str(summary_json),
            ],
            cwd=repo_root,
            env=cov_env,
            check=True,
        )
        report = json.loads(summary_json.read_text(encoding="utf-8"))

    totals = report["data"][0]["totals"]
    failed_metrics: list[str] = []
    for metric in ("functions", "lines", "branches"):
        info = totals[metric]
        count = int(info["count"])
        covered = int(info["covered"])
        pct = float(info["percent"])
        print(f"  {metric:10s}: {covered}/{count} ({pct:.2f}%)")
        if count > 0 and covered != count:
            failed_metrics.append(f"{metric} ({covered}/{count})")
            print(
                f"Coverage gate failed: {metric} covered {covered}/{count}",
                file=sys.stderr,
            )
            for file_entry in report["data"][0].get("files", []):
                sm = file_entry["summary"][metric]
                if int(sm["count"]) > 0 and int(sm["covered"]) != int(sm["count"]):
                    print(
                        f"  uncovered {metric} in {file_entry['filename']}: {sm['covered']}/{sm['count']}",
                        file=sys.stderr,
                    )
    if failed_metrics:
        raise RuntimeError(f"coverage below 100%: {', '.join(failed_metrics)}")


def run_checked_step(
    cmd: Sequence[str],
    repo_root: pathlib.Path,
    env: dict[str, str],
) -> None:
    """Runs a subprocess command and raises `RuntimeError` on non-zero exit.

    Args:
        cmd: Command argv sequence.
        repo_root: Working directory.
        env: Subprocess environment dictionary.

    Raises:
        RuntimeError: When `cmd` exits with a non-zero status code.
    """
    proc = subprocess.run(list(cmd), cwd=repo_root, env=env, check=False)
    if proc.returncode != 0:
        raise RuntimeError(f"command failed (exit {proc.returncode}): {' '.join(cmd)}")


def run_self_test(repo_root: pathlib.Path) -> int:
    """Runs fast cross-platform lock and policy verification self-tests.

    Args:
        repo_root: Repository root directory.

    Returns:
        Exit code `0` on success, `1` on policy failure.
    """
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        lock_file = pathlib.Path(tmp) / "lock.test"
        with cross_platform_file_lock(lock_file):
            assert lock_file.exists()
    win_env = {
        "PATH": r"C:\Program Files\Git\usr\bin;C:\Windows\system32;C:\VS\VC\Tools\MSVC\14.52\bin\HostX64\x64",
        "VCToolsInstallDir": r"C:\VS\VC\Tools\MSVC\14.52\\",
        "VSCMD_ARG_HOST_ARCH": "X64",
        "VSCMD_ARG_TGT_ARCH": "x64",
    }
    prioritize_windows_msvc_path(win_env, sep=";", is_windows=True)
    ordered = win_env["PATH"].split(";")
    assert ordered[0].endswith(r"HostX64\x64")
    assert ordered[-1] == r"C:\Program Files\Git\usr\bin"
    violations = verify_workspace_and_cleanroom_policies(repo_root)
    if violations:
        for violation in violations:
            print(violation, file=sys.stderr)
        return 1
    print("check_quality.py: self-test and policy verification passed.")
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    """CLI entry point executing all 7 quality gates across Unix and Windows MSVC.

    Args:
        argv: Optional CLI argument sequence excluding `sys.argv[0]`.

    Returns:
        Process exit status (`0` when all gates pass, `1` on failure).
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--policy-only",
        action="store_true",
        help="Run only Gate 5 (workspace member, error enum, remote-upload ban, & clean-room checks).",
    )
    parser.add_argument(
        "--jobs",
        type=int,
        default=16 if os.name != "nt" else 8,
        help="Worker concurrency passed to `coblang-test run -j`.",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run lock and policy self-tests without invoking Cargo builds.",
    )
    args = parser.parse_args(argv)

    repo_root = pathlib.Path(__file__).resolve().parent.parent
    if args.self_test:
        return run_self_test(repo_root)

    if args.policy_only:
        violations = verify_workspace_and_cleanroom_policies(repo_root)
        if violations:
            for violation in violations:
                print(violation, file=sys.stderr)
            return 1
        return 0

    env = configure_quality_env(repo_root)
    try:
        print("==> [1/7] Checking rustfmt...")
        run_checked_step(["cargo", "fmt", "--all", "--", "--check"], repo_root, env)

        print("==> [2/7] Checking strictest Clippy lints (workspace, all targets)...")
        run_checked_step(
            ["cargo", "clippy", "--workspace", "--all-targets", "--", "-D", "warnings"],
            repo_root,
            env,
        )

        print("==> [3/7] Checking Rustdoc (including private items)...")
        doc_env = dict(env)
        doc_env["RUSTDOCFLAGS"] = (
            "-D warnings -D missing_docs "
            "-D rustdoc::broken_intra_doc_links "
            "-D rustdoc::private_intra_doc_links"
        )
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
            doc_env,
        )

        print(
            "==> [4/7] Checking 5-way doc coverage (file, module, struct/enum/trait, fn, & # Arguments)..."
        )
        run_checked_step(
            [
                sys.executable,
                str(repo_root / "scripts" / "update-readme-shields.py"),
                "--metric",
                "doc",
                "--verify-strict-100",
            ],
            repo_root,
            env,
        )

        print(
            "==> [5/7] Checking workspace members, error policy, no-push policy & GPLv3 clean-room boundary..."
        )
        violations = verify_workspace_and_cleanroom_policies(repo_root)
        if violations:
            for violation in violations:
                print(violation, file=sys.stderr)
            return 1

        print("==> [6/7] Running 100% function, line & branch coverage gate...")
        run_coverage_gate(repo_root, env)

        print(
            "==> [7/7] Running full ported test suite (gcobol + gnucobol + nist85 + canary) with ratchet..."
        )
        run_checked_step(
            ["cargo", "build", "--quiet", "-p", "coblang-rt-abi", "--lib"],
            repo_root,
            env,
        )
        run_checked_step(
            [
                "cargo",
                "build",
                "--quiet",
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
        run_checked_step(
            [
                "cargo",
                "run",
                "--quiet",
                "-p",
                "coblang-test-runner",
                "--bin",
                "coblang-test",
                "--",
                "run",
                "--bundle-dir",
                "tests",
                "--baseline",
                "tests/expectations/baseline.toml",
                "--ratchet",
                "-j",
                str(args.jobs),
            ],
            repo_root,
            env,
        )
    except (RuntimeError, subprocess.CalledProcessError) as exc:
        print(f"check_quality.py: {exc}", file=sys.stderr)
        return 1

    print(
        "All 7 quality gates passed "
        "(100% docs, strict lints, clean-room, 100% fn/line/branch coverage, full-suite ratchet)."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
