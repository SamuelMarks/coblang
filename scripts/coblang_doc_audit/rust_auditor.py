# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""5-way declaration, field, variant, function, and `# Arguments` auditor for Rust (`.rs`)."""

from __future__ import annotations

import dataclasses
import pathlib
from collections.abc import Sequence

from coblang_doc_audit.cache import DocAuditCache, resolve_default_doc_cache_path
from coblang_doc_audit.rust_lexer import (
    EXCLUDED_REPO_DIRS,
    ITEM_QUALIFIERS,
    RustToken,
    _find_matching_delim,
    _inspect_attribute,
    _parse_fn_parameter_bindings,
    _skip_angle_generics,
    _split_top_level_commas,
    tokenize_rust,
)


@dataclasses.dataclass
class _RustAuditAcc:
    """Mutable accumulator tracking documented/total counts and diagnostic messages.

    Attributes:
        rel_path: Repository-relative `.rs` file path string.
        documented: Count of documented units.
        total: Total count of auditable units.
        errors: Collected violation strings.
    """

    rel_path: str
    documented: int = 0
    total: int = 0
    errors: list[str] = dataclasses.field(default_factory=list)

    def record(self, ok: bool, line: int, msg: str) -> None:
        """Records one auditable documentation unit.

        Args:
            ok: `True` when the unit is documented.
            line: 1-based line number for error reporting.
            msg: Violation description appended when `ok` is `False`.
        """
        self.total += 1
        if ok:
            self.documented += 1
        else:
            self.errors.append(f"{self.rel_path}:{line}: {msg}")


def _audit_named_fields(field_block_inner: Sequence[RustToken], owner_desc: str, acc: _RustAuditAcc) -> None:
    """Audits named fields inside a `struct`, `union`, or `enum` struct-variant `{ ... }` body.

    Args:
        field_block_inner: Tokens strictly inside `{ ... }`.
        owner_desc: Human-readable enclosing type/variant label.
        acc: Audit accumulator.
    """
    for entry in _split_top_level_commas(field_block_inner):
        has_doc = False
        i = 0
        field_name: str | None = None
        field_line = entry[0].line
        while i < len(entry):
            tok = entry[i]
            if tok.kind == "OUTER_DOC":
                has_doc = True
                i += 1
                continue
            if (
                tok.kind == "PUNCT"
                and tok.text == "#"
                and i + 1 < len(entry)
                and entry[i + 1].kind == "PUNCT"
                and entry[i + 1].text == "["
            ):
                close_b = _find_matching_delim(entry, i + 1, "[", "]")
                attr_docs, _ = _inspect_attribute(entry[i + 2 : close_b])
                if attr_docs:
                    has_doc = True
                i = close_b + 1
                continue
            if tok.kind == "IDENT" and tok.text == "pub":
                has_vis = i + 1 < len(entry) and entry[i + 1].kind == "PUNCT" and entry[i + 1].text == "("
                i = _find_matching_delim(entry, i + 1, "(", ")") + 1 if has_vis else i + 1
                continue
            if tok.kind == "IDENT" and i + 1 < len(entry) and entry[i + 1].kind == "PUNCT" and entry[i + 1].text == ":":
                field_name = tok.text
                field_line = tok.line
                break
            i += 1
        if field_name is not None:
            acc.record(
                has_doc,
                field_line,
                f"field `{field_name}` in {owner_desc} is missing `///` doc comment",
            )


