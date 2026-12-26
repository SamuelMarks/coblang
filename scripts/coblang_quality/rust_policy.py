# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Workspace Rust error-enum, lint-parity, clean-room, file-size, and scoreboard gates."""

from __future__ import annotations

import contextlib
import hashlib
import io
import json
import os
import pathlib
import re
import sys
import tokenize
from typing import TypedDict, cast

from coblang_doc_audit.rust_lexer import EXCLUDED_REPO_DIRS

# Monotonic ceiling on legacy >2,000-line Rust files during incremental Phase 2/3 modularization.
# Python (*.py) and Shell (*.sh) enforce 0 oversized files immediately; Rust ratchets down to 0.
RUST_OVERSIZED_FILE_CEILING = 0
MAX_SOURCE_FILE_LINES = 2000
WARN_SOURCE_FILE_LINES = 1500
_FFI_ALLOWED_EXPECT_LINTS = frozenset({"non_camel_case_types", "non_upper_case_globals", "non_snake_case"})


class _RustPolicyCacheEntry(TypedDict):
    """Cached error-policy and clean-room scan result for a single `.rs` file.

    Attributes:
        sha256: Hexadecimal SHA-256 digest of the `.rs` file bytes.
        violations: Policy violation strings discovered in the file.
    """

    sha256: str
    violations: list[str]


class _RatchetCacheEntry(TypedDict):
    """Cached line-count and zero-suppression scan result for a `.rs`, `.py`, or `.sh` file.

    Attributes:
        sha256: Hexadecimal SHA-256 digest of the raw file bytes.
        n_lines: Total line count (`len(text.splitlines())`).
        violations: Zero-suppression, zero-unwrap, or strong-typing violation messages.
    """

    sha256: str
    n_lines: int
    violations: list[str]


def _policy_scanner_code_digest() -> str:
    """Computes a short SHA-256 digest of `rust_policy.py` for automatic cache invalidation.

    Returns:
        16-character hex digest of `rust_policy.py`.
    """
    return hashlib.sha256(pathlib.Path(__file__).resolve().read_bytes()).hexdigest()[:16]


