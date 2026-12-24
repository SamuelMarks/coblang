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
7. Full 2,586-test conformance ratchet (`coblang-test run ... --ratchet --require-all-pass`)
"""

from __future__ import annotations

import argparse
import ast
import contextlib
import glob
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
import types
import unittest
from collections.abc import Iterator, Mapping, Sequence
from unittest import mock

_SCRIPTS_DIR = str(pathlib.Path(__file__).resolve().parent)
sys.path = [_SCRIPTS_DIR, *[p for p in sys.path if p != _SCRIPTS_DIR]]

import doc_coverage_audit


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


DEFAULT_BREW_LIBS: tuple[str, ...] = ("/opt/homebrew/lib", "/usr/local/lib")


def configure_quality_env(
    repo_root: pathlib.Path,
    *,
    is_windows: bool = os.name == "nt",
    brew_libs: Sequence[str] = DEFAULT_BREW_LIBS,
) -> dict[str, str]:
    """Builds a cross-platform Cargo/LLVM/MLIR subprocess environment.

    Args:
        repo_root: Repository root directory.
        is_windows: Whether Windows environment rules are active.
        brew_libs: Candidate Unix library directories prepended to `LIBRARY_PATH`.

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

    if not is_windows:
        lib_parts = [p for p in env.get("LIBRARY_PATH", "").split(os.pathsep) if p]
        for brew_lib in brew_libs:
            if pathlib.Path(brew_lib).is_dir() and brew_lib not in lib_parts:
                lib_parts.insert(0, brew_lib)
        if lib_parts:
            env["LIBRARY_PATH"] = os.pathsep.join(lib_parts)

    _configure_target_disk_fallbacks(repo_root, env, is_windows=is_windows)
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
    repo_root: pathlib.Path,
    env: dict[str, str],
    *,
    is_windows: bool = os.name == "nt",
) -> None:
    """Checks free disk space on the default Cargo target directory and adjusts `CARGO_TARGET_DIR`/`TMPDIR`.

    Args:
        repo_root: Repository root directory.
        env: Mutable environment dictionary.
        is_windows: Whether Windows disk rules are active.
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
        not is_windows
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

            handle.seek(0, os.SEEK_END)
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


def _strip_rust_comments_and_strings(src: str) -> str:
    """Replaces Rust line/block comments and string literals with newline-preserving spaces.

    Args:
        src: Raw Rust `.rs` file contents.

    Returns:
        Sanitized Rust source preserving exact 1-based line numbers.
    """
    out: list[str] = []
    idx = 0
    length = len(src)
    while idx < length:
        ch = src[idx]
        if ch == "/" and idx + 1 < length and src[idx + 1] == "/":
            while idx < length and src[idx] != "\n":
                idx += 1
        elif ch == "/" and idx + 1 < length and src[idx + 1] == "*":
            depth = 1
            idx += 2
            while idx < length and depth > 0:
                if src[idx] == "/" and idx + 1 < length and src[idx + 1] == "*":
                    depth += 1
                    idx += 2
                elif src[idx] == "*" and idx + 1 < length and src[idx + 1] == "/":
                    depth -= 1
                    idx += 2
                else:
                    out.append("\n" if src[idx] == "\n" else " ")
                    idx += 1
        elif ch == "r" and idx + 1 < length and src[idx + 1] in ("#", '"'):
            hashes = 0
            probe = idx + 1
            while probe < length and src[probe] == "#":
                hashes += 1
                probe += 1
            if probe < length and src[probe] == '"':
                close = '"' + ("#" * hashes)
                end = src.find(close, probe + 1)
                stop = (end + len(close)) if end != -1 else length
                seg = src[idx:stop]
                out.append("\n" * seg.count("\n"))
                idx = stop
            else:
                out.append(ch)
                idx += 1
        elif ch == '"':
            idx += 1
            while idx < length:
                if src[idx] == "\\":
                    if idx + 1 < length and src[idx + 1] == "\n":
                        out.append("\n")
                    idx += 2
                elif src[idx] == '"':
                    idx += 1
                    break
                else:
                    if src[idx] == "\n":
                        out.append("\n")
                    idx += 1
        else:
            out.append(ch)
            idx += 1
    return "".join(out)


def scan_rust_error_policy_violations(source_text: str, rel_label: str) -> list[str]:
    """Scans a Rust file across multi-line tokens for prohibited error types and traits.

    Detects nested generic `Result<Vec<T>, String>`, multi-line `Result<\\n T,\\n String\\n>`,
    `Box<dyn Error>`, and crate-local `impl std::error::Error` outside `src/error.rs`.

    Args:
        source_text: Raw UTF-8 `.rs` source text.
        rel_label: Repository-relative POSIX path label (e.g. `"src/error.rs"`).

    Returns:
        List of error-policy violation messages (`[]` when compliant).
    """
    violations: list[str] = []
    clean = _strip_rust_comments_and_strings(source_text)
    dyn_err_re = re.compile(
        r"\bBox\s*<\s*dyn\s+(?:(?:std|core)\s*::\s*error\s*::\s*)?Error\b"
    )
    for match in dyn_err_re.finditer(clean):
        line_no = clean[: match.start()].count("\n") + 1
        violations.append(
            f"Error-policy violation in {rel_label}:{line_no}: "
            "use CoblangError instead of Box<dyn Error>"
        )

    norm_rel = rel_label.replace("\\", "/")
    if norm_rel != "src/error.rs":
        impl_err_re = re.compile(
            r"\bimpl\b[^{;]*\b(?:(?:std|core)\s*::\s*error\s*::\s*)?Error\s+for\b"
        )
        for match in impl_err_re.finditer(clean):
            line_no = clean[: match.start()].count("\n") + 1
            violations.append(
                f"Error-policy violation in {rel_label}:{line_no}: "
                "crate-local `impl Error` detected (use unified CoblangError)"
            )

    for match in re.finditer(r"\bResult\s*<", clean):
        pos = match.end()
        depth = 1
        top_comma = -1
        while pos < len(clean) and depth > 0:
            ch = clean[pos]
            if ch == "<":
                depth += 1
            elif ch == ">":
                depth -= 1
                if depth == 0:
                    break
            elif ch == "," and depth == 1 and top_comma == -1:
                top_comma = pos
            pos += 1
        if depth == 0 and top_comma != -1:
            err_ty = " ".join(clean[top_comma + 1 : pos].split())
            if re.fullmatch(r"(?:(?:std|alloc)\s*::\s*string\s*::\s*)?String", err_ty):
                line_no = clean[: match.start()].count("\n") + 1
                violations.append(
                    f"Error-policy violation in {rel_label}:{line_no}: "
                    "use CoblangError instead of Result<T, String>"
                )
    return violations


def _parse_toml_lint_tables(
    cargo_toml_text: str, section_prefix: str
) -> dict[str, str]:
    """Extracts normalized `category.lint_name -> rhs` entries from `[<section_prefix>.*]` tables.

    Args:
        cargo_toml_text: Raw `Cargo.toml` text.
        section_prefix: Section header prefix (`"workspace.lints"` or `"lints"`).

    Returns:
        Dictionary mapping `"<category>.<lint_key>"` to normalized value text.
    """
    entries: dict[str, str] = {}
    current_cat: str | None = None
    hdr_re = re.compile(r"^\s*\[([^\]]+)\]\s*$")
    prefix_dot = f"{section_prefix}."
    for raw_line in cargo_toml_text.splitlines():
        clean = raw_line.split("#", 1)[0].strip()
        if not clean:
            continue
        hdr_m = hdr_re.match(clean)
        if hdr_m:
            sec_name = hdr_m.group(1).strip()
            current_cat = (
                sec_name[len(prefix_dot) :] if sec_name.startswith(prefix_dot) else None
            )
            continue
        if current_cat is not None and "=" in clean:
            key, val = clean.split("=", 1)
            entries[f"{current_cat}.{key.strip()}"] = " ".join(val.strip().split())
    return entries


def verify_workspace_lint_parity(repo_root: pathlib.Path) -> list[str]:
    """Verifies all workspace members inherit `[workspace.lints]` or match it (for the 4 FFI crates).

    Args:
        repo_root: Repository root directory.

    Returns:
        List of lint-configuration drift violations (`[]` when 100% aligned).
    """
    violations: list[str] = []
    root_toml = (repo_root / "Cargo.toml").read_text(encoding="utf-8")
    ws_lints = _parse_toml_lint_tables(root_toml, "workspace.lints")
    ffi_members = {
        "crates/coblang-mlir-ffi",
        "crates/coblang-codegen",
        "crates/coblang-dynload",
        "crates/coblang-rt-abi",
        "crates/coblang-wasm",
    }
    member_tomls = [
        *sorted((repo_root / "crates").glob("*/Cargo.toml")),
        *sorted((repo_root / "tools").glob("*/Cargo.toml")),
    ]
    for toml_path in member_tomls:
        rel_dir = toml_path.parent.relative_to(repo_root).as_posix()
        text = toml_path.read_text(encoding="utf-8")
        if re.search(r"(?m)^\s*lints\.workspace\s*=\s*true\b", text) or re.search(
            r"(?ms)^\[lints\]\s+workspace\s*=\s*true\b", text
        ):
            continue
        if rel_dir not in ffi_members:
            violations.append(
                f"Lint-policy violation in {rel_dir}/Cargo.toml: "
                "non-FFI crate must set `[lints] workspace = true`"
            )
            continue
        crate_lints = _parse_toml_lint_tables(text, "lints")
        expected = dict(ws_lints)
        expected["rust.unsafe_code"] = '"deny"'
        if crate_lints != expected:
            missing = sorted(set(expected) - set(crate_lints))
            extra = sorted(set(crate_lints) - set(expected))
            mismatched = sorted(
                k
                for k in (set(expected) & set(crate_lints))
                if crate_lints[k] != expected[k]
            )
            violations.append(
                f"Lint-policy drift in {rel_dir}/Cargo.toml: "
                f"missing={missing}, extra={extra}, mismatched={mismatched}"
            )
    return violations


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
        if forbidden_deps_re.search(toml_path.read_text(encoding="utf-8")):
            violations.append(
                f"Policy violation in {toml_path.relative_to(repo_root)}: "
                "forbidden error crate detected (use unified CoblangError with derive_more)"
            )

    forbidden_upload_re = re.compile(r"\bgit" + r"\s+" + r"push\b")
    forbidden_node_mgr_re = re.compile(r"\b(?:" + "mi" + "se" + "|" + "fn" + r"m)\b")
    script_candidates = [
        p
        for p in sorted((repo_root / "scripts").rglob("*"))
        if p.is_file() and "__pycache__" not in p.parts and p.suffix != ".pyc"
    ]
    workflow_candidates = sorted((repo_root / ".github" / "workflows").glob("*.yml"))
    precommit_cfg = repo_root / ".pre-commit-config.yaml"
    upload_scan_paths = [*script_candidates, *workflow_candidates]
    if precommit_cfg.is_file():
        upload_scan_paths.append(precommit_cfg)
    for wf_path in upload_scan_paths:
        text = wf_path.read_text(encoding="utf-8", errors="replace")
        if forbidden_upload_re.search(text):
            violations.append(
                f"Policy violation in {wf_path.relative_to(repo_root)}: "
                "forbidden remote upload command detected"
            )
        if forbidden_node_mgr_re.search(text):
            violations.append(
                f"Policy violation in {wf_path.relative_to(repo_root)}: "
                "forbidden Node.js version manager detected (use libscript natively)"
            )

    forbidden_embed_re = re.compile(r"include_(?:str|bytes)!\s*\([^)]*ported/")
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
            violations.extend(
                scan_rust_error_policy_violations(content, rel.as_posix())
            )

    violations.extend(verify_workspace_lint_parity(repo_root))

    violations.extend(verify_native_scoreboard_parity(repo_root))
    violations.extend(audit_python_doc_coverage(repo_root))
    _, _, c_cpp_doc_violations = doc_coverage_audit.audit_c_cpp_doc_coverage(repo_root)
    violations.extend(c_cpp_doc_violations)
    violations.extend(verify_python_and_shell_lints(repo_root))
    violations.extend(verify_ts_esm_glue_quality(repo_root))
    violations.extend(verify_python_self_tests(repo_root))
    violations.extend(verify_python_branch_coverage(repo_root))
    return violations


def _verify_single_scoreboard_pair(
    exp_dir: pathlib.Path,
    json_name: str,
    md_name: str,
    expected_total: int,
) -> list[str]:
    """Verifies a `(SCOREBOARD*.json, SCOREBOARD*.md)` pair reports `expected_total` PASS with 0 XFAIL/SKIP/FAIL/XPASS.

    Args:
        exp_dir: Path to `tests/expectations`.
        json_name: Scoreboard JSON filename (e.g. `"SCOREBOARD.json"`).
        md_name: Scoreboard Markdown filename (e.g. `"SCOREBOARD.md"`).
        expected_total: Expected total test count matching `baseline*.toml`.

    Returns:
        List of scoreboard parity violations (`[]` when 100% PASS).
    """
    violations: list[str] = []
    json_path = exp_dir / json_name
    md_path = exp_dir / md_name
    if not (json_path.is_file() and md_path.is_file()):
        return [
            f"Missing expectation scoreboard `{json_name}` or `{md_name}` in tests/expectations/"
        ]
    try:
        sb_data = json.loads(json_path.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        return [f"Malformed JSON in tests/expectations/{json_name}: {exc}"]

    tot = sb_data.get("total", {})
    if (
        tot.get("total") != expected_total
        or tot.get("pass") != expected_total
        or tot.get("xfail") != 0
        or tot.get("skip") != 0
        or tot.get("fail") != 0
        or tot.get("xpass") != 0
    ):
        violations.append(
            f"{json_name} total mismatch ({expected_total} PASS expected): {tot}"
        )

    expected_md_row = f"| **TOTAL** | **{expected_total}** | **{expected_total}** | **0** | **0** | **0** | **0** |"
    if expected_md_row not in md_path.read_text(encoding="utf-8"):
        violations.append(
            f"{md_name} missing zero-XFAIL/zero-SKIP total row `{expected_md_row}`"
        )
    return violations


def verify_native_scoreboard_parity(repo_root: pathlib.Path) -> list[str]:
    """Verifies all `baseline*.toml` and `SCOREBOARD*.{json,md}` artifacts match at 0 XFAIL / 0 SKIP.

    Args:
        repo_root: Repository root directory.

    Returns:
        List of baseline/scoreboard parity or non-PASS violations (`[]` when 100% PASS).
    """
    violations: list[str] = []
    exp_dir = repo_root / "tests" / "expectations"
    baseline_files = sorted(exp_dir.glob("baseline*.toml"))
    if not (exp_dir / "baseline.toml").is_file():
        return ["Missing native expectation artifact in tests/expectations/"]

    expected_total: int | None = None
    for base_path in baseline_files:
        total_entries = 0
        for line_no, raw_line in enumerate(
            base_path.read_text(encoding="utf-8").splitlines(), 1
        ):
            stripped = raw_line.strip()
            if not stripped or stripped.startswith("#"):
                continue
            total_entries += 1
            parts = raw_line.split("\t")
            status = parts[1].strip() if len(parts) >= 2 else ""
            if status != "PASS":
                violations.append(
                    f"Non-PASS baseline entry in tests/expectations/{base_path.name}:{line_no}: `{status}`"
                )
        if expected_total is None:
            expected_total = total_entries
        elif total_entries != expected_total:
            violations.append(
                f"Baseline entry count mismatch in {base_path.name}: got {total_entries}, expected {expected_total}"
            )

    eff_total = expected_total if expected_total is not None else 0
    violations.extend(
        _verify_single_scoreboard_pair(
            exp_dir, "SCOREBOARD.json", "SCOREBOARD.md", eff_total
        )
    )
    if (exp_dir / "SCOREBOARD_WASM.json").is_file() or (
        exp_dir / "SCOREBOARD_WASM.md"
    ).is_file():
        violations.extend(
            _verify_single_scoreboard_pair(
                exp_dir, "SCOREBOARD_WASM.json", "SCOREBOARD_WASM.md", eff_total
            )
        )
    return violations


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


def _check_function_docstring_args(
    fn_node: ast.FunctionDef | ast.AsyncFunctionDef, rel_label: str
) -> list[str]:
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

    ret = fn_node.returns
    is_non_none_ret = ret is not None and not (
        isinstance(ret, ast.Constant) and ret.value is None
    )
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


def discover_repository_python_files(repo_root: pathlib.Path) -> list[pathlib.Path]:
    """Discovers all tracked repository `*.py` files recursively, excluding cache and build trees.

    Args:
        repo_root: Repository root directory.

    Returns:
        Sorted list of repository `.py` file paths.
    """
    excluded_dirs = {
        ".git",
        "target",
        "__pycache__",
        ".venv",
        ".wasm-cache",
        ".upstream-cache",
        ".mypy_cache",
        ".ruff_cache",
    }
    found: list[pathlib.Path] = []
    for py_path in sorted(repo_root.rglob("*.py")):
        rel_parts = py_path.relative_to(repo_root).parts
        if any(part in excluded_dirs for part in rel_parts):
            continue
        if py_path.is_file():
            found.append(py_path)
    return found


def audit_python_doc_coverage(repo_root: pathlib.Path) -> list[str]:
    """Recursively AST-audits all repository Python files for 100% module, class, fn, `Args:`, `Returns:`, and `Raises:` docs.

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
            violations.append(
                f"Python doc violation in {rel}:1: missing module docstring"
            )
        for node in ast.walk(tree):
            if isinstance(node, ast.ClassDef):
                cls_doc = ast.get_docstring(node)
                if not cls_doc or not cls_doc.strip():
                    violations.append(
                        f"Python doc violation in {rel}:{node.lineno}: class `{node.name}` lacks docstring"
                    )
            elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                violations.extend(_check_function_docstring_args(node, rel))
    return violations


