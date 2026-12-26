# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Doxygen 5-way documentation coverage and CMake `src/` layout auditor for C/C++."""

from __future__ import annotations

import pathlib
import re

from coblang_doc_audit.cache import DocAuditCache, resolve_default_doc_cache_path
from coblang_doc_audit.rust_lexer import EXCLUDED_REPO_DIRS


def discover_c_cpp_files(repo_root: pathlib.Path) -> list[pathlib.Path]:
    """Discovers all repository `.c`, `.cpp`, `.h`, and `.hpp` files outside build/cache trees.

    Args:
        repo_root: Repository root directory.

    Returns:
        Sorted list of C/C++ source and header paths.
    """
    found: list[pathlib.Path] = []
    for ext in ("*.c", "*.cpp", "*.h", "*.hpp"):
        for p in repo_root.rglob(ext):
            rel_parts = p.relative_to(repo_root).parts
            if any(part in EXCLUDED_REPO_DIRS for part in rel_parts):
                continue
            if p.is_file():
                found.append(p)
    return sorted(set(found))


def verify_cmake_cpp_layout(repo_root: pathlib.Path) -> list[str]:
    """Verifies that any CMake C++ subproject keeps `.hpp`/`.cpp` under `src/` with `src/CMakeLists.txt`.

    Args:
        repo_root: Repository root directory.

    Returns:
        List of CMake layout violations (`[]` when compliant).
    """
    violations: list[str] = []
    for cmake_path in sorted(repo_root.rglob("CMakeLists.txt")):
        rel_parts = cmake_path.relative_to(repo_root).parts
        if any(part in EXCLUDED_REPO_DIRS for part in rel_parts):
            continue
        proj_dir = cmake_path.parent
        if proj_dir.name == "src":
            continue
        root_cpp = list(proj_dir.glob("*.cpp")) + list(proj_dir.glob("*.hpp"))
        for bad in sorted(root_cpp):
            violations.append(
                f"CMake C++ layout violation: {bad.relative_to(repo_root)} sits alongside "
                f"{cmake_path.relative_to(repo_root)} instead of a `src/` subdirectory"
            )
        src_dir = proj_dir / "src"
        if src_dir.is_dir():
            has_cpp = any(src_dir.rglob("*.cpp")) or any(src_dir.rglob("*.hpp"))
            if has_cpp and not (src_dir / "CMakeLists.txt").is_file():
                violations.append(
                    f"CMake C++ layout violation: {src_dir.relative_to(repo_root)} lacks companion `src/CMakeLists.txt`"
                )
    return violations


def _split_c_params(params_raw: str) -> list[str]:
    """Extracts C/C++ parameter identifier names from `params_raw` inside `fn(...)`.

    Args:
        params_raw: Raw parameter list text between outer `(` and `)`.

    Returns:
        Ordered list of parameter identifiers.
    """
    trimmed = params_raw.strip()
    if not trimmed or trimmed == "void":
        return []
    parts: list[str] = []
    depth = 0
    cur: list[str] = []
    for ch in trimmed:
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth = max(0, depth - 1)
        elif ch == "," and depth == 0:
            parts.append("".join(cur).strip())
            cur = []
            continue
        cur.append(ch)
    if cur:
        parts.append("".join(cur).strip())

    names: list[str] = []
    fn_ptr_re = re.compile(r"\(\s*\*\s*([A-Za-z_][A-Za-z0-9_]*)\s*\)")
    ident_re = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
    for part in parts:
        if not part or part in ("void", "..."):
            continue
        no_default = part.split("=", 1)[0].strip()
        m_fp = fn_ptr_re.search(no_default)
        if m_fp is not None:
            names.append(m_fp.group(1))
            continue
        no_arr = re.sub(r"\[[^\]]*\]", "", no_default)
        idents = ident_re.findall(no_arr)
        if idents:
            names.append(idents[-1])
    return names


def _c_return_is_non_void(prefix: str) -> bool:
    """Determines whether a C/C++ function declaration prefix returns a non-`void` value.

    Args:
        prefix: Return-type and storage-class tokens preceding the function name.

    Returns:
        `True` when the return type is not `void` (`void *` counts as non-void).
    """
    cleaned = re.sub(r'extern\s+"C"', " ", prefix)
    for mod in (
        "COB_API",
        "COB_EXT_EXPORT",
        "COB_EXT_IMPORT",
        "__COB_INLINE_API",
        "__COB_SIG_ALIGN",
        "static",
        "inline",
        "__inline",
        "__inline__",
        "extern",
    ):
        cleaned = re.sub(rf"\b{re.escape(mod)}\b", " ", cleaned)
    cleaned = " ".join(cleaned.split())
    if not cleaned:
        return False
    return cleaned != "void"