POLICY_CACHE_SCHEMA = f"coblang-rust-policy-v1-{_policy_scanner_code_digest()}"
RATCHET_CACHE_SCHEMA = f"coblang-ratchet-v1-{_policy_scanner_code_digest()}"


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

    Detects nested generic `Result<Vec<T>, String>`, `Result<T, &'static str>`,
    `Box<dyn Error>`, and crate-local `impl std::error::Error` outside `src/error.rs`.

    Args:
        source_text: Raw UTF-8 `.rs` source text.
        rel_label: Repository-relative POSIX path label (e.g. `"src/error.rs"`).

    Returns:
        List of error-policy violation messages (`[]` when compliant).
    """
    violations: list[str] = []
    clean = _strip_rust_comments_and_strings(source_text)
    dyn_err_re = re.compile(r"\bBox\s*<\s*dyn\s+(?:(?:std|core)\s*::\s*error\s*::\s*)?Error\b")
    for match in dyn_err_re.finditer(clean):
        line_no = clean[: match.start()].count("\n") + 1
        violations.append(
            f"Error-policy violation in {rel_label}:{line_no}: use CoblangError instead of Box<dyn Error>"
        )

    norm_rel = rel_label.replace("\\", "/")
    if norm_rel != "src/error.rs":
        impl_err_re = re.compile(r"\bimpl\b[^{;]*\b(?:(?:std|core)\s*::\s*error\s*::\s*)?Error\s+for\b")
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
            line_no = clean[: match.start()].count("\n") + 1
            if re.fullmatch(r"(?:(?:std|alloc)\s*::\s*string\s*::\s*)?String", err_ty):
                violations.append(
                    f"Error-policy violation in {rel_label}:{line_no}: use CoblangError instead of Result<T, String>"
                )
            elif re.fullmatch(r"&\s*(?:'[A-Za-z0-9_]+\s+)?str", err_ty):
                violations.append(
                    f"Error-policy violation in {rel_label}:{line_no}: use CoblangError instead of Result<T, &str>"
                )
            elif err_ty == "()":
                violations.append(
                    f"Error-policy violation in {rel_label}:{line_no}: use CoblangError instead of Result<T, ()>"
                )
    return violations


def _scan_rust_tree_cached(repo_root: pathlib.Path) -> list[str]:
    """Scans `src/`, `tools/`, and `crates/` `.rs` files using a `.git`-backed SHA-256 cache.

    Args:
        repo_root: Repository root directory.

    Returns:
        Aggregated clean-room and error-policy violation list across all `.rs` files.
    """
    git_dir = repo_root / ".git"
    cache_enabled = git_dir.is_dir() and os.environ.get("COBLANG_NO_QUALITY_CACHE") != "1"
    cache_path = git_dir / "coblang-quality-cache" / "rust-policy-v1.json" if cache_enabled else None
    entries: dict[str, _RustPolicyCacheEntry] = {}
    if cache_path is not None and cache_path.is_file():
        with contextlib.suppress(OSError, json.JSONDecodeError):
            loaded = json.loads(cache_path.read_text(encoding="utf-8"))
            if isinstance(loaded, dict) and loaded.get("schema") == POLICY_CACHE_SCHEMA:
                raw_entries = loaded.get("entries")
                if isinstance(raw_entries, dict):
                    entries = cast("dict[str, _RustPolicyCacheEntry]", dict(raw_entries))

    forbidden_embed_re = re.compile(r"include_(?:str|bytes)!\s*\([^)]*ported/")
    violations: list[str] = []
    dirty = False
    for base_name in ("src", "tools", "crates"):
        base = repo_root / base_name
        if not base.exists():
            continue
        for rs_path in sorted(base.rglob("*.rs")):
            rel_posix = rs_path.relative_to(repo_root).as_posix()
            content = rs_path.read_text(encoding="utf-8")
            digest = hashlib.sha256(content.encode("utf-8")).hexdigest()
            cached = entries.get(rel_posix)
            if cached is not None and cached.get("sha256") == digest:
                violations.extend(cached["violations"])
                continue
            file_v: list[str] = []
            if forbidden_embed_re.search(content):
                file_v.append(f"Clean-room violation in {rel_posix}: compiler/tooling embeds ported GPLv3 test data")
            file_v.extend(scan_rust_error_policy_violations(content, rel_posix))
            entries[rel_posix] = {"sha256": digest, "violations": file_v}
            dirty = True
            violations.extend(file_v)

    if cache_path is not None and dirty:
        with contextlib.suppress(OSError):
            cache_path.parent.mkdir(parents=True, exist_ok=True)
            tmp_file = cache_path.with_name(f"{cache_path.name}.{os.getpid()}.tmp")
            tmp_file.write_text(
                json.dumps({"schema": POLICY_CACHE_SCHEMA, "entries": entries}),
                encoding="utf-8",
            )
            tmp_file.replace(cache_path)
    return violations


def _parse_toml_lint_tables(cargo_toml_text: str, section_prefix: str) -> dict[str, str]:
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
            current_cat = sec_name[len(prefix_dot) :] if sec_name.startswith(prefix_dot) else None
            continue
        if current_cat is not None and "=" in clean:
            key, val = clean.split("=", 1)
            entries[f"{current_cat}.{key.strip()}"] = " ".join(val.strip().split())
    return entries


def verify_workspace_lint_parity(repo_root: pathlib.Path) -> list[str]:
    """Verifies all workspace members inherit `[workspace.lints]` or match it (for the 5 FFI crates).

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
                f"Lint-policy violation in {rel_dir}/Cargo.toml: non-FFI crate must set `[lints] workspace = true`"
            )
            continue
        crate_lints = _parse_toml_lint_tables(text, "lints")
        expected = dict(ws_lints)
        expected["rust.unsafe_code"] = '"deny"'
        if crate_lints != expected:
            missing = sorted(set(expected) - set(crate_lints))
            extra = sorted(set(crate_lints) - set(expected))
            mismatched = sorted(k for k in (set(expected) & set(crate_lints)) if crate_lints[k] != expected[k])
            violations.append(
                f"Lint-policy drift in {rel_dir}/Cargo.toml: missing={missing}, extra={extra}, mismatched={mismatched}"
            )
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
        return [f"Missing expectation scoreboard `{json_name}` or `{md_name}` in tests/expectations/"]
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
        violations.append(f"{json_name} total mismatch ({expected_total} PASS expected): {tot}")

    expected_md_row = f"| **TOTAL** | **{expected_total}** | **{expected_total}** | **0** | **0** | **0** | **0** |"
    if expected_md_row not in md_path.read_text(encoding="utf-8"):
        violations.append(f"{md_name} missing zero-XFAIL/zero-SKIP total row `{expected_md_row}`")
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
        for line_no, raw_line in enumerate(base_path.read_text(encoding="utf-8").splitlines(), 1):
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
    violations.extend(_verify_single_scoreboard_pair(exp_dir, "SCOREBOARD.json", "SCOREBOARD.md", eff_total))
    if (exp_dir / "SCOREBOARD_WASM.json").is_file() or (exp_dir / "SCOREBOARD_WASM.md").is_file():
        violations.extend(
            _verify_single_scoreboard_pair(exp_dir, "SCOREBOARD_WASM.json", "SCOREBOARD_WASM.md", eff_total)
        )
    return violations