def verify_python_and_shell_lints(repo_root: pathlib.Path) -> list[str]:
    """Runs `mypy --strict`, `ruff check`, and `shellcheck` across repository scripts when installed.

    Args:
        repo_root: Repository root directory.

    Returns:
        List of linter violations (`[]` when all installed linters pass).
    """
    violations: list[str] = []
    py_targets = [
        str(p.relative_to(repo_root))
        for p in discover_repository_python_files(repo_root)
    ]
    if py_targets:
        probe_mypy = subprocess.run(
            [sys.executable, "-m", "mypy", "--version"],
            cwd=repo_root,
            capture_output=True,
            text=True,
            check=False,
        )
        if probe_mypy.returncode == 0:
            res_mypy = subprocess.run(
                [sys.executable, "-m", "mypy", "--strict", *py_targets],
                cwd=repo_root,
                capture_output=True,
                text=True,
                check=False,
            )
            if res_mypy.returncode != 0:
                violations.append(
                    f"mypy --strict failed:\n{(res_mypy.stdout + res_mypy.stderr).strip()}"
                )
        probe_ruff = subprocess.run(
            [sys.executable, "-m", "ruff", "--version"],
            cwd=repo_root,
            capture_output=True,
            text=True,
            check=False,
        )
        if probe_ruff.returncode == 0:
            res_ruff = subprocess.run(
                [sys.executable, "-m", "ruff", "check", *py_targets],
                cwd=repo_root,
                capture_output=True,
                text=True,
                check=False,
            )
            if res_ruff.returncode != 0:
                violations.append(
                    f"ruff check failed:\n{(res_ruff.stdout + res_ruff.stderr).strip()}"
                )
    shellcheck_bin = shutil.which("shellcheck")
    sh_targets = [
        str(p.relative_to(repo_root))
        for p in sorted((repo_root / "scripts").glob("*.sh"))
        if p.is_file()
    ]
    if shellcheck_bin and sh_targets:
        res_sh = subprocess.run(
            [shellcheck_bin, *sh_targets],
            cwd=repo_root,
            capture_output=True,
            text=True,
            check=False,
        )
        if res_sh.returncode != 0:
            violations.append(
                f"shellcheck failed:\n{(res_sh.stdout + res_sh.stderr).strip()}"
            )
    return violations


