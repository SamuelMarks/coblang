# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""5-way documentation coverage auditor for POSIX `/bin/sh` and Bash (`*.sh`) scripts.

Enforces 100% documentation across every repository `*.sh` file:
1. File-level `# @file <path>` tag in the leading header block.
2. Module-level `# @module <summary>` and `# @exit <contract>` tags in the leading header block.
3. Structured modularization: every `.sh` script must define at least one shell function.
4. Function-level docblock immediately preceding every `<name>() {` definition with:
   - `# @fn <name>` matching the function identifier,
   - `# @brief <summary>`,
   - `# @return <exit/stdout contract>`.
5. Argument-level `# @arg` parity:
   - `# @arg $N <ident> - <desc>` for every positional parameter `$1`..`$9` referenced in the function body,
   - `# @arg $@ <ident> - <desc>` when variadic `$@` / `$*` parameters are referenced, or
   - `# @arg none` when the function takes zero positional/variadic parameters.
"""

from __future__ import annotations

import pathlib
import re

from coblang_doc_audit.cache import DocAuditCache, resolve_default_doc_cache_path
from coblang_doc_audit.rust_lexer import EXCLUDED_REPO_DIRS

_FN_DECL_RE = re.compile(r"^\s*(?:function\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*\(\s*\)\s*\{\s*$")
_POS_PARAM_RE = re.compile(r"\$\{?([1-9])\}?(?![0-9])")
_VARIADIC_PARAM_RE = re.compile(r"\$\{?[@*]\}?")


def discover_shell_files(repo_root: pathlib.Path) -> list[pathlib.Path]:
    """Discovers all repository `*.sh` scripts outside excluded build and cache trees.

    Args:
        repo_root: Repository root directory.

    Returns:
        Sorted list of `.sh` script paths.
    """
    found: list[pathlib.Path] = []
    for sh_path in sorted(repo_root.rglob("*.sh")):
        rel_parts = sh_path.relative_to(repo_root).parts
        if any(part in EXCLUDED_REPO_DIRS for part in rel_parts):
            continue
        if sh_path.is_file():
            found.append(sh_path)
    return found


_SINGLE_QUOTED_RE = re.compile(r"'[^']*'")


def _strip_shell_comments(body_lines: list[str]) -> str:
    """Strips full-line `#` comments and single-quoted `'...'` literals (e.g. `awk '{print $4}'`).

    Args:
        body_lines: Raw lines inside the shell function body `{ ... }`.

    Returns:
        Newline-joined executable shell lines with comments and literal single-quoted strings omitted.
    """
    kept: list[str] = []
    for raw in body_lines:
        if not raw.lstrip().startswith("#"):
            kept.append(_SINGLE_QUOTED_RE.sub("''", raw))
    return "\n".join(kept)


def audit_shell_file_text(src: str, rel_label: str) -> tuple[int, int, list[str]]:
    """Audits one `.sh` file's text for 100% 5-way file, module, function, arg, and return docs.

    Args:
        src: Full UTF-8 text of the shell script.
        rel_label: Repository-relative POSIX path label for diagnostics.

    Returns:
        Tuple of `(documented_units, total_units, violation_messages)`.
    """
    documented = 0
    total = 0
    errors: list[str] = []

    def record(ok: bool, line_no: int, msg: str) -> None:
        """Records one auditable shell documentation unit.

        Args:
            ok: `True` when documented and valid.
            line_no: 1-based line number in `rel_label`.
            msg: Violation description when `ok` is `False`.
        """
        nonlocal documented, total
        total += 1
        if ok:
            documented += 1
        else:
            errors.append(f"Shell doc violation in {rel_label}:{line_no}: {msg}")

    lines = src.splitlines()
    header_comments: list[str] = []
    start_idx = 1 if lines and lines[0].startswith("#!") else 0
    for raw_hdr in lines[start_idx:]:
        s_hdr = raw_hdr.strip()
        if s_hdr.startswith("#"):
            header_comments.append(s_hdr)
        elif s_hdr or header_comments:
            break

    header_blob = "\n".join(header_comments)
    record(
        bool(re.search(r"(?m)^#\s*@file\s+\S+", header_blob)),
        1,
        "missing `# @file <path>` tag in leading file header",
    )
    record(
        bool(re.search(r"(?m)^#\s*@module\s+\S+", header_blob))
        and bool(re.search(r"(?m)^#\s*@exit\s+\S+", header_blob)),
        1,
        "missing `# @module <summary>` or `# @exit <contract>` tag in leading module header",
    )

    fn_count = 0
    pending_comments: list[str] = []
    line_idx = 0
    while line_idx < len(lines):
        raw_line = lines[line_idx]
        stripped = raw_line.strip()
        m_fn = _FN_DECL_RE.match(raw_line)
        if m_fn is not None:
            fn_count += 1
            fn_name = m_fn.group(1)
            fn_line_no = line_idx + 1
            doc_blob = "\n".join(pending_comments)
            pending_comments.clear()

            # Collect function body lines up to matching top-level `}`
            depth = 1
            body_lines: list[str] = []
            scan_idx = line_idx + 1
            while scan_idx < len(lines) and depth > 0:
                b_line = lines[scan_idx]
                b_strip = b_line.strip()
                if not b_strip.startswith("#"):
                    depth += b_line.count("{") - b_line.count("}")
                if depth > 0:
                    body_lines.append(b_line)
                scan_idx += 1

            has_fn_tag = bool(re.search(rf"(?m)^#\s*@fn\s+{re.escape(fn_name)}\s*$", doc_blob))
            has_brief = bool(re.search(r"(?m)^#\s*@brief\s+\S+", doc_blob))
            has_return = bool(re.search(r"(?m)^#\s*@returns?\s+\S+", doc_blob))
            record(
                has_fn_tag and has_brief and has_return,
                fn_line_no,
                f"function `{fn_name}` requires `# @fn {fn_name}`, `# @brief`, and `# @return` doc tags",
            )

            body_code = _strip_shell_comments(body_lines)
            pos_nums = sorted({int(m.group(1)) for m in _POS_PARAM_RE.finditer(body_code)})
            uses_variadic = bool(_VARIADIC_PARAM_RE.search(body_code))
            has_arg_none = bool(re.search(r"(?m)^#\s*@arg\s+none\b", doc_blob))

            if not pos_nums and not uses_variadic:
                record(
                    has_arg_none,
                    fn_line_no,
                    f"zero-argument function `{fn_name}` must declare `# @arg none`",
                )
            else:
                if has_arg_none:
                    record(
                        False,
                        fn_line_no,
                        f"function `{fn_name}` references parameters but declares `# @arg none`",
                    )
                for p_num in pos_nums:
                    has_pos_doc = bool(re.search(rf"(?m)^#\s*@arg\s+\${p_num}\s+\S+", doc_blob))
                    record(
                        has_pos_doc,
                        fn_line_no,
                        f"function `{fn_name}` does not document parameter `${p_num}` via `# @arg ${p_num} <name> - <desc>`",
                    )
                if uses_variadic:
                    has_var_doc = bool(re.search(r"(?m)^#\s*@arg\s+\$[@*]\s+\S+", doc_blob))
                    record(
                        has_var_doc,
                        fn_line_no,
                        f"function `{fn_name}` does not document variadic arguments via `# @arg $@ <name> - <desc>`",
                    )

            line_idx = scan_idx
            continue

        if stripped.startswith("#") and not stripped.startswith("#!"):
            pending_comments.append(stripped)
        elif stripped:
            pending_comments.clear()
        line_idx += 1

    record(
        fn_count > 0,
        1,
        "shell script defines 0 functions (encapsulate logic in documented shell functions)",
    )
    return documented, total, errors


def audit_shell_doc_coverage(
    repo_root: pathlib.Path,
    *,
    use_cache: bool = True,
    cache_path: pathlib.Path | None = None,
) -> tuple[int, int, list[str]]:
    """Audits all repository `*.sh` files for 100% 5-way documentation coverage.

    Args:
        repo_root: Repository root directory.
        use_cache: Whether to consult and update the content-addressed file audit cache.
        cache_path: Optional explicit cache file path override.

    Returns:
        Tuple of `(documented_units, total_units, violation_messages)`.
    """
    eff_cache_path = (
        (cache_path if cache_path is not None else resolve_default_doc_cache_path(repo_root)) if use_cache else None
    )
    cache = DocAuditCache(eff_cache_path)
    doc_sum = 0
    tot_sum = 0
    errors: list[str] = []
    for sh_path in discover_shell_files(repo_root):
        rel = sh_path.relative_to(repo_root).as_posix()
        src = sh_path.read_text(encoding="utf-8")
        outcome = cache.audit_or_get("shell", rel, src, audit_shell_file_text)
        doc_sum += outcome.documented
        tot_sum += outcome.total
        errors.extend(outcome.errors)
    cache.save()
    return doc_sum, tot_sum, errors