def _audit_enum_variants(enum_body_inner: Sequence[RustToken], enum_name: str, acc: _RustAuditAcc) -> None:
    """Audits every variant (and struct-variant named field) inside `enum <enum_name> { ... }`.

    Args:
        enum_body_inner: Tokens strictly inside the `enum` braces.
        enum_name: Enclosing `enum` identifier.
        acc: Audit accumulator.
    """
    for entry in _split_top_level_commas(enum_body_inner):
        has_doc = False
        i = 0
        variant_name: str | None = None
        variant_line = entry[0].line
        while i < len(entry):
            tok = entry[i]
            if tok.kind == "OUTER_DOC":
                has_doc = True
                i += 1
                continue
            if (
                tok.kind == "PUNCT"
                and tok.text == "#"
                and i + 1 < len(entry)
                and entry[i + 1].kind == "PUNCT"
                and entry[i + 1].text == "["
            ):
                close_b = _find_matching_delim(entry, i + 1, "[", "]")
                attr_docs, _ = _inspect_attribute(entry[i + 2 : close_b])
                if attr_docs:
                    has_doc = True
                i = close_b + 1
                continue
            if tok.kind == "IDENT":
                variant_name = tok.text
                variant_line = tok.line
                i += 1
                break
            i += 1
        if variant_name is None:
            continue
        acc.record(
            has_doc,
            variant_line,
            f"variant `{enum_name}::{variant_name}` is missing `///` doc comment",
        )
        if i < len(entry) and entry[i].kind == "PUNCT" and entry[i].text == "{":
            close_brace = _find_matching_delim(entry, i, "{", "}")
            _audit_named_fields(
                entry[i + 1 : close_brace],
                f"struct variant `{enum_name}::{variant_name}`",
                acc,
            )


def _has_leading_inner_doc(tokens: Sequence[RustToken]) -> bool:
    """Checks whether a file or inline `mod { ... }` begins with `//!` or `#![doc = ...]`.

    Args:
        tokens: Token stream of the file or inline module body.

    Returns:
        `True` when an inner module documentation header is present.
    """
    i = 0
    while i < len(tokens):
        tok = tokens[i]
        if tok.kind == "INNER_DOC":
            return True
        if (
            tok.kind == "PUNCT"
            and tok.text == "#!"
            and i + 1 < len(tokens)
            and tokens[i + 1].kind == "PUNCT"
            and tokens[i + 1].text == "["
        ):
            close_b = _find_matching_delim(tokens, i + 1, "[", "]")
            attr_docs, _ = _inspect_attribute(tokens[i + 2 : close_b])
            if attr_docs:
                return True
            i = close_b + 1
            continue
        return False
    return False


def _skip_to_semicolon_respecting_delims(tokens: Sequence[RustToken], start_idx: int) -> int:
    """Advances from `start_idx` past balanced `{}`, `()`, `[]` until the next `;` token.

    Args:
        tokens: Token stream.
        start_idx: Starting index after `:` or `=` in a `const`/`static`/`type` item.

    Returns:
        Index immediately following the terminating `;` (or `len(tokens)` at EOF).
    """
    k = start_idx
    n = len(tokens)
    while k < n:
        if tokens[k].kind == "PUNCT":
            if tokens[k].text == "{":
                k = _find_matching_delim(tokens, k, "{", "}") + 1
                continue
            if tokens[k].text == "(":
                k = _find_matching_delim(tokens, k, "(", ")") + 1
                continue
            if tokens[k].text == "[":
                k = _find_matching_delim(tokens, k, "[", "]") + 1
                continue
            if tokens[k].text == ";":
                return k + 1
        k += 1
    return k