def resolve_libscript_js_tool(
    tool_name: str,
    env: Mapping[str, str] | None = None,
    *,
    is_windows: bool = os.name == "nt",
) -> str | None:
    """Resolves `node` or `tsc` prioritizing `libscript` prefixes and excluding forbidden managers.

    Args:
        tool_name: Executable stem (`"node"` or `"tsc"`).
        env: Optional environment dictionary (`os.environ` when `None`).
        is_windows: Whether Windows `.cmd`/`.exe` executable suffixes apply.

    Returns:
        Resolved executable path string, or `None` when not installed.
    """
    eff_env = os.environ if env is None else env
    exts = (".cmd", ".exe", "") if is_windows else ("",)
    libscript_candidates = (
        ("LIBSCRIPT_ROOT_DIR", ("installed", "nodejs", "bin")),
        ("LIBSCRIPT_DATA_DIR", ("nodejs", "bin")),
    )
    for env_key, rel_parts in libscript_candidates:
        raw_base = eff_env.get(env_key, "").strip()
        if raw_base:
            for ext in exts:
                cand = pathlib.Path(raw_base).joinpath(*rel_parts) / f"{tool_name}{ext}"
                if cand.is_file():
                    return str(cand)
    sep = ";" if is_windows else os.pathsep
    banned_mgrs = ("mi" + "se", "fn" + "m")
    clean_dirs = [
        entry
        for entry in eff_env.get("PATH", "").split(sep)
        if entry and not any(mgr in entry.lower() for mgr in banned_mgrs)
    ]
    return shutil.which(tool_name, path=sep.join(clean_dirs))


def _extract_dts_template_parts(bindgen_text: str) -> tuple[str, str, str] | None:
    """Extracts the 3 `.d.ts` template blocks from `crates/coblang-wasm/src/ts_bindgen.rs`.

    Args:
        bindgen_text: Raw Rust source of `ts_bindgen.rs`.

    Returns:
        Tuple `(dts_header, instance_body, footer_decl)`, or `None` if markers are missing.
    """
    hdr_match = re.search(
        r'const DTS_HEADER_TYPES: &str = r#"(.*?)"#;', bindgen_text, re.DOTALL
    )
    raw_blocks = re.findall(
        r'out\.push_str\(\s*r"(.*?)"\s*,?\s*\);', bindgen_text, re.DOTALL
    )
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
    if not (
        preamble_p.is_file()
        and body_p.is_file()
        and bindgen_p.is_file()
        and harness_p.is_file()
    ):
        return []

    parts = _extract_dts_template_parts(bindgen_p.read_text(encoding="utf-8"))
    if parts is None:
        return [
            "Malformed TypeScript bindgen template in crates/coblang-wasm/src/ts_bindgen.rs"
        ]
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
                violations.append(
                    f"ESM glue 100% coverage failed:\n{(node_proc.stdout + node_proc.stderr).strip()}"
                )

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
                violations.append(
                    f"tsc --strict check failed:\n{(tsc_proc.stdout + tsc_proc.stderr).strip()}"
                )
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
        repo_root / "scripts" / "doc_coverage_audit.py",
        repo_root / "scripts" / "freestanding_c_sysroot.py",
        repo_root / "scripts" / "coblang_gdb.py",
        repo_root / "scripts" / "coblang_lldb.py",
        repo_root / "scripts" / "fetch_upstream_tests.py",
        repo_root / "scripts" / "update-readme-shields.py",
        repo_root / "scripts" / "wasm_guest_coverage.py",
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


def execute_python_self_test_harness(py_files: Sequence[pathlib.Path]) -> None:
    """Imports each Python file in `py_files` and executes its `__main__` `--self-test` entry point in-process.

    Args:
        py_files: Ordered sequence of `.py` file paths to import and execute.

    Raises:
        RuntimeError: If module specification loading fails or `--self-test` exits non-zero.
    """
    for idx, raw_path in enumerate(py_files):
        target = raw_path.resolve()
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
                raise RuntimeError(
                    f"Python self-test `{target}` exited with status {exc.code}"
                ) from exc
        finally:
            sys.argv = saved_argv