def verify_max_file_lines(
    repo_root: pathlib.Path,
    max_lines: int = MAX_SOURCE_FILE_LINES,
    *,
    warn_lines: int = WARN_SOURCE_FILE_LINES,
    warning_sink: list[str] | None = None,
) -> list[str]:
    """Scans all tracked and untracked `*.rs`, `*.py`, and `*.sh` files against `max_lines`.

    Emits an actionable warning into `warning_sink` when a file exceeds `warn_lines` (`1,500`),
    and returns a hard failure violation when any file exceeds `max_lines` (`2,000`).

    Args:
        repo_root: Repository root directory.
        max_lines: Hard maximum permitted line count per file (`2000`).
        warn_lines: Soft warning threshold for proactive splitting (`1500`).
        warning_sink: Optional mutable list receiving actionable `> warn_lines` notices.

    Returns:
        List of hard file-size violation messages (`[]` when all files are `<= max_lines`).
    """
    violations: list[str] = []
    for ext in ("*.rs", "*.py", "*.sh"):
        for path in sorted(repo_root.rglob(ext)):
            rel_parts = path.relative_to(repo_root).parts
            if not any(part in EXCLUDED_REPO_DIRS for part in rel_parts) and path.is_file():
                rel_str = path.relative_to(repo_root).as_posix()
                n_lines = len(path.read_text(encoding="utf-8").splitlines())
                if n_lines > max_lines:
                    violations.append(
                        f"File-size violation in {rel_str}: {n_lines} lines > {max_lines} maximum "
                        f"(split into <= {warn_lines}-line submodules)"
                    )
                elif warning_sink is not None and n_lines > warn_lines:
                    warning_sink.append(
                        f"File-size warning in {rel_str}: {n_lines} lines > {warn_lines} target "
                        f"(split before {max_lines}-line hard ceiling)"
                    )
    return violations


def _scan_rust_suppression_violations(clean_src: str, rel_str: str) -> list[str]:
    """Checks comment/string-stripped Rust source for suppressions, panics/unwraps, and unit integration tests.

    Args:
        clean_src: Comment- and string-stripped `.rs` text preserving 1-based line numbers.
        rel_str: Repository-relative POSIX path of the `.rs` file.

    Returns:
        List of zero-suppression and zero-unwrap violation strings (`[]` when compliant).
    """
    violations: list[str] = []
    allow_re = re.compile(r"#\s*!?\s*\[\s*al" + r"low\s*\(")
    for match in allow_re.finditer(clean_src):
        line_no = clean_src[: match.start()].count("\n") + 1
        violations.append(f"Suppression-policy violation in {rel_str}:{line_no}: forbidden #[allow(...)] attribute")

    expect_re = re.compile(r"#\s*!?\s*\[\s*ex" + r"pect\s*\((.*?)\)\s*\]", re.DOTALL)
    is_mlir_ffi = rel_str.startswith("crates/coblang-mlir-ffi/")
    for match in expect_re.finditer(clean_src):
        line_no = clean_src[: match.start()].count("\n") + 1
        for part in match.group(1).split(","):
            token = part.strip()
            if not token or token.startswith("reason"):
                continue
            allowed = token == "unsafe_code" or (is_mlir_ffi and token in _FFI_ALLOWED_EXPECT_LINTS)
            if not allowed:
                violations.append(
                    f"Suppression-policy violation in {rel_str}:{line_no}: forbidden #[expect({token})] suppression"
                )

    unwrap_panic_re = re.compile(r"\.\s*(?:un" + r"wrap|ex" + r"pect)\s*\(|\b(?:pa" + r"nic|unreach" + r"able)\s*!")
    for match in unwrap_panic_re.finditer(clean_src):
        line_no = clean_src[: match.start()].count("\n") + 1
        violations.append(f"Zero-unwrap violation in {rel_str}:{line_no}: forbidden `{match.group(0).strip()}`")

    if re.match(r"^(?:tests|(?:crates|tools)/[^/]+/tests)/", rel_str):
        unit_test_re = re.compile(
            r"#\s*\[\s*test\s*\](?:\s*#\s*\[[^\]]*\])*\s*(?:pub(?:\s*\([^)]*\))?\s+)?fn\s+([A-Za-z0-9_]+)\s*\([^)]*\)\s*\{",
            re.DOTALL,
        )
        for match in unit_test_re.finditer(clean_src):
            line_no = clean_src[: match.start()].count("\n") + 1
            violations.append(
                f"Test-return-type violation in {rel_str}:{line_no}: "
                f"integration test `{match.group(1)}` must return `coblang_common::Result<()>`"
            )
    return violations