def audit_c_cpp_file_text(src: str, rel_label: str) -> tuple[int, int, list[str]]:
    """Audits one C/C++ file's source text for 100% Doxygen `@file`, type, field, `@param`, and `@return` docs.

    Args:
        src: Full UTF-8 text of the C/C++ file.
        rel_label: Repository-relative path label for violation messages.

    Returns:
        Tuple of `(documented_units, total_units, violation_messages)`.
    """
    documented = 0
    total = 0
    errors: list[str] = []

    def record(ok: bool, line: int, msg: str) -> None:
        """Records one C/C++ documentation unit.

        Args:
            ok: `True` when documented.
            line: 1-based line number.
            msg: Violation summary when `ok` is `False`.
        """
        nonlocal documented, total
        total += 1
        if ok:
            documented += 1
        else:
            errors.append(f"C/C++ Doxygen violation in {rel_label}:{line}: {msg}")

    has_file_doc = bool(re.search(r"/\*\*[\s\S]*?@file\b[\s\S]*?\*/", src))
    record(has_file_doc, 1, "missing `/** @file ... */` Doxygen file header")

    n = len(src)
    i = 0
    line = 1
    pending_doc = ""
    brace_depth = 0
    in_extern_c_brace = False
    extern_c_depths: set[int] = set()
    stmt_buf: list[str] = []
    stmt_start_line = 1

    def flush_top_stmt(raw_stmt: str, s_line: int, doc: str) -> None:
        """Audits a top-level C/C++ declaration statement or function header.

        Args:
            raw_stmt: Declaration text up to `;` or `{`.
            s_line: 1-based starting line of `raw_stmt`.
            doc: Preceding Doxygen comment text (empty when missing).
        """
        stmt = " ".join(raw_stmt.strip().split())
        if not stmt:
            return
        if stmt.startswith("typedef ") and "{" not in stmt:
            return
        if re.match(r"^(?:COB_EXT_IMPORT|extern)\s+(?!\"C\")[^()]+$", stmt):
            var_idents = re.findall(r"[A-Za-z_][A-Za-z0-9_]*", stmt)
            vname = var_idents[-1] if var_idents else stmt
            record(bool(doc), s_line, f"global declaration `{vname}` lacks Doxygen comment")
            return
        if stmt.startswith("static ") and "(" not in stmt.split("=", 1)[0]:
            lhs = stmt.split("=", 1)[0]
            lhs_no_arr = re.sub(r"\[[^\]]*\]", "", lhs)
            var_idents = re.findall(r"[A-Za-z_][A-Za-z0-9_]*", lhs_no_arr)
            vname = var_idents[-1] if var_idents else lhs
            record(bool(doc), s_line, f"static variable `{vname}` lacks Doxygen comment")
            return
        if stmt.endswith(")") and "(" in stmt:
            open_p = stmt.find("(")
            head_part = stmt[:open_p].rstrip()
            params_raw = stmt[open_p + 1 : -1]
            m_head = re.search(r"([A-Za-z_][A-Za-z0-9_]*)$", head_part)
            if m_head is not None:
                fn_name = m_head.group(1)
                if fn_name in ("if", "for", "while", "switch", "_Static_assert"):
                    return
                prefix_only = head_part[: m_head.start()].strip()
                has_brief = bool(doc) and ("@brief" in doc or "/// " in doc)
                record(
                    has_brief,
                    s_line,
                    f"function `{fn_name}` lacks Doxygen `/** @brief ... */` comment",
                )
                for pname in _split_c_params(params_raw):
                    has_p = bool(
                        re.search(
                            rf"@param(?:\[(?:in|out|in,out)\])?\s+{re.escape(pname)}\b",
                            doc,
                        )
                    )
                    record(
                        has_p,
                        s_line,
                        f"function `{fn_name}` does not document `@param {pname}`",
                    )
                if _c_return_is_non_void(prefix_only):
                    has_ret = bool(re.search(r"@returns?\b", doc))
                    record(
                        has_ret,
                        s_line,
                        f"non-void function `{fn_name}` lacks `@return` Doxygen tag",
                    )

    def audit_struct_or_union_body(
        kind_kw: str,
        type_name: str,
        body_src: str,
        s_line: int,
        body_start_line: int,
        doc: str,
    ) -> None:
        """Audits a C `struct` or `union` Doxygen block and every member field inside `body_src`.

        Args:
            kind_kw: `"struct"` or `"union"`.
            type_name: Struct/union tag or typedef name.
            body_src: Raw text strictly inside `{ ... }`.
            s_line: 1-based line number of the `struct`/`union` header.
            body_start_line: 1-based line number of `{`.
            doc: Preceding Doxygen comment text on the `struct`/`union`.
        """
        record(
            bool(doc) and ("@brief" in doc or f"@{kind_kw}" in doc),
            s_line,
            f"{kind_kw} `{type_name}` lacks Doxygen comment",
        )
        m_i = 0
        m_n = len(body_src)
        m_line = body_start_line
        f_doc = ""
        f_buf: list[str] = []
        f_start = m_line
        while m_i < m_n:
            ch = body_src[m_i]
            if ch == "\n":
                m_line += 1
                m_i += 1
                continue
            if body_src.startswith("/**", m_i) and not body_src.startswith("/***", m_i):
                end_c = body_src.find("*/", m_i + 3)
                end_c = m_n if end_c == -1 else end_c + 2
                seg = body_src[m_i:end_c]
                f_doc = (f_doc + "\n" + seg).strip() if f_doc else seg
                m_line += seg.count("\n")
                m_i = end_c
                continue
            if body_src.startswith("/*", m_i):
                end_c = body_src.find("*/", m_i + 2)
                end_c = m_n if end_c == -1 else end_c + 2
                m_line += body_src[m_i:end_c].count("\n")
                m_i = end_c
                continue
            if body_src.startswith("///", m_i):
                end_l = body_src.find("\n", m_i)
                end_l = m_n if end_l == -1 else end_l
                seg = body_src[m_i:end_l]
                f_doc = (f_doc + "\n" + seg).strip() if f_doc else seg
                m_i = end_l
                continue
            if body_src.startswith("//", m_i):
                end_l = body_src.find("\n", m_i)
                m_i = m_n if end_l == -1 else end_l
                continue
            if ch == ";":
                f_stmt = " ".join("".join(f_buf).strip().split())
                if f_stmt:
                    fp_m = re.search(r"\(\s*\*\s*([A-Za-z_][A-Za-z0-9_]*)\s*\)", f_stmt)
                    if fp_m is not None:
                        fname = fp_m.group(1)
                    else:
                        no_arr = re.sub(r"\[[^\]]*\]", "", f_stmt)
                        f_idents = re.findall(r"[A-Za-z_][A-Za-z0-9_]*", no_arr)
                        fname = f_idents[-1] if f_idents else f_stmt
                    record(
                        bool(f_doc),
                        f_start,
                        f"field `{type_name}.{fname}` lacks Doxygen `/** @brief ... */` comment",
                    )
                f_buf.clear()
                f_doc = ""
                m_i += 1
                continue
            if not f_buf and not ch.isspace():
                f_start = m_line
            f_buf.append(ch)
            m_i += 1

    while i < n:
        ch = src[i]
        if ch == "\n":
            line += 1
            i += 1
            continue
        if ch in " \t\r":
            if stmt_buf:
                stmt_buf.append(" ")
            i += 1
            continue
        if ch == "#" and not stmt_buf:
            j = i
            while j < n:
                end_l = src.find("\n", j)
                if end_l == -1:
                    j = n
                    break
                seg_l = src[j:end_l].rstrip("\r")
                line += 1
                j = end_l + 1
                if not seg_l.endswith("\\"):
                    break
            pending_doc = ""
            i = j
            continue
        if src.startswith("/**", i) and not src.startswith("/***", i) and not src.startswith("/**/", i):
            end_c = src.find("*/", i + 3)
            end_c = n if end_c == -1 else end_c + 2
            seg = src[i:end_c]
            if brace_depth == len(extern_c_depths) and "@file" not in seg:
                pending_doc = (pending_doc + "\n" + seg).strip() if pending_doc else seg
            line += seg.count("\n")
            i = end_c
            continue
        if src.startswith("/*", i):
            end_c = src.find("*/", i + 2)
            end_c = n if end_c == -1 else end_c + 2
            line += src[i:end_c].count("\n")
            i = end_c
            continue
        if src.startswith("///", i) and not src.startswith("////", i):
            end_l = src.find("\n", i)
            end_l = n if end_l == -1 else end_l
            seg = src[i:end_l]
            if brace_depth == len(extern_c_depths):
                pending_doc = (pending_doc + "\n" + seg).strip() if pending_doc else seg
            i = end_l
            continue
        if src.startswith("//", i):
            end_l = src.find("\n", i)
            i = n if end_l == -1 else end_l
            continue
        if ch in ('"', "'"):
            quote = ch
            j = i + 1
            while j < n:
                if src[j] == "\\":
                    if j + 1 < n and src[j + 1] == "\n":
                        line += 1
                    j += 2
                    continue
                if src[j] == "\n":
                    line += 1
                if src[j] == quote:
                    j += 1
                    break
                j += 1
            if brace_depth == len(extern_c_depths):
                if not stmt_buf:
                    stmt_start_line = line
                stmt_buf.append(src[i:j])
            i = j
            continue

        at_top = brace_depth == len(extern_c_depths)
        if ch == "{":
            header_txt = " ".join("".join(stmt_buf).strip().split())
            if at_top and header_txt == 'extern "C"':
                in_extern_c_brace = True
                brace_depth += 1
                extern_c_depths.add(brace_depth)
                stmt_buf.clear()
                pending_doc = ""
                i += 1
                continue
            if at_top:
                m_su = re.match(
                    r"^(?:typedef\s+)?(struct|union)(?:\s+([A-Za-z_][A-Za-z0-9_]*))?\s*$",
                    header_txt,
                )
                if m_su is not None:
                    kind_kw = m_su.group(1)
                    tag_name = m_su.group(2) or ""
                    body_start = i + 1
                    body_start_line = line
                    depth = 1
                    j = i + 1
                    while j < n and depth > 0:
                        if src[j] == "\n":
                            line += 1
                        elif src[j] == "{":
                            depth += 1
                        elif src[j] == "}":
                            depth -= 1
                        j += 1
                    body_src = src[body_start : j - 1]
                    tail_chars: list[str] = []
                    while j < n and src[j] != ";":
                        if src[j] == "\n":
                            line += 1
                        tail_chars.append(src[j])
                        j += 1
                    if j < n and src[j] == ";":
                        j += 1
                    alias = "".join(tail_chars).strip()
                    effective_name = alias or tag_name or f"<anonymous {kind_kw}>"
                    audit_struct_or_union_body(
                        kind_kw,
                        effective_name,
                        body_src,
                        stmt_start_line,
                        body_start_line,
                        pending_doc,
                    )
                    stmt_buf.clear()
                    pending_doc = ""
                    i = j
                    continue
                flush_top_stmt(header_txt, stmt_start_line, pending_doc)
                stmt_buf.clear()
                pending_doc = ""
            brace_depth += 1
            i += 1
            continue

        if ch == "}":
            if in_extern_c_brace and brace_depth in extern_c_depths:
                extern_c_depths.remove(brace_depth)
                in_extern_c_brace = bool(extern_c_depths)
            brace_depth = max(0, brace_depth - 1)
            stmt_buf.clear()
            pending_doc = ""
            i += 1
            continue

        if ch == ";" and at_top:
            flush_top_stmt("".join(stmt_buf), stmt_start_line, pending_doc)
            stmt_buf.clear()
            pending_doc = ""
            i += 1
            continue

        if at_top:
            if not stmt_buf:
                stmt_start_line = line
            stmt_buf.append(ch)
        i += 1

    return documented, total, errors


def audit_c_cpp_doc_coverage(
    repo_root: pathlib.Path,
    *,
    use_cache: bool = True,
    cache_path: pathlib.Path | None = None,
) -> tuple[int, int, list[str]]:
    """Audits all repository C/C++ files for 100% Doxygen coverage and CMake `src/` layout compliance.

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
    errors = verify_cmake_cpp_layout(repo_root)
    for c_path in discover_c_cpp_files(repo_root):
        rel = str(c_path.relative_to(repo_root))
        src = c_path.read_text(encoding="utf-8")
        outcome = cache.audit_or_get("c_cpp", rel, src, audit_c_cpp_file_text)
        doc_sum += outcome.documented
        tot_sum += outcome.total
        errors.extend(outcome.errors)
    cache.save()
    return doc_sum, tot_sum, errors