def verify_python_branch_coverage(repo_root: pathlib.Path) -> list[str]:
    """Enforces 100.00% statement, function, and branch coverage across all repository `.py` files.

    Args:
        repo_root: Repository root directory.

    Returns:
        List of Python coverage violations (`[]` when every `.py` file is at 100.00%).
    """
    py_files = discover_repository_python_files(repo_root)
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
        return [
            "python3 -m coverage is not installed (required for 100% Python branch coverage gate)"
        ]

    with tempfile.TemporaryDirectory(prefix="coblang_pycov_") as tmp_str:
        tmp_dir = pathlib.Path(tmp_str)
        data_file = tmp_dir / ".coverage"
        json_file = tmp_dir / "pycov.json"
        file_args = [str(p.resolve()) for p in py_files]
        run_proc = subprocess.run(
            [
                sys.executable,
                "-m",
                "coverage",
                "run",
                f"--data-file={data_file}",
                "--branch",
                str(pathlib.Path(__file__).resolve()),
                "--pycov-driver",
                *file_args,
            ],
            cwd=repo_root,
            capture_output=True,
            text=True,
            check=False,
        )
        if run_proc.returncode != 0:
            return [
                f"Python coverage run failed:\n{(run_proc.stdout + run_proc.stderr).strip()}"
            ]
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
            return [
                f"Python coverage json export failed:\n{(json_proc.stdout + json_proc.stderr).strip()}"
            ]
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
        if cov_stmts != stmts or cov_branches != branches:
            miss_l = entry.get("missing_lines", [])
            miss_b = entry.get("missing_branches", [])
            violations.append(
                f"Python branch coverage below 100% in {rel}: "
                f"lines {cov_stmts}/{stmts} (missing {miss_l}), "
                f"branches {cov_branches}/{branches} (missing {miss_b})"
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
                "--include-build-script",
                "--ignore-filename-regex",
                r"(/|\\)rustlib(/|\\)src(/|\\)rust(/|\\)library(/|\\)",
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
    for metric in ("functions", "lines", "branches", "regions"):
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
    verify_c_ffi_llvm_cov_harness(repo_root, cov_env)
    verify_wasm_guest_coverage_if_available(repo_root, cov_env)


def verify_wasm_guest_coverage_if_available(
    repo_root: pathlib.Path,
    env: dict[str, str],
    *,
    is_windows: bool = os.name == "nt",
) -> None:
    """Executes `scripts/wasm_guest_coverage.py` when `wasmtime` and the runner script are present.

    Args:
        repo_root: Repository root directory.
        env: Subprocess environment dictionary.
        is_windows: Whether `.exe` executable suffixes apply when probing `.wasm-cache`.
    """
    wasm_script = repo_root / "scripts" / "wasm_guest_coverage.py"
    if not wasm_script.is_file():
        return
    wt_ext = ".exe" if is_windows else ""
    cached_wt = repo_root / ".wasm-cache" / "wasmtime" / "bin" / f"wasmtime{wt_ext}"
    if (
        not cached_wt.is_file()
        and shutil.which("wasmtime", path=env.get("PATH")) is None
    ):
        return
    run_checked_step([sys.executable, str(wasm_script)], repo_root, env)


def _resolve_clang_llvm_cov_tools(
    env: dict[str, str], *, is_windows: bool = os.name == "nt"
) -> tuple[str, str, str]:
    """Locates a matching `(clang, llvm-profdata, llvm-cov)` tool triple for C FFI coverage.

    Args:
        env: Subprocess environment dictionary containing optional `MLIR_SYS_*_PREFIX` variables.
        is_windows: Whether `.exe` executable suffixes should be probed.

    Returns:
        Tuple of `(clang_bin, llvm_profdata_bin, llvm_cov_bin)` executable paths.

    Raises:
        RuntimeError: If a complete `(clang, llvm-profdata, llvm-cov)` tool triple cannot be found.
    """
    ext = ".exe" if is_windows else ""
    env_prefixes = [
        env.get(key, "").strip()
        for key in (
            "MLIR_SYS_230_PREFIX",
            "MLIR_SYS_200_PREFIX",
            "LLVM_SYS_231_PREFIX",
            "LLVM_SYS_201_PREFIX",
        )
    ]
    static_prefixes = (
        "/opt/homebrew/opt/llvm@23",
        "/opt/homebrew/opt/llvm",
        "/opt/homebrew/opt/llvm@20",
        "/usr/local/opt/llvm@23",
        "/usr/local/opt/llvm",
        "/usr/local/opt/llvm@20",
        "/usr/lib/llvm-23",
        "/usr/lib/llvm-20",
        "C:/llvm-mlir-23",
        "C:/llvm-mlir-23-x64",
        "C:/llvm-mlir-23-arm64",
        "C:/llvm-mlir-20",
        "C:/llvm-mlir-20-x64",
        "C:/llvm-mlir-20-arm64",
        "C:/Program Files/LLVM",
    )
    for raw_prefix in [*env_prefixes, *static_prefixes]:
        if not raw_prefix:
            continue
        bin_dir = pathlib.Path(raw_prefix) / "bin"
        clang_p = bin_dir / f"clang{ext}"
        prof_p = bin_dir / f"llvm-profdata{ext}"
        cov_p = bin_dir / f"llvm-cov{ext}"
        if clang_p.is_file() and prof_p.is_file() and cov_p.is_file():
            return str(clang_p), str(prof_p), str(cov_p)

    path_arg = env.get("PATH")
    clang_w = shutil.which("clang", path=path_arg)
    prof_w = shutil.which("llvm-profdata", path=path_arg)
    cov_w = shutil.which("llvm-cov", path=path_arg)
    if clang_w and prof_w and cov_w:
        return clang_w, prof_w, cov_w
    raise RuntimeError(
        "C FFI coverage gate requires `clang`, `llvm-profdata`, and `llvm-cov`"
    )


def verify_c_ffi_llvm_cov_harness(
    repo_root: pathlib.Path,
    env: dict[str, str],
    *,
    is_windows: bool = os.name == "nt",
) -> None:
    """Compiles and runs the C17 FFI `llvm-cov` harness verifying 100% of `libcob.h` and `sigterm_shim_core.c`.

    Args:
        repo_root: Repository root directory.
        env: Subprocess environment dictionary.
        is_windows: Whether Windows executable suffixes and compiler flags are active.

    Raises:
        RuntimeError: If compilation, execution, profile merge, or 100% fn/line/branch verification fails.
    """
    harness_src = (
        repo_root / "tests" / "c_ffi_coverage" / "src" / "c_ffi_coverage_harness.c"
    )
    if not harness_src.is_file():
        raise RuntimeError(f"missing C FFI coverage harness: {harness_src}")

    clang_bin, profdata_bin, cov_bin = _resolve_clang_llvm_cov_tools(
        env, is_windows=is_windows
    )
    with tempfile.TemporaryDirectory(prefix="coblang_c_ffi_cov_") as tmp_str:
        tmp_dir = pathlib.Path(tmp_str)
        exe_path = tmp_dir / ("c_ffi_harness.exe" if is_windows else "c_ffi_harness")
        profraw_path = tmp_dir / "c_ffi_harness.profraw"
        profdata_path = tmp_dir / "c_ffi_harness.profdata"

        compile_cmd = [
            clang_bin,
            "-std=c17",
            "-Wall",
            "-Wextra",
            "-Wpedantic",
            "-Wconversion",
            "-Wstrict-prototypes",
            "-Werror",
            "-O0",
            "-fprofile-instr-generate",
            "-fcoverage-mapping",
            "-I",
            str(repo_root / "crates" / "coblang-rt-abi" / "include"),
            "-I",
            str(repo_root / "tools" / "scaffold-driver" / "src"),
            str(harness_src),
            "-o",
            str(exe_path),
        ]
        if is_windows:
            compile_cmd.insert(1, "-D_CRT_SECURE_NO_WARNINGS")

        run_checked_step(compile_cmd, repo_root, env)
        run_env = {**env, "LLVM_PROFILE_FILE": str(profraw_path)}
        run_checked_step([str(exe_path)], repo_root, run_env)
        run_checked_step(
            [
                profdata_bin,
                "merge",
                "-sparse",
                str(profraw_path),
                "-o",
                str(profdata_path),
            ],
            repo_root,
            env,
        )
        cov_proc = subprocess.run(
            [
                cov_bin,
                "export",
                "--summary-only",
                str(exe_path),
                f"-instr-profile={profdata_path}",
            ],
            cwd=repo_root,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if cov_proc.returncode != 0:
            raise RuntimeError(
                f"C FFI llvm-cov export failed: {cov_proc.stderr.strip()}"
            )
        payload = json.loads(cov_proc.stdout)

    files = payload["data"][0].get("files", [])
    required_suffixes = (
        "crates/coblang-rt-abi/include/libcob.h",
        "tools/scaffold-driver/src/sigterm_shim_core.c",
    )
    failures: list[str] = []
    for suffix in required_suffixes:
        matched = next(
            (
                entry
                for entry in files
                if str(entry.get("filename", "")).replace("\\", "/").endswith(suffix)
            ),
            None,
        )
        if matched is None:
            failures.append(f"missing `{suffix}` in C FFI llvm-cov report")
            continue
        summary = matched["summary"]
        for metric in ("functions", "lines", "branches", "regions"):
            count = int(summary[metric]["count"])
            covered = int(summary[metric]["covered"])
            if count == 0 or covered != count:
                failures.append(f"{suffix} {metric} {covered}/{count}")
    if failures:
        raise RuntimeError(f"C FFI coverage below 100%: {', '.join(failures)}")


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


class CheckQualitySelfTest(unittest.TestCase):
    """Deterministic branch-complete unit test suite for `check_quality.py`."""

    def _create_compliant_workspace(self, root: pathlib.Path) -> None:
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
        (root / "crates" / "coblang-rt-abi" / "src" / "lib.rs").write_text(
            "//! Runtime ABI.\n", encoding="utf-8"
        )
        exp = root / "tests" / "expectations"
        exp.mkdir(parents=True, exist_ok=True)
        (exp / "baseline.toml").write_text(
            "# comment\n\ncanary/hello\tPASS\n", encoding="utf-8"
        )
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
        (root / ".github" / "workflows" / "ci.yml").write_text(
            "name: CI\n", encoding="utf-8"
        )
        (root / ".pre-commit-config.yaml").write_text("repos: []\n", encoding="utf-8")

    def test_env_msvc_llvm_disk_and_file_locks(self) -> None:
        """Covers `prioritize_windows_msvc_path`, `configure_quality_env`, `_prefix_matches_llvm_major`, disk fallbacks, and locks."""
        noop = {"PATH": "/bin"}
        prioritize_windows_msvc_path(noop, sep=":", is_windows=False)
        self.assertEqual(noop["PATH"], "/bin")

        no_vc = {"PATH": r"C:\Program Files\Git\usr\bin;C:\Windows\System32"}
        prioritize_windows_msvc_path(no_vc, sep=";", is_windows=True)
        self.assertTrue(no_vc["PATH"].startswith(r"C:\Windows\System32"))

        win_env = {
            "PATH": r"C:\Program Files\Git\usr\bin;;C:\Windows\system32",
            "VCToolsInstallDir": r"C:\VS\VC\Tools\MSVC\14.52\\",
            "VSCMD_ARG_HOST_ARCH": "",
            "VSCMD_ARG_TGT_ARCH": "",
        }
        prioritize_windows_msvc_path(win_env, sep=";", is_windows=True)
        self.assertTrue(win_env["PATH"].split(";")[0].endswith(r"Hostx64\x64"))
        # Second call exercises `synthesized in norm_existing` False branch
        prioritize_windows_msvc_path(win_env, sep=";", is_windows=True)

        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            # POSIX + simulated Win32 `msvcrt` file locking (empty & non-empty lockfile)
            lf = tmp / "sub" / "test.lock"
            with cross_platform_file_lock(lf):
                self.assertTrue(lf.is_file())
            win_lf = tmp / "win.lock"
            fake_msvcrt = types.ModuleType("msvcrt")
            fake_msvcrt.LK_LOCK = 1  # type: ignore[attr-defined]
            fake_msvcrt.LK_UNLCK = 0  # type: ignore[attr-defined]
            fake_msvcrt.locking = mock.MagicMock()  # type: ignore[attr-defined]
            with (
                mock.patch.object(sys, "platform", "win32"),
                mock.patch.dict(sys.modules, {"msvcrt": fake_msvcrt}),
            ):
                with cross_platform_file_lock(win_lf):
                    self.assertEqual(win_lf.read_bytes(), b"L")
                with cross_platform_file_lock(win_lf):
                    self.assertEqual(win_lf.read_bytes(), b"L")
            posix_lf = tmp / "posix.lock"
            fake_fcntl = types.ModuleType("fcntl")
            fake_fcntl.LOCK_EX = 2  # type: ignore[attr-defined]
            fake_fcntl.LOCK_UN = 8  # type: ignore[attr-defined]
            fake_fcntl.flock = mock.MagicMock()  # type: ignore[attr-defined]
            with (
                mock.patch.object(sys, "platform", "linux"),
                mock.patch.dict(sys.modules, {"fcntl": fake_fcntl}),
                cross_platform_file_lock(posix_lf),
            ):
                self.assertTrue(posix_lf.is_file())

            # `_prefix_matches_llvm_major` branches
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

            # `_configure_target_disk_fallbacks` all branches
            e_preset = {"CARGO_TARGET_DIR": "/already"}
            _configure_target_disk_fallbacks(tmp, e_preset)
            for meta_cp in (
                subprocess.CompletedProcess(["c"], 1, "", ""),
                subprocess.CompletedProcess(["c"], 0, "not-json", ""),
                subprocess.CompletedProcess(["c"], 0, "{}", ""),
                subprocess.CompletedProcess(
                    ["c"], 0, json.dumps({"target_directory": str(tmp / "a" / "b")}), ""
                ),
            ):
                with mock.patch("subprocess.run", return_value=meta_cp):
                    _configure_target_disk_fallbacks(tmp, {})

            tgt_dir = tmp / "tgt"
            tgt_dir.mkdir()
            ok_meta = subprocess.CompletedProcess(
                ["c"], 0, json.dumps({"target_directory": str(tgt_dir)}), ""
            )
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

            # Mid disk space (5 GiB) and ample `/tmp` space branches
            mid_free = 5 * 1024 * 1024 * 1024
            with (
                mock.patch("subprocess.run", return_value=ok_meta),
                mock.patch(
                    "shutil.disk_usage",
                    return_value=du_type(mid_free, 0, mid_free),
                ),
            ):
                _configure_target_disk_fallbacks(tmp, {}, is_windows=False)
            with (
                mock.patch("subprocess.run", return_value=ok_meta),
                mock.patch(
                    "shutil.disk_usage",
                    return_value=du_type(big_free, 0, big_free),
                ),
            ):
                _configure_target_disk_fallbacks(
                    tmp, {"TMPDIR": str(small_tmp)}, is_windows=False
                )

            # `configure_quality_env` across LLVM 20, LLVM 23, fallback 23, and `os.name == "nt"`
            fake_home = tmp / "home"
            (fake_home / ".cargo" / "bin").mkdir(parents=True)
            (fake_home / ".rustup").mkdir(parents=True)
            fake_brew = tmp / "brew_lib"
            fake_brew.mkdir(parents=True)
            missing_brew = tmp / "missing_brew"
            with (
                mock.patch.object(pathlib.Path, "home", return_value=fake_home),
                mock.patch(f"{__name__}._configure_target_disk_fallbacks"),
            ):
                # 1. `want_ver = "23"` matching cand_23 + POSIX `brew_libs` prepend
                with (
                    mock.patch.dict(
                        os.environ,
                        {"COBLANG_LLVM_VERSION": "23", "PATH": "/bin"},
                        clear=True,
                    ),
                    mock.patch(
                        f"{__name__}._prefix_matches_llvm_major", return_value=True
                    ),
                ):
                    env23 = configure_quality_env(
                        tmp,
                        is_windows=False,
                        brew_libs=(str(fake_brew), str(missing_brew)),
                    )
                    self.assertIn("LLVM_SYS_231_PREFIX", env23)
                    self.assertEqual(env23["LIBRARY_PATH"], str(fake_brew))
                # 2. `want_ver = "23"` matching nothing + `is_windows=True` + cargo_bin already on PATH + RUSTUP_HOME set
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
                        f"{__name__}._prefix_matches_llvm_major", return_value=False
                    ),
                ):
                    env23_none = configure_quality_env(tmp, is_windows=True)
                    self.assertNotIn("MLIR_SYS_230_PREFIX", env23_none)
                # 3. `MLIR_SYS_230_PREFIX` already set
                with mock.patch.dict(
                    os.environ, {"MLIR_SYS_230_PREFIX": "/llvm23"}, clear=True
                ):
                    self.assertEqual(
                        configure_quality_env(
                            tmp, is_windows=False, brew_libs=(str(fake_brew),)
                        )["LLVM_SYS_231_PREFIX"],
                        "/llvm23",
                    )
                # 4. Default LLVM 20 match
                with (
                    mock.patch.dict(os.environ, {}, clear=True),
                    mock.patch(
                        f"{__name__}._prefix_matches_llvm_major",
                        side_effect=lambda _p, maj: maj == "20",
                    ),
                ):
                    self.assertIn(
                        "LLVM_SYS_201_PREFIX",
                        configure_quality_env(
                            tmp, is_windows=False, brew_libs=(str(fake_brew),)
                        ),
                    )
                # 5. Default fallback to LLVM 23 when LLVM 20 absent + empty `brew_libs` (`if lib_parts:` False)
                with (
                    mock.patch.dict(os.environ, {}, clear=True),
                    mock.patch(
                        f"{__name__}._prefix_matches_llvm_major",
                        side_effect=lambda _p, maj: maj == "23",
                    ),
                ):
                    env23_fb = configure_quality_env(
                        tmp, is_windows=False, brew_libs=()
                    )
                    self.assertIn("LLVM_SYS_231_PREFIX", env23_fb)
                    self.assertNotIn("LIBRARY_PATH", env23_fb)
                # 6. `want_ver = ""` and `"20"` when neither LLVM 20 nor 23 exists
                with (
                    mock.patch.dict(os.environ, {}, clear=True),
                    mock.patch(
                        f"{__name__}._prefix_matches_llvm_major", return_value=False
                    ),
                ):
                    self.assertNotIn(
                        "MLIR_SYS_230_PREFIX",
                        configure_quality_env(tmp, is_windows=False, brew_libs=()),
                    )
                with (
                    mock.patch.dict(
                        os.environ, {"COBLANG_LLVM_VERSION": "20"}, clear=True
                    ),
                    mock.patch(
                        f"{__name__}._prefix_matches_llvm_major", return_value=False
                    ),
                ):
                    self.assertNotIn(
                        "MLIR_SYS_230_PREFIX",
                        configure_quality_env(tmp, is_windows=False, brew_libs=()),
                    )
                with mock.patch.dict(
                    os.environ,
                    {
                        "MLIR_SYS_200_PREFIX": "/l20",
                        "LIBRARY_PATH": str(fake_brew),
                    },
                    clear=True,
                ):
                    self.assertEqual(
                        configure_quality_env(
                            tmp, is_windows=False, brew_libs=(str(fake_brew),)
                        )["LLVM_SYS_201_PREFIX"],
                        "/l20",
                    )

    def test_rust_scanner_lint_parity_and_scoreboards(self) -> None:
        """Covers `_strip_rust_comments_and_strings`, `scan_rust_error_policy_violations`, and scoreboards."""
        sample_rs = (
            "// Result<u32, String> ignored\n"
            "/* outer /* nested\n */ Result<u8, String> */\n"
            'const A: &str = "esc\\\nline\n\\"Box<dyn Error>";\n'
            'const B: &str = r#"raw\nResult<u8, String>"#;\n'
            "fn r#type() -> Result<\n    Result<u8, u8>,\n    std::string::String\n> { todo!() }\n"
            "fn ok_fn() -> Result<u8, CoblangError> { todo!() }\n"
            "type NoComma = Result<u8>;\n"
            "fn bad_box() -> Box<dyn Error> { todo!() }\n"
            "struct E;\nimpl Error for E {}\n"
        )
        hits = scan_rust_error_policy_violations(sample_rs, "crates/x/src/lib.rs")
        self.assertEqual(len(hits), 3)
        self.assertEqual(
            scan_rust_error_policy_violations(
                "impl std::error::Error for CoblangError {}\n", "src/error.rs"
            ),
            [],
        )
        # Unclosed raw string, regular string, block comment, and generic `<` at EOF
        _ = scan_rust_error_policy_violations('r#"unclosed', "a.rs")
        _ = scan_rust_error_policy_violations('"unclosed', "b.rs")
        _ = scan_rust_error_policy_violations("/* unclosed", "c.rs")
        _ = scan_rust_error_policy_violations("type T = Result<u8, ", "d.rs")
        _ = scan_rust_error_policy_violations("let r = 1; // eof", "e.rs")

        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            self.assertEqual(
                len(verify_native_scoreboard_parity(tmp)),
                1,
            )
            self._create_compliant_workspace(tmp)
            exp = tmp / "tests" / "expectations"
            (exp / "SCOREBOARD_WASM.json").write_text("{bad json", encoding="utf-8")
            (exp / "SCOREBOARD_WASM.md").write_text("bad md", encoding="utf-8")
            self.assertTrue(
                any("Malformed JSON" in v for v in verify_native_scoreboard_parity(tmp))
            )
            (exp / "SCOREBOARD_WASM.json").write_text(
                json.dumps({"total": {"total": 99}}), encoding="utf-8"
            )
            sb_errs = verify_native_scoreboard_parity(tmp)
            self.assertEqual(len(sb_errs), 2)
            (exp / "SCOREBOARD_WASM.md").unlink()
            self.assertTrue(
                any(
                    "Missing expectation scoreboard" in v
                    for v in verify_native_scoreboard_parity(tmp)
                )
            )
            (exp / "SCOREBOARD_WASM.json").unlink()
            (exp / "baseline-wasm.toml").write_text(
                "canary/hello\tPASS\n", encoding="utf-8"
            )
            self.assertEqual(verify_native_scoreboard_parity(tmp), [])
            (exp / "baseline-wasm.toml").write_text(
                "t1\tXFAIL\nbad_line\n", encoding="utf-8"
            )
            b_errs = verify_native_scoreboard_parity(tmp)
            self.assertTrue(any("Non-PASS" in v for v in b_errs))
            self.assertTrue(any("count mismatch" in v for v in b_errs))

    def test_workspace_policies_python_docs_lints_and_pycov(self) -> None:
        """Covers Gate 5 policy detectors, Python AST docstring auditor, linters, and Python branch coverage."""
        with tempfile.TemporaryDirectory() as tmp_str:
            ok_ws = pathlib.Path(tmp_str) / "ok"
            self._create_compliant_workspace(ok_ws)
            with (
                mock.patch(
                    f"{__name__}.verify_python_and_shell_lints", return_value=[]
                ),
                mock.patch(f"{__name__}.verify_python_self_tests", return_value=[]),
                mock.patch(
                    f"{__name__}.verify_python_branch_coverage", return_value=[]
                ),
            ):
                self.assertEqual(verify_workspace_and_cleanroom_policies(ok_ws), [])

            # Now mutate `bad_ws` to trigger every policy & docstring violation branch
            bad_ws = pathlib.Path(tmp_str) / "bad"
            self._create_compliant_workspace(bad_ws)
            (bad_ws / ".pre-commit-config.yaml").unlink()
            (bad_ws / "Cargo.toml").write_text(
                '[package]\nname = "root"\nanyhow = "1.0"\n'
                '[workspace.lints.rust]\nunsafe_code = "forbid"\n',
                encoding="utf-8",
            )
            (bad_ws / "crates" / "demo" / "Cargo.toml").write_text(
                '[package]\nname = "demo"\n', encoding="utf-8"
            )
            (bad_ws / "crates" / "coblang-rt-abi" / "Cargo.toml").write_text(
                'not_kv_line\n[lints.rust]\nextra_lint = "deny"\n', encoding="utf-8"
            )
            (bad_ws / "crates" / "demo" / "src" / "lib.rs").write_text(
                '//! Demo.\nconst S: &str = include_str!("../../ported/x");\n',
                encoding="utf-8",
            )
            git_push_cmd = "git " + "push origin main\n" + "mi" + "se install node\n"
            (bad_ws / ".github" / "workflows" / "ci.yml").write_text(
                git_push_cmd, encoding="utf-8"
            )
            (bad_ws / "scripts" / "undoc.py").write_text(
                "class UndocCls:\n    pass\n\n"
                "class DocCls:\n    '''Doc.'''\n"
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
            (bad_ws / "scripts" / ".venv").mkdir()
            (bad_ws / "scripts" / ".venv" / "ign.py").write_text(
                "x=1\n", encoding="utf-8"
            )
            (bad_ws / "scripts" / "dir.py").mkdir()
            with (
                mock.patch(
                    f"{__name__}.verify_python_and_shell_lints", return_value=[]
                ),
                mock.patch(f"{__name__}.verify_python_self_tests", return_value=[]),
                mock.patch(
                    f"{__name__}.verify_python_branch_coverage", return_value=[]
                ),
            ):
                bad_v = verify_workspace_and_cleanroom_policies(bad_ws)
                self.assertGreaterEqual(len(bad_v), 10)

            # `verify_python_and_shell_lints` branches (empty, tools missing, tools passing, tools failing)
            empty_ws = pathlib.Path(tmp_str) / "empty"
            empty_ws.mkdir()
            self.assertEqual(verify_python_and_shell_lints(empty_ws), [])
            self.assertEqual(verify_python_branch_coverage(empty_ws), [])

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

            def _lint_fail_side_effect(
                cmd: list[str], **_kw: object
            ) -> subprocess.CompletedProcess[str]:
                """Returns `0` for `--version` probes and `1` for actual lint runs.

                Args:
                    cmd: Command argv list.
                    **_kw: Ignored keyword args.

                Returns:
                    Simulated `CompletedProcess[str]`.
                """
                rc = 0 if "--version" in cmd else 1
                return subprocess.CompletedProcess(cmd, rc, "lint out", "lint err")

            with (
                mock.patch("subprocess.run", side_effect=_lint_fail_side_effect),
                mock.patch("shutil.which", return_value="/bin/shellcheck"),
            ):
                self.assertEqual(len(verify_python_and_shell_lints(ok_ws)), 3)

            # `verify_python_self_tests` branches
            (ok_ws / "scripts" / "build_pgo.py").write_text("", encoding="utf-8")
            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["x"], 0, "", ""),
            ):
                self.assertEqual(verify_python_self_tests(ok_ws), [])
            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["x"], 1, "", "boom"),
            ):
                self.assertEqual(len(verify_python_self_tests(ok_ws)), 1)
            (ok_ws / "scripts" / "build_pgo.py").unlink()

            # `execute_python_self_test_harness` & `verify_python_branch_coverage` branches
            tiny_ok = pathlib.Path(tmp_str) / "tiny_ok.py"
            tiny_ok.write_text(
                "import sys\nif __name__ == '__main__':\n    sys.exit(0)\n",
                encoding="utf-8",
            )
            tiny_ok2 = pathlib.Path(tmp_str) / "tiny_ok2.py"
            tiny_ok2.write_text("X = 1\n", encoding="utf-8")
            execute_python_self_test_harness([tiny_ok, tiny_ok2])

            tiny_bad = pathlib.Path(tmp_str) / "tiny_bad.py"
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
                execute_python_self_test_harness([tiny_ok])

            # `verify_python_branch_coverage` subprocess failure & JSON evaluation branches
            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["c"], 1, "", ""),
            ):
                self.assertEqual(len(verify_python_branch_coverage(ok_ws)), 1)
            with mock.patch(
                "subprocess.run",
                side_effect=[
                    subprocess.CompletedProcess(["c"], 0, "7.0", ""),
                    subprocess.CompletedProcess(["c"], 1, "", "run fail"),
                ],
            ):
                self.assertEqual(len(verify_python_branch_coverage(ok_ws)), 1)
            with mock.patch(
                "subprocess.run",
                side_effect=[
                    subprocess.CompletedProcess(["c"], 0, "7.0", ""),
                    subprocess.CompletedProcess(["c"], 0, "", ""),
                    subprocess.CompletedProcess(["c"], 1, "", "json fail"),
                ],
            ):
                self.assertEqual(len(verify_python_branch_coverage(ok_ws)), 1)

            helper_resolved = str((ok_ws / "scripts" / "helper.py").resolve())

            def _make_cov_mock(files_dict: dict[str, object]) -> object:
                """Creates a `subprocess.run` mock writing `files_dict` on `coverage json`.

                Args:
                    files_dict: Synthetic `files` mapping written into `pycov.json`.

                Returns:
                    Callable `subprocess.run` side effect.
                """

                def _side_effect(
                    cmd: list[str], **_kw: object
                ) -> subprocess.CompletedProcess[str]:
                    """Handles `coverage --version`, `coverage run`, and `coverage json`.

                    Args:
                        cmd: Command argv list.
                        **_kw: Ignored keyword args.

                    Returns:
                        Simulated `CompletedProcess[str]`.
                    """
                    if "-o" in cmd:
                        out_f = pathlib.Path(cmd[cmd.index("-o") + 1])
                        out_f.write_text(
                            json.dumps({"files": files_dict}), encoding="utf-8"
                        )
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
                self.assertEqual(verify_python_branch_coverage(ok_ws), [])

            with mock.patch("subprocess.run", side_effect=_make_cov_mock({})):
                self.assertTrue(
                    any(
                        "missing report entry" in v
                        for v in verify_python_branch_coverage(ok_ws)
                    )
                )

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
                            "missing_lines": [5],
                            "missing_branches": [[3, 5]],
                        }
                    }
                ),
            ):
                self.assertTrue(
                    any("below 100%" in v for v in verify_python_branch_coverage(ok_ws))
                )

    def test_llvm_cov_gate_checked_step_and_main_cli(self) -> None:
        """Covers `resolve_llvm_cov_dir`, `run_coverage_gate`, `run_checked_step`, and `main`."""
        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            self._create_compliant_workspace(tmp)

            c1 = resolve_llvm_cov_dir(
                tmp, {"CARGO_LLVM_COV_TARGET_DIR": str(tmp / "c1")}
            )
            self.assertTrue((c1 / "CACHEDIR.TAG").is_file())
            c2 = resolve_llvm_cov_dir(tmp, {"CARGO_TARGET_DIR": str(tmp / "t2")})
            self.assertEqual(c2, tmp / "t2" / "llvm-cov-coblang")

            with (
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["c"], 1, "", "err"),
                ),
                self.assertRaises(RuntimeError),
            ):
                resolve_llvm_cov_dir(tmp, {})

            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(
                    ["c"],
                    0,
                    json.dumps({"target_directory": str(tmp / "t3")}),
                    "",
                ),
            ):
                c3 = resolve_llvm_cov_dir(tmp, {})
                self.assertEqual(c3, tmp / "t3" / "llvm-cov-coblang")

            # `run_coverage_gate`: stale dir + stale file + unlink OSError + 100% pass + <100% fail
            cov_dir = tmp / "cov_run"
            (cov_dir / "debug" / "build" / "coblang-stale").mkdir(parents=True)
            (cov_dir / "debug").mkdir(parents=True, exist_ok=True)
            (cov_dir / "debug" / "coblang_old").write_bytes(b"X")

            def _cov_gate_run(
                full_100: bool,
            ) -> object:
                """Creates a `subprocess.run` mock writing an `llvm-cov` summary JSON.

                Args:
                    full_100: `True` to emit 100% totals, `False` to emit an uncovered branch.

                Returns:
                    Callable `subprocess.run` side effect.
                """

                def _runner(
                    cmd: list[str], **_kw: object
                ) -> subprocess.CompletedProcess[str]:
                    """Writes `llvm-cov-summary.json` when `--output-path` is present.

                    Args:
                        cmd: Command argv list.
                        **_kw: Ignored keyword args.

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
                                            "summary": {
                                                "branches": {"count": 5, "covered": 5}
                                            },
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
                mock.patch(f"{__name__}.verify_c_ffi_llvm_cov_harness"),
                mock.patch(f"{__name__}.verify_wasm_guest_coverage_if_available"),
            ):
                run_coverage_gate(tmp, {"CARGO_LLVM_COV_TARGET_DIR": str(cov_dir)})

            # `verify_wasm_guest_coverage_if_available`: script absent, wasmtime absent, cached wasmtime hit
            verify_wasm_guest_coverage_if_available(tmp, {})
            wasm_cov_py = tmp / "scripts" / "wasm_guest_coverage.py"
            wasm_cov_py.write_text("# stub\n", encoding="utf-8")
            with mock.patch("shutil.which", return_value=None):
                verify_wasm_guest_coverage_if_available(
                    tmp, {"PATH": ""}, is_windows=False
                )
            cached_wt = tmp / ".wasm-cache" / "wasmtime" / "bin" / "wasmtime"
            cached_wt.parent.mkdir(parents=True)
            cached_wt.write_text("", encoding="utf-8")
            with mock.patch(f"{__name__}.run_checked_step") as mock_step:
                verify_wasm_guest_coverage_if_available(tmp, {}, is_windows=False)
                mock_step.assert_called_once()
            wasm_cov_py.unlink()

            (cov_dir / "debug" / "coblang_err").write_bytes(b"X")
            with (
                mock.patch("subprocess.run", side_effect=_cov_gate_run(False)),
                mock.patch.object(pathlib.Path, "unlink", side_effect=OSError("busy")),
                self.assertRaises(RuntimeError),
            ):
                run_coverage_gate(tmp, {"CARGO_LLVM_COV_TARGET_DIR": str(cov_dir)})

            # `run_checked_step`
            with mock.patch(
                "subprocess.run",
                return_value=subprocess.CompletedProcess(["ok"], 0, "", ""),
            ):
                run_checked_step(["ok"], tmp, {})
            with (
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["bad"], 2, "", ""),
                ),
                self.assertRaises(RuntimeError),
            ):
                run_checked_step(["bad"], tmp, {})

            # `main()` CLI modes (`--pycov-driver`, `--policy-only`, full 7-gate pass & failures)
            tiny_py = tmp / "driver_ok.py"
            tiny_py.write_text("X = 1\n", encoding="utf-8")
            self.assertEqual(main(["--pycov-driver", str(tiny_py)]), 0)
            bad_py = tmp / "driver_bad.py"
            bad_py.write_text(
                "import sys\nif __name__ == '__main__':\n    sys.exit(3)\n",
                encoding="utf-8",
            )
            self.assertEqual(main(["--pycov-driver", str(bad_py)]), 1)

            with mock.patch(
                f"{__name__}.verify_workspace_and_cleanroom_policies", return_value=[]
            ):
                self.assertEqual(main(["--policy-only", "--repo-root", str(tmp)]), 0)
            with mock.patch(
                f"{__name__}.verify_workspace_and_cleanroom_policies",
                return_value=["policy bad"],
            ):
                self.assertEqual(main(["--policy-only", "--repo-root", str(tmp)]), 1)

            with (
                mock.patch(f"{__name__}.configure_quality_env", return_value={}),
                mock.patch(f"{__name__}.run_checked_step"),
                mock.patch(
                    f"{__name__}.verify_workspace_and_cleanroom_policies",
                    return_value=[],
                ),
                mock.patch(f"{__name__}.run_coverage_gate"),
            ):
                self.assertEqual(main(["--repo-root", str(tmp), "--jobs", "2"]), 0)

            with (
                mock.patch(f"{__name__}.configure_quality_env", return_value={}),
                mock.patch(f"{__name__}.run_checked_step"),
                mock.patch(
                    f"{__name__}.verify_workspace_and_cleanroom_policies",
                    return_value=["gate5 fail"],
                ),
            ):
                self.assertEqual(main(["--repo-root", str(tmp)]), 1)

            with (
                mock.patch(f"{__name__}.configure_quality_env", return_value={}),
                mock.patch(
                    f"{__name__}.run_checked_step",
                    side_effect=RuntimeError("fmt failed"),
                ),
            ):
                self.assertEqual(main(["--repo-root", str(tmp)]), 1)

    def test_c_ffi_llvm_cov_harness_gate(self) -> None:
        """Covers `_resolve_clang_llvm_cov_tools` and `verify_c_ffi_llvm_cov_harness` across all branches."""
        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            # 1. Missing harness source file
            with self.assertRaises(RuntimeError):
                verify_c_ffi_llvm_cov_harness(tmp, {})

            harness_file = (
                tmp / "tests" / "c_ffi_coverage" / "src" / "c_ffi_coverage_harness.c"
            )
            harness_file.parent.mkdir(parents=True, exist_ok=True)
            harness_file.write_text("int main(void) { return 0; }\n", encoding="utf-8")

            # 2. `_resolve_clang_llvm_cov_tools`: prefix hit, `PATH` fallback hit, and missing failure
            fake_llvm = tmp / "llvm_win"
            (fake_llvm / "bin").mkdir(parents=True)
            for tool in ("clang.exe", "llvm-profdata.exe", "llvm-cov.exe"):
                (fake_llvm / "bin" / tool).write_text("", encoding="utf-8")
            resolved_win = _resolve_clang_llvm_cov_tools(
                {"MLIR_SYS_230_PREFIX": str(fake_llvm)}, is_windows=True
            )
            self.assertTrue(resolved_win[0].endswith("clang.exe"))

            with (
                mock.patch.object(pathlib.Path, "is_file", return_value=False),
                mock.patch(
                    "shutil.which",
                    side_effect=["/bin/clang", "/bin/llvm-profdata", "/bin/llvm-cov"],
                ),
            ):
                self.assertEqual(
                    _resolve_clang_llvm_cov_tools({"PATH": "/bin"}, is_windows=False),
                    ("/bin/clang", "/bin/llvm-profdata", "/bin/llvm-cov"),
                )
            with (
                mock.patch.object(pathlib.Path, "is_file", return_value=False),
                mock.patch("shutil.which", return_value=None),
                self.assertRaises(RuntimeError),
            ):
                _resolve_clang_llvm_cov_tools({}, is_windows=False)

            # 3. `verify_c_ffi_llvm_cov_harness`: export failure, missing file/below 100%, and 100% pass (Unix + Win)
            env_win = {"MLIR_SYS_230_PREFIX": str(fake_llvm)}
            with (
                mock.patch(f"{__name__}.run_checked_step"),
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["cov"], 1, "", "cov err"),
                ),
                self.assertRaises(RuntimeError),
            ):
                verify_c_ffi_llvm_cov_harness(tmp, env_win, is_windows=True)

            incomplete_json = json.dumps(
                {
                    "data": [
                        {
                            "files": [
                                {
                                    "filename": r"C:\ws\crates\coblang-rt-abi\include\libcob.h",
                                    "summary": {
                                        "functions": {"count": 5, "covered": 5},
                                        "lines": {"count": 46, "covered": 45},
                                        "branches": {"count": 16, "covered": 16},
                                        "regions": {"count": 39, "covered": 39},
                                    },
                                }
                            ]
                        }
                    ]
                }
            )
            with (
                mock.patch(f"{__name__}.run_checked_step"),
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(
                        ["cov"], 0, incomplete_json, ""
                    ),
                ),
                self.assertRaises(RuntimeError),
            ):
                verify_c_ffi_llvm_cov_harness(tmp, env_win, is_windows=True)

            full_json = json.dumps(
                {
                    "data": [
                        {
                            "files": [
                                {
                                    "filename": "/ws/crates/coblang-rt-abi/include/libcob.h",
                                    "summary": {
                                        "functions": {"count": 5, "covered": 5},
                                        "lines": {"count": 46, "covered": 46},
                                        "branches": {"count": 16, "covered": 16},
                                        "regions": {"count": 39, "covered": 39},
                                    },
                                },
                                {
                                    "filename": "/ws/tools/scaffold-driver/src/sigterm_shim_core.c",
                                    "summary": {
                                        "functions": {"count": 7, "covered": 7},
                                        "lines": {"count": 205, "covered": 205},
                                        "branches": {"count": 150, "covered": 150},
                                        "regions": {"count": 201, "covered": 201},
                                    },
                                },
                            ]
                        }
                    ]
                }
            )
            with (
                mock.patch(
                    f"{__name__}._resolve_clang_llvm_cov_tools",
                    return_value=("clang", "llvm-profdata", "llvm-cov"),
                ),
                mock.patch(f"{__name__}.run_checked_step"),
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["cov"], 0, full_json, ""),
                ),
            ):
                verify_c_ffi_llvm_cov_harness(tmp, {}, is_windows=False)

            # `resolve_libscript_js_tool`, `_extract_dts_template_parts`, and `verify_ts_esm_glue_quality`
            ls_root = tmp / "ls_root"
            ls_bin = ls_root / "installed" / "nodejs" / "bin"
            ls_bin.mkdir(parents=True)
            (ls_bin / "node").write_text("", encoding="utf-8")
            self.assertEqual(
                resolve_libscript_js_tool(
                    "node", {"LIBSCRIPT_ROOT_DIR": str(ls_root)}, is_windows=False
                ),
                str(ls_bin / "node"),
            )
            banned_dir = "C:\\" + "mi" + "se\\shims"
            with mock.patch("shutil.which", return_value=None) as which_mock:
                self.assertIsNone(
                    resolve_libscript_js_tool(
                        "tsc",
                        {
                            "LIBSCRIPT_ROOT_DIR": str(ls_root),
                            "PATH": f"{banned_dir};C:\\tools",
                        },
                        is_windows=True,
                    )
                )
                which_mock.assert_called_once_with("tsc", path="C:\\tools")

            # Missing files -> `[]`
            self.assertEqual(verify_ts_esm_glue_quality(tmp, {}), [])

            wasm_src_dir = tmp / "crates" / "coblang-wasm" / "src"
            wasm_src_dir.mkdir(parents=True)
            (wasm_src_dir / "js_runtime_preamble.mjs.txt").write_text(
                "export class MemoryVfs {}\n", encoding="utf-8"
            )
            (wasm_src_dir / "js_instantiate_body.mjs.txt").write_text(
                "export async function instantiateCoblangModule() {\n  const api = {\n",
                encoding="utf-8",
            )
            (tmp / "scripts").mkdir(parents=True, exist_ok=True)
            (tmp / "scripts" / "test_wasm_js_glue.mjs").write_text(
                "// test\n", encoding="utf-8"
            )
            (wasm_src_dir / "ts_bindgen.rs").write_text(
                "// malformed\n", encoding="utf-8"
            )
            self.assertEqual(len(verify_ts_esm_glue_quality(tmp, {})), 1)

            (wasm_src_dir / "ts_bindgen.rs").write_text(
                'const DTS_HEADER_TYPES: &str = r#"export interface CoblangWasmExports {\n"#;\n'
                'fn f() {\n  out.push_str(r"}\nexport interface CoblangWasmInstance {\n");\n'
                '  out.push_str(r"}\n");\n}\n',
                encoding="utf-8",
            )
            with mock.patch(f"{__name__}.resolve_libscript_js_tool", return_value=None):
                self.assertEqual(verify_ts_esm_glue_quality(tmp, {}), [])
            with (
                mock.patch(
                    f"{__name__}.resolve_libscript_js_tool",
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
                    f"{__name__}.resolve_libscript_js_tool",
                    side_effect=lambda name, _e=None: f"/bin/{name}",
                ),
                mock.patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(["x"], 1, "out", "err"),
                ),
            ):
                self.assertEqual(len(verify_ts_esm_glue_quality(tmp, {})), 2)


def run_self_test(repo_root: pathlib.Path) -> int:
    """Runs the fast branch-complete `CheckQualitySelfTest` unit suite.

    Args:
        repo_root: Repository root directory.

    Returns:
        Exit code `0` on success, `1` on failure.
    """
    assert repo_root.is_dir()
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(CheckQualitySelfTest)
    result = unittest.TextTestRunner(verbosity=0).run(suite)
    if not result.wasSuccessful():  # pragma: no cover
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
    parser.add_argument(
        "--repo-root",
        default=None,
        help="Optional repository root override.",
    )
    parser.add_argument(
        "--pycov-driver",
        nargs="+",
        default=None,
        help="Internal in-process Python coverage harness runner.",
    )
    args = parser.parse_args(argv)

    if args.pycov_driver:
        try:
            execute_python_self_test_harness(
                [pathlib.Path(p) for p in args.pycov_driver]
            )
        except RuntimeError as exc:
            print(f"check_quality.py: {exc}", file=sys.stderr)
            return 1
        return 0

    repo_root = (
        pathlib.Path(args.repo_root).resolve()
        if args.repo_root
        else pathlib.Path(__file__).resolve().parent.parent
    )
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
            "==> [7/7] Running full 2,586-test conformance suite (gcobol + gnucobol + nist85 + standards + canary) with ratchet..."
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
                "--require-all-pass",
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