def _audit_rust_scope(tokens: Sequence[RustToken], scope_kind: str, acc: _RustAuditAcc) -> None:
    """Recursively audits Rust item declarations inside `tokens` (`MOD`, `TRAIT`, `IMPL`, `EXTERN`, `FN_BODY`).

    Args:
        tokens: Token slice for the current brace scope.
        scope_kind: Scope tag (`"MOD"`, `"TRAIT"`, `"IMPL_INHERENT"`, `"IMPL_TRAIT"`, `"EXTERN"`, `"FN_BODY"`).
        acc: Audit accumulator.
    """
    doc_chunks: list[str] = []
    has_test_attr = False
    in_fn_body = scope_kind == "FN_BODY"
    i = 0
    n = len(tokens)

    def reset_pending() -> None:
        """Clears accumulated outer doc lines and `#[test]` attribute state."""
        nonlocal has_test_attr
        doc_chunks.clear()
        has_test_attr = False

    while i < n:
        tok = tokens[i]
        if tok.kind == "OUTER_DOC":
            doc_chunks.append(tok.text)
            i += 1
            continue
        if tok.kind == "INNER_DOC":
            i += 1
            continue
        if (
            tok.kind == "PUNCT"
            and tok.text == "#!"
            and i + 1 < n
            and tokens[i + 1].kind == "PUNCT"
            and tokens[i + 1].text == "["
        ):
            i = _find_matching_delim(tokens, i + 1, "[", "]") + 1
            continue
        if (
            tok.kind == "PUNCT"
            and tok.text == "#"
            and i + 1 < n
            and tokens[i + 1].kind == "PUNCT"
            and tokens[i + 1].text == "["
        ):
            close_b = _find_matching_delim(tokens, i + 1, "[", "]")
            attr_docs, is_test = _inspect_attribute(tokens[i + 2 : close_b])
            doc_chunks.extend(attr_docs)
            if is_test:
                has_test_attr = True
            i = close_b + 1
            continue
        if tok.kind == "IDENT" and tok.text == "pub":
            has_vis = i + 1 < n and tokens[i + 1].kind == "PUNCT" and tokens[i + 1].text == "("
            i = _find_matching_delim(tokens, i + 1, "(", ")") + 1 if has_vis else i + 1
            continue
        if tok.kind == "IDENT" and tok.text in ITEM_QUALIFIERS:
            i += 1
            continue
        if tok.kind == "IDENT" and tok.text == "const":
            if (
                i + 1 < n
                and tokens[i + 1].kind == "IDENT"
                and tokens[i + 1].text in ("fn", "unsafe", "async", "extern")
            ):
                i += 1
                continue
            if (
                i + 2 < n
                and tokens[i + 1].kind == "IDENT"
                and tokens[i + 2].kind == "PUNCT"
                and tokens[i + 2].text == ":"
            ):
                cname = tokens[i + 1].text
                if cname != "_":
                    acc.record(
                        bool(doc_chunks),
                        tok.line,
                        f"const `{cname}` is missing `///` doc comment",
                    )
                reset_pending()
                i = _skip_to_semicolon_respecting_delims(tokens, i + 2)
                continue
            reset_pending()
            i += 1
            continue

        if tok.kind == "IDENT" and tok.text == "extern":
            j = i + 1
            if j < n and tokens[j].kind == "STR":
                j += 1
            if j < n and tokens[j].kind == "IDENT" and tokens[j].text == "fn":
                i = j
                continue
            if j < n and tokens[j].kind == "PUNCT" and tokens[j].text == "{":
                close_brace = _find_matching_delim(tokens, j, "{", "}")
                reset_pending()
                _audit_rust_scope(tokens[j + 1 : close_brace], "EXTERN", acc)
                i = close_brace + 1
                continue
            reset_pending()
            while i < n and not (tokens[i].kind == "PUNCT" and tokens[i].text == ";"):
                i += 1
            i += 1
            continue

        if (
            tok.kind == "IDENT"
            and tok.text == "macro_rules"
            and i + 2 < n
            and tokens[i + 1].kind == "PUNCT"
            and tokens[i + 1].text == "!"
            and tokens[i + 2].kind == "IDENT"
        ):
            mname = tokens[i + 2].text
            acc.record(
                bool(doc_chunks),
                tok.line,
                f"macro_rules! `{mname}` is missing `///` doc comment",
            )
            reset_pending()
            j = i + 3
            if j < n and tokens[j].kind == "PUNCT" and tokens[j].text in ("{", "(", "["):
                close_map = {"{": "}", "(": ")", "[": "]"}
                open_c = tokens[j].text
                j = _find_matching_delim(tokens, j, open_c, close_map[open_c]) + 1
                if j < n and tokens[j].kind == "PUNCT" and tokens[j].text == ";":
                    j += 1
            i = j
            continue

        if (
            tok.kind == "IDENT"
            and tok.text == "thread_local"
            and i + 2 < n
            and tokens[i + 1].kind == "PUNCT"
            and tokens[i + 1].text == "!"
            and tokens[i + 2].kind == "PUNCT"
            and tokens[i + 2].text == "{"
        ):
            close_brace = _find_matching_delim(tokens, i + 2, "{", "}")
            reset_pending()
            _audit_rust_scope(tokens[i + 3 : close_brace], "MOD", acc)
            i = close_brace + 1
            continue

        if (
            tok.kind == "IDENT"
            and i + 2 < n
            and tokens[i + 1].kind == "PUNCT"
            and tokens[i + 1].text == "!"
            and tokens[i + 2].kind == "PUNCT"
            and tokens[i + 2].text in ("{", "(", "[")
        ):
            close_map = {"{": "}", "(": ")", "[": "]"}
            open_c = tokens[i + 2].text
            end_m = _find_matching_delim(tokens, i + 2, open_c, close_map[open_c]) + 1
            if end_m < n and tokens[end_m].kind == "PUNCT" and tokens[end_m].text == ";":
                end_m += 1
            reset_pending()
            i = end_m
            continue

        if (
            tok.kind == "IDENT"
            and tok.text == "mod"
            and i + 2 < n
            and tokens[i + 1].kind == "IDENT"
            and tokens[i + 2].kind == "PUNCT"
            and tokens[i + 2].text in (";", "{")
        ):
            mod_name = tokens[i + 1].text
            if tokens[i + 2].text == ";":
                acc.record(
                    bool(doc_chunks),
                    tok.line,
                    f"module `{mod_name}` is missing `///` doc comment",
                )
                reset_pending()
                i += 3
                continue
            close_brace = _find_matching_delim(tokens, i + 2, "{", "}")
            inner_slice = tokens[i + 3 : close_brace]
            has_mod_doc = bool(doc_chunks) or _has_leading_inner_doc(inner_slice)
            acc.record(
                has_mod_doc,
                tok.line,
                f"inline module `{mod_name}` is missing `///` or `//!` doc comment",
            )
            reset_pending()
            _audit_rust_scope(inner_slice, "MOD", acc)
            i = close_brace + 1
            continue

        if tok.kind == "IDENT" and tok.text in ("struct", "union") and i + 1 < n and tokens[i + 1].kind == "IDENT":
            kw = tok.text
            sname = tokens[i + 1].text
            acc.record(
                bool(doc_chunks),
                tok.line,
                f"{kw} `{sname}` is missing `///` doc comment",
            )
            reset_pending()
            j = _skip_angle_generics(tokens, i + 2)
            while j < n:
                if tokens[j].kind == "PUNCT":
                    if tokens[j].text == ";":
                        j += 1
                        break
                    if tokens[j].text == "(":
                        j = _find_matching_delim(tokens, j, "(", ")") + 1
                        continue
                    if tokens[j].text == "{":
                        close_brace = _find_matching_delim(tokens, j, "{", "}")
                        _audit_named_fields(tokens[j + 1 : close_brace], f"{kw} `{sname}`", acc)
                        j = close_brace + 1
                        break
                j += 1
            i = j
            continue

        if tok.kind == "IDENT" and tok.text == "enum" and i + 1 < n and tokens[i + 1].kind == "IDENT":
            ename = tokens[i + 1].text
            acc.record(
                bool(doc_chunks),
                tok.line,
                f"enum `{ename}` is missing `///` doc comment",
            )
            reset_pending()
            j = _skip_angle_generics(tokens, i + 2)
            while j < n:
                if tokens[j].kind == "PUNCT" and tokens[j].text == "{":
                    close_brace = _find_matching_delim(tokens, j, "{", "}")
                    _audit_enum_variants(tokens[j + 1 : close_brace], ename, acc)
                    j = close_brace + 1
                    break
                j += 1
            i = j
            continue

        if tok.kind == "IDENT" and tok.text == "trait" and i + 1 < n and tokens[i + 1].kind == "IDENT":
            tname = tokens[i + 1].text
            acc.record(
                bool(doc_chunks),
                tok.line,
                f"trait `{tname}` is missing `///` doc comment",
            )
            reset_pending()
            j = _skip_angle_generics(tokens, i + 2)
            while j < n:
                if tokens[j].kind == "PUNCT" and tokens[j].text == ";":
                    j += 1
                    break
                if tokens[j].kind == "PUNCT" and tokens[j].text == "{":
                    close_brace = _find_matching_delim(tokens, j, "{", "}")
                    _audit_rust_scope(tokens[j + 1 : close_brace], "TRAIT", acc)
                    j = close_brace + 1
                    break
                j += 1
            i = j
            continue

        if tok.kind == "IDENT" and tok.text == "impl":
            j = _skip_angle_generics(tokens, i + 1)
            saw_for = False
            found_brace = -1
            angle = 0
            paren = 0
            bracket = 0
            while j < n:
                tj = tokens[j]
                if tj.kind == "PUNCT":
                    if tj.text == "(":
                        paren += 1
                    elif tj.text == ")":
                        paren = max(0, paren - 1)
                    elif tj.text == "[":
                        bracket += 1
                    elif tj.text == "]":
                        bracket = max(0, bracket - 1)
                    elif paren == 0 and bracket == 0:
                        if tj.text == "<":
                            angle += 1
                        elif tj.text == ">":
                            angle = max(0, angle - 1)
                        elif tj.text == "{" and angle == 0:
                            found_brace = j
                            break
                        elif tj.text == ";" and angle == 0:
                            break
                elif tj.kind == "IDENT" and tj.text == "for" and paren == 0 and bracket == 0 and angle == 0:
                    saw_for = True
                j += 1
            reset_pending()
            if found_brace >= 0:
                close_brace = _find_matching_delim(tokens, found_brace, "{", "}")
                sub_kind = "IMPL_TRAIT" if saw_for else "IMPL_INHERENT"
                _audit_rust_scope(tokens[found_brace + 1 : close_brace], sub_kind, acc)
                i = close_brace + 1
            else:
                i += 1
            continue

        if tok.kind == "IDENT" and tok.text == "static":
            j = i + 1
            if j < n and tokens[j].kind == "IDENT" and tokens[j].text == "mut":
                j += 1
            if j + 1 < n and tokens[j].kind == "IDENT" and tokens[j + 1].kind == "PUNCT" and tokens[j + 1].text == ":":
                st_name = tokens[j].text
                acc.record(
                    bool(doc_chunks),
                    tok.line,
                    f"static `{st_name}` is missing `///` doc comment",
                )
                reset_pending()
                i = _skip_to_semicolon_respecting_delims(tokens, j + 2)
                continue

        if tok.kind == "IDENT" and tok.text == "type" and i + 1 < n and tokens[i + 1].kind == "IDENT":
            ty_name = tokens[i + 1].text
            acc.record(
                bool(doc_chunks),
                tok.line,
                f"type `{ty_name}` is missing `///` doc comment",
            )
            reset_pending()
            i = _skip_to_semicolon_respecting_delims(tokens, i + 2)
            continue

        if tok.kind == "IDENT" and tok.text == "fn" and i + 1 < n and tokens[i + 1].kind == "IDENT":
            fn_name = tokens[i + 1].text
            after_gen = _skip_angle_generics(tokens, i + 2)
            if after_gen < n and tokens[after_gen].kind == "PUNCT" and tokens[after_gen].text == "(":
                doc_text = "\n".join(doc_chunks)
                acc.record(
                    bool(doc_chunks),
                    tok.line,
                    f"function `{fn_name}` is missing `///` doc comment",
                )
                close_paren = _find_matching_delim(tokens, after_gen, "(", ")")
                if not has_test_attr:
                    params = _parse_fn_parameter_bindings(tokens[after_gen + 1 : close_paren])
                    has_args_hdr = "# Arguments" in doc_text
                    if params and not has_args_hdr:
                        acc.errors.append(
                            f"{acc.rel_path}:{tok.line}: function `{fn_name}` takes parameters "
                            f"{params} but lacks `# Arguments` section"
                        )
                    for p_name in params:
                        plain = p_name.removeprefix("r#")
                        documented_param = has_args_hdr and (f"`{p_name}`" in doc_text or f"`{plain}`" in doc_text)
                        acc.record(
                            documented_param,
                            tok.line,
                            f"function `{fn_name}` does not document parameter `{p_name}` under `# Arguments`",
                        )
                reset_pending()
                k = close_paren + 1
                angle = 0
                paren = 0
                bracket = 0
                while k < n:
                    tk = tokens[k]
                    if tk.kind == "PUNCT":
                        if tk.text == "(":
                            paren += 1
                        elif tk.text == ")":
                            paren = max(0, paren - 1)
                        elif tk.text == "[":
                            bracket += 1
                        elif tk.text == "]":
                            bracket = max(0, bracket - 1)
                        elif paren == 0 and bracket == 0:
                            if tk.text == "<":
                                angle += 1
                            elif tk.text == ">":
                                angle = max(0, angle - 1)
                            elif tk.text == ";" and angle == 0:
                                k += 1
                                break
                            elif tk.text == "{" and angle == 0:
                                close_body = _find_matching_delim(tokens, k, "{", "}")
                                _audit_rust_scope(tokens[k + 1 : close_body], "FN_BODY", acc)
                                k = close_body + 1
                                break
                    k += 1
                i = k
                continue

        if tok.kind == "PUNCT" and tok.text == "{":
            close_brace = _find_matching_delim(tokens, i, "{", "}")
            reset_pending()
            if in_fn_body:
                _audit_rust_scope(tokens[i + 1 : close_brace], "FN_BODY", acc)
            i = close_brace + 1
            continue
        if tok.kind == "PUNCT" and tok.text in ("(", "["):
            close_ch = ")" if tok.text == "(" else "]"
            i = _find_matching_delim(tokens, i, tok.text, close_ch) + 1
            continue
        if tok.kind == "PUNCT" and tok.text == ";":
            reset_pending()
            i += 1
            continue
        if tok.kind == "IDENT" and tok.text == "use":
            reset_pending()
            while i < n and not (tokens[i].kind == "PUNCT" and tokens[i].text == ";"):
                if tokens[i].kind == "PUNCT" and tokens[i].text == "{":
                    i = _find_matching_delim(tokens, i, "{", "}") + 1
                    continue
                i += 1
            i += 1
            continue

        reset_pending()
        i += 1