def _scan_single_file_suppressions(ext: str, text: str, rel_str: str) -> list[str]:
    """Scans a single `.py`, `.sh`, or `.rs` source string for forbidden suppressions.

    Args:
        ext: Glob extension tag (`"*.py"`, `"*.sh"`, or `"*.rs"`).
        text: Raw UTF-8 file contents.
        rel_str: Repository-relative POSIX path string.

    Returns:
        List of strong-typing, coverage, or suppression violation strings (`[]` when clean).
    """
    banned_ident = "An" + "y"
    type_ign_re = re.compile(r"#\s*type:\s*" + "ignore")
    no_cov_re = re.compile(r"pragma:\s*no\s*" + "cover")
    sh_disable_re = re.compile(r"#\s*shellcheck\s+dis" + r"able\s*=")
    violations: list[str] = []
    if ext == "*.py":
        for tok in tokenize.generate_tokens(io.StringIO(text).readline):
            line_no = tok.start[0]
            if tok.type == tokenize.NAME and tok.string == banned_ident:
                violations.append(
                    f"Strong-typing violation in {rel_str}:{line_no}: forbidden `{banned_ident}` annotation"
                )
            elif tok.type == tokenize.COMMENT:
                if type_ign_re.search(tok.string):
                    violations.append(f"Strong-typing violation in {rel_str}:{line_no}: forbidden type-ignore comment")
                if no_cov_re.search(tok.string):
                    violations.append(f"Coverage-policy violation in {rel_str}:{line_no}: forbidden no-cover pragma")
    elif ext == "*.sh":
        for line_no, raw_line in enumerate(text.splitlines(), 1):
            if sh_disable_re.search(raw_line):
                violations.append(
                    f"Suppression-policy violation in {rel_str}:{line_no}: forbidden shellcheck disable directive"
                )
    else:
        violations.extend(_scan_rust_suppression_violations(_strip_rust_comments_and_strings(text), rel_str))
    return violations


def verify_file_size_and_suppression_ratchets(
    repo_root: pathlib.Path,
    *,
    max_lines: int = MAX_SOURCE_FILE_LINES,
    rs_oversized_ceiling: int = RUST_OVERSIZED_FILE_CEILING,
) -> list[str]:
    """Enforces `< 2,000`-line limits (`*.rs`, `*.py`, `*.sh`) and zero Rust/Python/Shell suppressions.

    Uses lexical tokenization / comment stripping with a `.git`-backed SHA-256 per-file cache so
    unchanged files skip re-parsing during pre-commit (`< 50 ms` warm scan across 600+ files).

    Args:
        repo_root: Repository root directory.
        max_lines: Maximum permitted line count per source file (`2000`).
        rs_oversized_ceiling: Ratcheted ceiling on oversized `.rs` files (`0`).

    Returns:
        List of file-size or forbidden-suppression violations (`[]` when compliant).
    """
    _ = rs_oversized_ceiling
    git_dir = repo_root / ".git"
    cache_enabled = git_dir.is_dir() and os.environ.get("COBLANG_NO_QUALITY_CACHE") != "1"
    cache_path = git_dir / "coblang-quality-cache" / "ratchet-policy-v1.json" if cache_enabled else None
    entries: dict[str, _RatchetCacheEntry] = {}
    if cache_path is not None and cache_path.is_file():
        with contextlib.suppress(OSError, json.JSONDecodeError):
            loaded = json.loads(cache_path.read_text(encoding="utf-8"))
            if isinstance(loaded, dict) and loaded.get("schema") == RATCHET_CACHE_SCHEMA:
                raw_entries = loaded.get("entries")
                if isinstance(raw_entries, dict):
                    entries = cast("dict[str, _RatchetCacheEntry]", dict(raw_entries))

    size_violations: list[str] = []
    sup_violations: list[str] = []
    warn_notices: list[str] = []
    dirty = False

    for ext in ("*.rs", "*.py", "*.sh"):
        for path in sorted(repo_root.rglob(ext)):
            rel_parts = path.relative_to(repo_root).parts
            if not any(part in EXCLUDED_REPO_DIRS for part in rel_parts) and path.is_file():
                rel_str = path.relative_to(repo_root).as_posix()
                raw_bytes = path.read_bytes()
                digest = hashlib.sha256(raw_bytes).hexdigest()
                cached = entries.get(rel_str)
                if cached is not None and cached.get("sha256") == digest:
                    n_lines = int(cached["n_lines"])
                    file_sup = cached["violations"]
                else:
                    text = raw_bytes.decode("utf-8")
                    n_lines = len(text.splitlines())
                    file_sup = _scan_single_file_suppressions(ext, text, rel_str)
                    entries[rel_str] = {
                        "sha256": digest,
                        "n_lines": n_lines,
                        "violations": file_sup,
                    }
                    dirty = True
                if n_lines > max_lines:
                    size_violations.append(
                        f"File-size violation in {rel_str}: {n_lines} lines > {max_lines} maximum "
                        f"(split into <= {WARN_SOURCE_FILE_LINES}-line submodules)"
                    )
                elif n_lines > WARN_SOURCE_FILE_LINES:
                    warn_notices.append(
                        f"File-size warning in {rel_str}: {n_lines} lines > {WARN_SOURCE_FILE_LINES} target "
                        f"(split before {max_lines}-line hard ceiling)"
                    )
                sup_violations.extend(file_sup)

    for notice in warn_notices:
        print(notice, file=sys.stderr)

    if cache_path is not None and dirty:
        with contextlib.suppress(OSError):
            cache_path.parent.mkdir(parents=True, exist_ok=True)
            tmp_file = cache_path.with_name(f"{cache_path.name}.{os.getpid()}.tmp")
            tmp_file.write_text(
                json.dumps({"schema": RATCHET_CACHE_SCHEMA, "entries": entries}),
                encoding="utf-8",
            )
            tmp_file.replace(cache_path)

    return [*size_violations, *sup_violations]