def discover_rust_files(repo_root: pathlib.Path) -> list[pathlib.Path]:
    """Discovers all tracked workspace `.rs` files (`src/`, `crates/`, `tools/`, `tests/`, `build.rs`).

    Args:
        repo_root: Repository root directory.

    Returns:
        Sorted list of `.rs` file paths.
    """
    candidates: set[pathlib.Path] = set()
    for pattern in (
        "src/**/*.rs",
        "crates/**/*.rs",
        "tools/**/*.rs",
        "tests/**/*.rs",
        "build.rs",
    ):
        for p in repo_root.glob(pattern):
            rel_parts = p.relative_to(repo_root).parts
            if not any(part in EXCLUDED_REPO_DIRS for part in rel_parts) and p.is_file():
                candidates.add(p)
    return sorted(candidates)


def audit_rust_file_text(src: str, rel_label: str) -> tuple[int, int, list[str]]:
    """Audits one Rust `.rs` source string for 100% 5-way documentation coverage.

    Args:
        src: Full UTF-8 text of the `.rs` file.
        rel_label: Repository-relative file path label.

    Returns:
        Tuple of `(documented_units, total_units, violation_messages)`.
    """
    tokens = tokenize_rust(src)
    acc = _RustAuditAcc(rel_path=rel_label)
    acc.record(
        _has_leading_inner_doc(tokens),
        1,
        "missing `//!` file/module documentation header",
    )
    _audit_rust_scope(tokens, "MOD", acc)
    return acc.documented, acc.total, acc.errors


def audit_rust_doc_coverage(
    repo_root: pathlib.Path,
    *,
    use_cache: bool = True,
    cache_path: pathlib.Path | None = None,
) -> tuple[int, int, list[str]]:
    """Audits all repository `.rs` files with optional SHA-256 content-digest caching.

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
    total_doc = 0
    total_units = 0
    all_errors: list[str] = []
    for rs_path in discover_rust_files(repo_root):
        rel = str(rs_path.relative_to(repo_root))
        src = rs_path.read_text(encoding="utf-8")
        outcome = cache.audit_or_get("rust", rel, src, audit_rust_file_text)
        total_doc += outcome.documented
        total_units += outcome.total
        all_errors.extend(outcome.errors)
    cache.save()
    return total_doc, total_units, all_errors