def verify_core_rust_and_repo_policies(repo_root: pathlib.Path) -> list[str]:
    """Validates workspace members, unified `CoblangError`, remote-upload ban, clean-room, and ratchets.

    Args:
        repo_root: Repository root directory.

    Returns:
        List of policy violation strings (`[]` when compliant).
    """
    violations: list[str] = []
    cargo_text = (repo_root / "Cargo.toml").read_text(encoding="utf-8")
    members_match = re.search(r"(?ms)^\[workspace\]\s.*?^members\s*=\s*\[(.*?)\]", cargo_text)
    configured_members = set(re.findall(r'"([^"]+)"', members_match.group(1))) if members_match else set()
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
        violations.append(f"Workspace member mismatch in Cargo.toml: missing={missing}, stale={stale}")

    for member_rel in sorted(discovered_members):
        member_dir = repo_root if member_rel == "." else (repo_root / member_rel)
        tdir = member_dir / "tests"
        if tdir.is_dir():
            test_targets = sorted(
                [p.name for p in tdir.glob("*.rs") if p.is_file()]
                + [f"{p.parent.name}/main.rs" for p in tdir.glob("*/main.rs") if p.is_file()]
            )
            if len(test_targets) > 1:
                violations.append(
                    f"Integration-binary sprawl in {member_rel}/tests: "
                    f"{len(test_targets)} test targets > 1 maximum ({test_targets})"
                )

    forbidden_deps_re = re.compile(r"^\s*(?:anyhow|thiserror|eyre|miette|snafu|failure)\b", re.MULTILINE)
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
    cargo_lock = repo_root / "Cargo.lock"
    if cargo_lock.is_file() and re.search(
        r'(?m)^name\s*=\s*"(?:anyhow|thiserror|eyre|miette|snafu|failure)"\s*$',
        cargo_lock.read_text(encoding="utf-8"),
    ):
        violations.append("Policy violation in Cargo.lock: forbidden transitive error crate detected")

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
                f"Policy violation in {wf_path.relative_to(repo_root)}: forbidden remote upload command detected"
            )
        if forbidden_node_mgr_re.search(text):
            violations.append(
                f"Policy violation in {wf_path.relative_to(repo_root)}: "
                "forbidden Node.js version manager detected (use libscript natively)"
            )

    violations.extend(_scan_rust_tree_cached(repo_root))
    violations.extend(verify_workspace_lint_parity(repo_root))
    violations.extend(verify_native_scoreboard_parity(repo_root))
    violations.extend(verify_file_size_and_suppression_ratchets(repo_root))
    return violations
